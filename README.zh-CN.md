# tsubasa-rs

[English](README.md) · 简体中文 · [日本語](README.ja.md)

本项目用 Rust 独立实现了 [Tsubasa](https://github.com/AFK-in-RL/tsubasa)
Wire v2 协议，仅供非商业使用。两个命令行程序用于 UDP 转发。通过 Rust 库，
应用可以在同一条已认证的会话中复用可靠字节流和尽力交付的 UDP 数据流。
目标地址的授权、路由和连接由接入应用负责。

| 接口 | 用途 |
|---|---|
| `tsubasa-client` 和 `tsubasa-server` | 在本地应用和固定 UDP 目标之间转发数据报 |
| [Tokio 适配器](docs/tokio.md) | 打开实现 `AsyncRead` / `AsyncWrite` 的字节流和 UDP 数据流，或在接收时取得用户身份 |
| [配置对象](docs/profiles.md) | 用 JSON Schema 校验兼容 Mihomo 的代理和监听器配置 |
| [Chimera 集成](docs/chimera.md) | Chimera Client 命令行程序默认支持 TCP 和 UDP Streams，Chimera Server 需启用 `tsubasa` 功能 |
| `session::StreamPeer` | 管理对端、流令牌、路径变化和会话替换 |
| `streams::Connection` | 在应用的套接字事件循环中控制队列、发送节奏和流量 |
| [互操作测试](interop/README.md) | 对比 Go、Rust、Mihomo 和 Chimera 客户端与服务端 |

目前支持混合握手、短包头、短反馈报文、自适应 FEC、链路包长探测和多路径调度。
对照版本为 [Go main 的 e06cc89](https://github.com/AFK-in-RL/tsubasa/commit/e06cc89237427763668f77b8517386c28983a465)。
项目仍处于实验阶段，使用前请阅读[测试范围和已知限制](PRODUCTION-READINESS.md)。
本项目不实现 TUN 模式。

## 下载 UDP 转发程序

[最新正式版](https://github.com/MFSGA/tsubasa-rs/releases/latest)
提供 [Linux x86_64][linux-x64]、[Linux ARM64][linux-arm]、
[Windows x86_64][windows] 和 [Apple Silicon][macos] 下载。
每个压缩包都含客户端、服务端、[快速入门](docs/QUICKSTART.md)、源码版本和许可声明。
请用 [SHA256SUMS][hashes] 核对下载文件。Linux 版本采用静态链接。
Windows 可执行文件未使用 Authenticode 签名，macOS 版本尚未公证。
独立程序仅向固定目标转发 UDP。要复用 TCP 和 UDP Streams，请使用 Rust 库或从源码
构建 [Chimera 适配器](docs/chimera.md)。

[linux-x64]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-linux-x86_64.tar.gz
[linux-arm]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-linux-arm64.tar.gz
[windows]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-windows-x86_64.zip
[macos]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-macos-arm64.tar.gz
[hashes]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/SHA256SUMS

[构建工作流](.github/workflows/binaries.yml) 在每个平台验证七种长度的 UDP
数据报，只生成构建产物。要发布正式版，请在
[Publish stable release](https://github.com/MFSGA/tsubasa-rs/actions/workflows/release.yml)
选择 `master`，再选 `patch`（默认，修订号）、`minor`（次版本号）、
`major`（主版本号）或 `exact`（指定版本）。只有 `exact` 需要填写版本。
勾选 **Preview only** 可预览目标版本。不勾选时，工作流会同步两个 Cargo
文件，测试通过后发布。普通推送不会发布。详见[发布指南](docs/releases.md)。

## 试用 UDP 转发

用 `cargo build --release --locked` 从源码构建。在两个终端中分别通过环境变量
`TSUBASA_PASSWORD` 设置同一个非空密钥。准备一个监听 `127.0.0.1:9000`
的 UDP 服务，先启动服务端。

```sh
target/release/tsubasa-server -listen 127.0.0.1:15300 -upstream 127.0.0.1:9000 -hybrid -cc -fec
```

在第二个终端启动客户端。让应用通过同一个 UDP 套接字将数据报发往
`127.0.0.1:15301`。

```sh
target/release/tsubasa-client -listen 127.0.0.1:15301 -server 127.0.0.1:15300 -hybrid -cc -fec
```

## 将传输库嵌入应用

Cargo 包名为 `tsubasa-wire-research`。启用可选的 `transport` 功能即可使用
[Tokio](docs/tokio.md)。请参阅[传输指南](docs/transport.md)和
[Streams](examples/streams.rs)、[会话迁移](examples/migrate.rs)、
[报文长度限制](examples/limits.rs)示例。示例在回环地址上使用固定测试密钥。
接入应用时，请为每个服务单独设置凭据，并在连接目标之前检查访问权限。

## 验证互操作性

[v0.2.0 Linux 性能报告](interop/results/main/v0.2.0/README.md)对比了
v0.2.0、v0.1.0 和上游 Go。独立 UDP 程序直接使用公开下载包，Streams
网关从对应标签构建。每组配对各测 32 轮，附原始数据和并发编译期间
p99 延迟升高的记录。

[当前报告](interop/results/main/README.md)提供 Go → Go、Rust → Go、Go → Rust、
Rust → Rust 四组原始数据，涵盖有效吞吐量、往返时间分位数、丢包恢复和传输中的会话切换。
[Streams 报告](interop/results/main/chimera-linux/README.md)还包含 Mihomo 和 Chimera，
共计 16 种客户端与服务端组合。测试使用本地回环，部分负载加入了可控的链路干扰。
真实网络的瓶颈、丢包模式和延迟可能不同。

```sh
git clone --no-checkout https://github.com/AFK-in-RL/tsubasa.git ../tsubasa
git -C ../tsubasa switch --detach "$(cat interop/upstream.rev)"
nix develop .#interop -c ./interop/batch.sh first-run core
```

协议变更、拉取请求和手动运行都会触发 CI，比较[锁定的版本](interop/upstream.rev)
与上游分支。发现新版本后，先审查变更，再更新锁定版本并运行
[对比测试](interop/README.md)。版本检查不会修改分支。

## NixOS 开发

在已启用 Nix flakes 的 x86_64-linux 或 aarch64-linux 环境中，进入仓库根目录运行以下命令。

```sh
nix develop
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

开发环境包含 Rust 1.101.0、Cargo、rustfmt、Clippy、C 链接器和标准库源码，
并设置 `RUST_SRC_PATH`。首次运行可能需要下载 Nix 软件包和 Cargo 依赖。
单独执行一条命令可用 `nix develop -c cargo test --locked`。安装 direnv 和
nix-direnv 后，先检查 `.envrc`，再运行一次 `direnv allow` 即可自动加载环境。

可选的 Go 回环测试默认跳过。请按[互操作说明](interop/README.md)单独构建
Go 1.27.5 参考程序。`nix develop .#interop` 会在同一套 Rust 工具链上加入
Go 1.27.5。不使用 Nix 时，rustup 会通过 `rust-toolchain.toml` 选择相同版本。
升级 Rust 时，运行 `nix flake update rust-overlay`，然后将该文件的
`channel` 改为 `nix develop -c rustc -V` 所显示的版本。

## 致谢与许可证

感谢 [AFK-in-RL 和 Tsubasa 贡献者](https://github.com/AFK-in-RL/tsubasa)
公开[协议文档](https://github.com/AFK-in-RL/tsubasa/blob/e06cc89237427763668f77b8517386c28983a465/PROTOCOL.md)
和 Go 参考实现。本项目独立维护。

本项目与上游使用相同的 [PolyForm Noncommercial License 1.0.0](LICENSE)。
请阅读许可条款，重新分发时保留[必需声明](NOTICE)。

Required Notice: Copyright 2026 AFK-in-RL (https://github.com/AFK-in-RL)
