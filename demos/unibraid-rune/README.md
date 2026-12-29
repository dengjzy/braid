# Braid · Rune 桌面客户端与离线原型

这个独立的 Rust 工程用 [Rune](https://github.com/anomalyco/rune/tree/91e151682a741ec757d182c4c580d54c9051c9f8) 绘制设备列表、链路图、入网配对和网络诊断。原生客户端和离线原型共用设备绘图、链路图和基础控件。客户端使用运行中的服务数据，离线原型的桌面版和浏览器版共用模拟状态机。独立 Cargo 工作区不会给 Braid 的生产构建增加依赖。

## 连接本机服务

启动已安装的 Braid 服务并启用本机网页面板，再从仓库根目录运行原生客户端。它只连接 IPv4 环回地址，不创建虚拟网卡或第二个网络引擎。

```sh
cargo run --locked --manifest-path demos/unibraid-rune/Cargo.toml --bin unibraid
```

- 默认读取 `127.0.0.1:7735`。自定义端口可在启动前设置 `UNIBRAID_PANEL_PORT`，仅接受 1 到 65535 的端口号。当前客户端不读取或传递面板令牌，启用了令牌认证时请用现有受支持的管理方式。
- 自动读取 `/api/status` 和 `/api/events?limit=100`。状态读取失败会移除旧列表并自动重试。只有点击「测试连接」才向 `/api/ping` 发送三轮请求。零毫秒有效，超时、跳过和无数据分别计数。
- 名单来自运行中的对端。点击路径查看详情，添加设备、配置通道和修改设置通过按钮打开系统浏览器中的本机面板。图示的设备外形只区分本机与对端，无硬件识别。未开启虚拟网卡时，链路探测不能保证其他应用可使用私网地址。
- Linux x86_64 本地构建产物为 `dist/unibraid-rune/unibraid-linux-x86_64`。默认 `cargo run` 启动真实客户端。原型需显式指定 `--bin unibraid-demo`。浏览器单文件包也仅供离线演示。

从源码单独构建优化版客户端，无需重启 Braid 服务。

```sh
CARGO_PROFILE_RELEASE_STRIP=symbols CARGO_PROFILE_RELEASE_OPT_LEVEL=s \
  cargo build --locked --release --manifest-path demos/unibraid-rune/Cargo.toml --bin unibraid
```

客户端使用当前运行服务提供的网页。要在浏览器里看到新版「本机节点同步」和邀请提示，还需要服务本身包含[新版内嵌面板](../../docs/UNIBRAID.md)。各设备的接纳规则和移除范围见[成员管理说明](../../docs/MEMBERSHIP.md)。

## 离线原型

**离线演示。** 设备、虚拟 IP、通道、测试结果和邀请码均为模拟数据。原型不连接真实网络，不读取本机服务或修改网卡。复制按钮会将所示示例文本写入剪贴板。刷新或点击「重置」即可重新开始。请勿输入真实凭据。

### 先试这几个流程

| 入口 | 预期体验 |
| --- | --- |
| MacBook Pro → 复制 IP → 模拟主路中断 | 主路径从 Direct 切到 NetBird，虚拟地址保持不变。可在「活动记录」查看切换过程 |
| Ubuntu Server → 测试连接 → 网络诊断 | 融合回包 3/3，ZeroTier 0/3。点「排查 ZeroTier」查看单通道排查建议 |
| 添加设备 → 我有邀请码 → 填入示例 | 核对六位数字后加入私网，查看分配的 IP，可直接测试新设备。最多可以添加三台示例设备 |
| Office PC → 模拟上线 | 离线时提供排查入口。上线后可测试连接 |
| 网络模式 → 模拟仅管理模式 | 通道仍可测试，其他应用无法使用虚拟 IP。可在同一入口恢复 |
| 窄屏 → 设备列表 | 列表与详情分屏，点击设备回到详情。桌面版支持按名称、系统或 IP 搜索 |

### 设计要点

- [添加设备](../../webui/src/SettingsDialogs.tsx) 支持多种配对方式。离线原型先问谁邀请谁，再显示对应操作。六位核对码与邀请码分开。
- 围绕所选设备组织连接路径、网络诊断和活动记录。单条路径超时、休眠跳过和设备离线分别展示。离线原型包含四条示例通道，客户端动态展示服务返回的每条路径。
- [管理模式](../../webui/src/App.tsx) 下没有系统虚拟网卡。设备间有可用通道时，仍需单独显示系统虚拟网卡状态。详情见[产品边界](../../docs/UNIBRAID.md)。

## 运行和验证

下列命令从 Braid 仓库根目录执行。Rune 固定在 `91e1516`。使用 Rust 1.99 或更新版本，系统需有中文字体。首次构建需要下载依赖。本机验证用 Linux x86_64 和 Chrome 的离线模式。以下运行和截图命令仅使用离线原型。

```sh
export CARGO_TARGET_DIR="$PWD/target/ub-demo/app"
demo=demos/unibraid-rune/Cargo.toml
cargo run --locked --manifest-path "$demo" --bin unibraid-demo
cargo test --locked --manifest-path "$demo"
cargo clippy --locked --manifest-path "$demo" --all-targets -- -D warnings
cargo run --locked --manifest-path "$demo" --bin unibraid-demo -- --snap /tmp/unibraid.png --size 1180x780 --scene diagnostics --settle
```

其他截图场景有 `ubuntu`、`tested`、`add`、`management`、`offline`、`switch` 和 `pair`。不传 `--scene` 时显示默认设备。测试使用 Rune 自带的无窗口 Runtime 点击真实控件。

## 生成单文件网页

需要 Python 3.11+、带有 `wasm32-unknown-unknown` 目标的 Rust、`wasm-bindgen-cli 0.2.129` 和 esbuild。可以用 `WASM_BINDGEN` 和 `ESBUILD` 指定可执行文件路径。打包器也会查找已有 webui 依赖中的 esbuild。

```sh
export CARGO_TARGET_DIR="$PWD/target/ub-demo/wasm"
export RUSTUP_TOOLCHAIN=1.99.1
CARGO_PROFILE_RELEASE_OPT_LEVEL=s cargo build --locked --release --lib \
  --manifest-path demos/unibraid-rune/Cargo.toml --target wasm32-unknown-unknown
python3 demos/unibraid-rune/bundle.py \
  "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/unibraid_demo.wasm" \
  dist/unibraid-rune/Braid.html
```

构建后直接在浏览器里打开 `dist/unibraid-rune/Braid.html`。打包器内嵌 Wasm、浏览器启动代码、Inter 字体及上游许可信息，默认从 Cargo 的 Rune 检出目录读取资源，也可以传入 `--rune /path/to/rune`。[Rune Web](https://github.com/anomalyco/rune/blob/91e151682a741ec757d182c4c580d54c9051c9f8/WEB.md) 仍属实验性目标。当前验证仅覆盖演示，生产迁移前还需验证真实设备上的中文输入法、辅助功能、资源占用和不同平台的渲染。
