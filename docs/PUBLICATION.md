# Braid 开源发布检查

Braid 自有代码采用 [MIT](../LICENSE)。依赖、驱动、数据和图像各有许可。即使源码仓库免费公开，安装包仍有对应的分发要求。完整清单和重新链接步骤见[第三方说明](../THIRD_PARTY_NOTICES.md)。

## 每个新克隆先做一次

需要 Git 和 Python 3.11 或更高版本。先检查仓库中的 [Git 钩子](../.githooks) 和已有钩子路径。若已有团队钩子，保留它们并把这里的检查串接进去。把下方示例邮箱替换为 [GitHub 邮箱设置](https://github.com/settings/emails) 中自己的隐私地址。

```sh
git config --get core.hooksPath
git config --local user.email "12345+username@users.noreply.github.com"
git config --local core.hooksPath .githooks
python3 -B tests/publication.py --pre-commit
python3 -B tests/publication.py --history
```

这些设置只适用于当前 Git 仓库。新克隆不会自动启用钩子。使用 Git Bash 时也要能运行 `python3`。

## 开发与推送

| 时机 | 自动检查 | 失败后怎么做 |
| --- | --- | --- |
| 提交前 | 暂存区里的配置、密钥和抓包文件名，部分凭据和邀请格式，未审核二进制，作者与提交者邮箱，自有许可，WebUI 直接生产依赖及许可摘要，网站上的两份说明 | 移出私有文件，改用脱敏样例，核对邮箱和证据后再暂存 |
| 推送前 | 实际待推送的分支和标签、整段可达历史、标签作者和常见署名行，含中途添加又删除的私有文件 | 修正所有受影响的未发布提交。旧工作区的改动应移植到当前主线，避免合入无关根提交 |
| GitHub 推送和 PR | 重新检查文件、历史、脚本测试、三个桌面目标的所有配置及 Android ARM64 许可材料 | 查看 [Publication checks](https://github.com/dengjzy/braid/actions/workflows/publication.yml) 中失败的任务。主线检查成功后会从 `site/` 部署 Pages |
| 桌面和 Android 打包 | 使用实际目标与功能计算 Cargo 清单，缺件、声明冲突或补件摘要不符时终止。桌面归档还检查允许的文件、构建路径和许可附件摘要 | 查明实际引入的组件并补齐许可材料，重新打包并检查归档 |

钩子可以跳过，GitHub 的推送检查在代码上传之后运行。没有强制分支保护时，检查失败不会撤回已经推送的提交。请在公开前人工检查差异、截图、日志和归档内容。发现已公开的真实凭据时，先撤销或轮换，再处理历史和缓存。

## 改动依赖时

1. 核对新增代码、版本、来源和适用许可。保留上游版权和修改说明。自有 Cargo 包声明 MIT 或继承工作区许可。变更自有条款时须单独评估授权并复核 `tests/publication.py` 中的许可校验。
2. 对照锁文件和[通道组合](CHANNEL_PROFILES.md)审核新依赖。未审核的许可证或超出预期的 GPL 系列依赖会触发复核。上游包缺少正文时，查找同一版本的原始材料，在 [sources.json](../licenses/upstream/sources.json) 登记来源和 SHA-256，并在[证据说明](../licenses/upstream/README.md)记录对应关系。无法确认时移除相关功能或换用有明确授权的组件。
3. 更新 WebUI 时，核对 `webui/package.json`、锁文件和最终打包代码。同步更新 [license-review.json](../webui/license-review.json) 的版本、许可文件和摘要。自动检查仅覆盖直接生产依赖及登记材料，需另查传递依赖、字体和嵌入资源。
4. 用下列命令复查实际目标。先用 `cargo fetch --locked` 准备构建机和目标平台的依赖，后续许可检查离线运行。选择小日志构建时给桌面命令增加 `--tiny`。

```sh
cargo fetch --locked
python3 -B bundle/dependencies.py --strict --profile embedded --target x86_64-unknown-linux-gnu
python3 -B mobile/android/notices.py --check aarch64-linux-android
python3 -B -m unittest bundle.test_desktop bundle.test_notices bundle.test_relink
python3 -B tests/test_webui_licenses.py
python3 -B tests/test_publication.py
```

## 发布六通道完整版

`embedded` 是默认发行配置。Braid 自有代码保留 MIT，静态链接的 EasyTier 使用 LGPLv3。采用 [LGPLv3 第 4(d)(0) 节](https://spdx.org/licenses/LGPL-3.0-only.html)的源码重新链接方案，下载分发按 [GPLv3 第 6(d) 节](https://spdx.org/licenses/GPL-3.0-only.html)提供材料。详见[重新链接指南](RELINKING.md)。

1. 在干净、可公开获取的提交上执行 `cargo fetch --locked`。按[桌面打包指南](SIZE.md)构建。检查安装包中的 `SOURCE.md`、`CARGO-DEPENDENCIES.tsv`、`THIRD-PARTY-LICENSES.txt`、GPLv3、LGPLv3 和原生组件声明。确认修改说明、日期和可获取的对应源码。
2. 核对同目录的 `Braid-source-<完整提交号>.tar.gz` 和 `SHA256SUMS`。单独导出时执行 `python3 -B bundle/relink.py --output ../source-check --verify`。该检查在临时副本中修改 EasyTier 版本标记，离线重建并检查宿主机可执行文件。它不会运行程序。手动触发 GitHub 的 `Publication checks` 也会执行 Linux 重新链接验证。
3. 用接收人拿到的文件逐平台重建，实际安装、启动并测试修改后的 EasyTier。记录目标、工具链、编译参数、摘要、通信和回退结果。按交付场景提供必要的安装信息。Android 和 iOS 需单独核对移动端源码、签名和安装条件。
4. 在下载处同时提供二进制、源码包、校验值和必要的外部依赖源码或明确获取路径，不另收费。源码归档包含 Git 跟踪的文件，Cargo 注册表与外部 Git 依赖需要另外安排并持续保证可获取。先审查依赖镜像中的测试夹具、预编译文件及授权，不直接上传缓存。
5. 向接收人明确说明可修改、重新链接和为调试这些修改进行逆向工程的权利。另核对 MPL 覆盖文件、构建期生成物、外部驱动、独立工作区及最终发行物。自动检查通过只证明已检查的项目符合规则，仍需根据实际发行方式审核。
