**Tsubasa Wire v2 UDP relay for noncommercial use.** Each archive contains
`tsubasa-client` and `tsubasa-server`, the source revision, a quick start
and license notices. Linux binaries are statically linked. Windows binaries
have no Authenticode signature. The Apple Silicon build is not notarized.

1. Download the archive for your system and `SHA256SUMS`. Check its SHA-256
   digest before extracting the files.
2. Set the same fresh `TSUBASA_PASSWORD` in both environments. Follow the
   [quick start](https://github.com/MFSGA/tsubasa-rs/blob/{tag}/docs/QUICKSTART.md).
3. Check the version with `--version`. Each client relays one application
   UDP socket to a fixed destination. For multiplexed TCP and UDP Streams,
   use the [Rust library](https://github.com/MFSGA/tsubasa-rs/blob/{tag}/docs/tokio.md)
   or [Chimera](https://github.com/MFSGA/tsubasa-rs/blob/{tag}/docs/chimera.md).

**每个压缩包都包含客户端和服务端**。下载后请核对 SHA-256，解压后按
`QUICKSTART.md` 配置。两端通过环境变量 `TSUBASA_PASSWORD` 设置相同的随机密钥。
独立程序用于固定目标 UDP 转发。仅限非商业用途，请先阅读
[测试范围和已知限制](https://github.com/MFSGA/tsubasa-rs/blob/{tag}/PRODUCTION-READINESS.md)。

Thanks to [AFK-in-RL and the Tsubasa contributors](https://github.com/AFK-in-RL/tsubasa).
This independent implementation uses the
[PolyForm Noncommercial License 1.0.0](https://github.com/MFSGA/tsubasa-rs/blob/{tag}/LICENSE).

Required Notice: Copyright 2026 AFK-in-RL (https://github.com/AFK-in-RL)
