# 更新 Braid

按[桌面构建指南](BUILD.md)从源码构建目标平台的程序。若使用预编译包，请先核对来源和校验值。

桌面程序包含 Web 面板和本次构建启用的通道。更新时备份设备配置、身份密钥和状态目录。每个设备使用自己的身份。

## 手动升级

1. 准备本机构建的桌面包及其 `SHA256SUMS`。若使用预编译包，只从项目当前的 [GitHub Releases](https://github.com/dengjzy/braid/releases) 选择对应平台的包和同版本校验清单。缺少任一文件时，请从源码构建。
2. 核对下载文件的 SHA-256。Linux 使用 `sha256sum 文件名`，macOS 使用 `shasum -a 256 文件名`，Windows PowerShell 使用 `Get-FileHash -Algorithm SHA256 文件名`。校验值应与清单中同名文件一致。
3. 安排好可中断的时间，停止本机 Braid。若通过 Braid 远程管理这台设备，先准备其他访问方式。将安装包解压到单独目录，使用本机配置启动。自定义配置目录请继续指定 `--profile`。
4. 查看设备身份、内网地址和通道状态。运行 `braid ping <节点名>`，再用实际应用访问一次。使用出口节点时还要检查实际出口。

Android 更新要求签名匹配。遇到签名不一致时，先确认来源并妥善保存设备身份，避免卸载造成数据丢失。

## 使用受信任的签名更新

先用 `braid updates --help` 确认当前程序支持签名更新。Windows 和缺少此功能的桌面节点请按上一节手动升级。手机使用系统提供的安装流程。

1. 通过独立渠道核对发布者的 Ed25519 公钥，在「设置 → 组件更新」添加。没有内置的官方签名源。配对设备的公钥和更新发布公钥用途不同。
2. 可选填签名索引地址，选择稳定版、测试版或预览版。默认稳定版。留空时使用本地和已配对设备的签名包。配置索引后，来自任何途径的包都必须出现在当前有效的已验证索引中。
3. 运行 `braid updates --check --json`，或在面板点击「检查更新」。只查看已知状态用 `braid updates --json`。检查会更新清单缓存，不会安装程序。查看 `feed.state` 和 `feed.error`。在线源暂时不可用时，只有已验证且仍有效的缓存可用。
4. 确认设备有其他管理入口。检查目标版本、摘要、通道组合和恢复入口，再在面板确认安装。托管服务会请求重启，前台进程需手动重启。只更新本机。
5. 重启后运行 `braid doctor --live --peer NAME`，需要时加 `--port PORT`。核对 `braid updates --json` 的 `pending_core_upgrade` 和 `last_upgrade`。使用出口转发的设备还需测试实际业务流量。

可在 `braid.yaml` 中配置下列选项。示例默认不会发起在线请求。面板可直接修改来源、版本通道、间隔、限速和公钥。手动改文件后需重启。

```yaml
update:
  enabled: true
  trusted_signers: []
  feed_url: ""
  channel: stable
  check_interval_hours: 6
  download_kib_per_sec: 0
  serve_port: 7737
  store_dir: releases
```

检查间隔为 0 至 168 小时，0 表示只手动检查在线源。在线限速以 KiB/s 为单位，0 表示不限速。关闭更新会一并关闭本机的包分发。以上配置不会启用自动安装。

## 发布自己的版本

在受控的构建机上单独保管签名私钥。不要将它放到分发目录，也不要复用节点身份密钥。每个构建使用比上次更大的发布等级，每次发布索引使用更大的索引序号。这两个数字独立递增。以下示例用于当前平台完整六通道构建。精简构建应填写实际编译进程序的通道。

```bash
# 仅首次生成，保存输出的公钥，之后使用原签名密钥
braid release keygen --out release.key

# 501 为示例，正式发布请使用自己的递增序号
BRAID_BUILD_RANK=501 cargo build --release --locked -p braid-cli --features embedded --bin braid
braid release pack --key release.key --store ./publish --component core \
  --binary ./target/release/braid --rank 501 --channel stable \
  --drivers direct,tailscale,netbird,zerotier,easytier,vnt \
  --commit "$(git rev-parse HEAD)" --minimum-version 0.1.0 --valid-days 60 \
  --notes '改善通道切换和故障诊断'

# 用上一步输出的完整 sha256 替换 DIGEST，多个平台可重复 --sha256
braid release index --key release.key --store ./publish --sequence 12 \
  --valid-days 14 --sha256 DIGEST
```

- 将 `publish/index.json` 和对应的 `<sha256>.bin` 发布到同一个 HTTPS 目录。先上传文件，再原子发布索引。索引与包各自验签。默认不跟随重定向，不接受 URL 中的凭据、查询参数或片段。开发测试允许数字形式的回环 HTTP 地址。
- 索引必须在各包的有效期内，最长 90 天。到期前可使用已签名的包和更大的索引序号刷新索引。通道分流使用 `stable`、`beta`、`preview`，版本号使用 `MAJOR.MINOR.PATCH`。
- 不指定 `--drivers` 仍生成旧版 v1 清单，只适用于未配置索引的稳定版节点。离线导入时把包和对应的发布清单一同复制到目标节点的 `releases` 目录。只提供压缩包和 `SHA256SUMS` 无法通过签名更新流程。
- 配置了在线源的节点会按索引地址保留已验证的序号和内容。不要回退序号，不能以同一序号签发不同内容。更新检查不上传设备名、拓扑或通道凭据。分发服务器仍能看到客户端的来源地址及请求时间。

## 恢复和手动回退

Linux 和 macOS 上，当前代码的 `braid install` 会在主程序旁写入 `braid.recovery` 并更新服务入口。已有安装需在维护窗口用新版本重新运行原安装命令，保持原来的配置路径和面板选项。安装会重启服务。正常启动时只有一个网络进程。

安装前保存旧程序 `braid.prev`、私有配置副本 `state/upgrade.previous.yaml` 和版本记录。身份私钥保留在原位置。升级期间请避免更改配置或重新配对。新版本启动失败时，恢复入口可在下次服务启动时恢复备份。若候选程序写坏了配置，异常副本保存在 `state/upgrade.rejected.yaml`。所有备份都可能包含私有信息，不能随诊断报告分享。

需要主动撤回时，先停止该节点，确认恢复目标和配置属于同一台设备。可从恢复副本执行以下命令，替换为实际路径。

```bash
/opt/braid/braid.recovery release rollback \
  --config /etc/braid/braid.yaml --executable /opt/braid/braid
```

回退后再启动服务。手动回退会核对程序和配置备份。已确认版本的配置若已变更，会拒绝自动覆盖，请先离线保留并核对改动。若备份验证失败，使用单独保存且已核验的安装包恢复。回退保留已见的发布等级，失败的包不会被反复安装。更多边界见[更新系统设计](UPDATE_SYSTEM.md)。

## 维护通道依赖

在相应 crate 的 Cargo.toml 中更新依赖，核对锁文件和第三方许可，按[构建指南](BUILD.md)生成目标平台的程序。执行六通道集成测试，再用目标网络验证受影响通道的注册、直连、中继和恢复行为。
