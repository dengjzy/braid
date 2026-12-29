# 无头主机管理 Braid 成员

在运行 Braid 的主机上，用有权访问本机管理套接字或 Windows 命名管道的账户执行命令。所有子命令都支持 `--admin-sock PATH` 和 `--json`。如果远程管理依赖当前虚拟网络，先准备独立的登录方式，避免变更成员后失联。

```sh
braid membership status
braid membership status --json
```

核对模式、网络 ID、所有者公钥、本机角色和成员的名称、地址、公钥。除 `status` 外，每条命令都要传入**本机当前版本号** `--revision`。下例数字仅作示意，每一步都要根据上一步返回的状态调整。遇到版本冲突时重新查看名单，核对变动后再决定是否重试。不要在脚本中自动换用新版本重试。

## 创建网络并加入一台设备

1. 在准备担任所有者的设备上核对现有节点，确认后创建受管网络。

   ```sh
   braid membership create --revision 0 --confirm
   ```

2. 在待加入的设备上生成本机邀请码。下面的 Unix 示例将邀请码保存在新文件中。通过可信渠道将文件交给所有者，另行核对设备公钥。

   ```sh
   (umask 077 && set -C && braid invite --config braid.yaml > laptop.ticket)
   ```

3. 在所有者设备添加成员，核对返回的名单，再导出清单。导出只写入新文件，Unix 权限为 `0600`。已有文件不会被覆盖。`--json` 也不会输出清单码。

   ```sh
   braid membership add --revision 1 < laptop.ticket
   braid membership export --revision 2 --output network.manifest
   ```

4. 把清单安全地传给新设备。在新设备上检查清单，确认网络 ID 和本机公钥。通过独立的可信渠道向所有者核实完整公钥，将核实后的值放入 `OWNER_KEY`。只从清单本身读取公钥无法确认所有者身份。

   ```sh
   braid membership status
   braid membership inspect --revision 0 --input network.manifest
   braid membership import --revision 0 --input network.manifest --owner-key="$OWNER_KEY" --confirm
   braid membership status
   ```

   `inspect` 只预览。即使清单版本为 2，若本机仍在版本 0，导入也要传 0。`add`、`inspect` 和 `import` 省略 `--input` 时从标准输入读至 EOF。请勿将邀请码或清单内容放入命令行、日志或工单，用完后妥善处理传输副本。

## 调整权限和撤销

以下示例由所有者执行。先用 `status` 核对目标设备名称与公钥。

```sh
braid membership role laptop admin --revision 2
braid membership role laptop member --revision 3
braid membership revoke laptop --revision 4 --confirm
```

如果返回 `submitted: true`，请求已提交，仍需检查所有者发布的名单。`pending` 是当前尚未确认本版清单的设备台数，并非待审批请求数。撤销后在保留的设备上核对版本和名单。离线节点需要收到更新才能执行变更。第三方通道凭据需单独管理。

## 所有者关闭全网受管模式

所有收到关闭清单的设备将保留当前成员并恢复个人配对。先确认这是整个网络需要的变更。要从受管网络撤销单台设备，请使用 `revoke`。

```sh
braid membership personal --revision 5 --confirm
```
