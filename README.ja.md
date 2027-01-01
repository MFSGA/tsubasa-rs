# tsubasa-rs

[English](README.md) · [简体中文](README.zh-CN.md) · 日本語

[Tsubasa](https://github.com/AFK-in-RL/tsubasa) Wire v2 を Rust で独自に実装した、
非商用向けのプロジェクトです。2 つのコマンドラインツールで UDP を中継できます。
ライブラリを使うと、信頼性のあるバイトストリームとベストエフォートの UDP フローを
同じ認証済みセッション上で多重化できます。宛先へのアクセス許可、経路の選択、
接続の確立は組み込み先のアプリケーションが担当します。

| インターフェース | 用途 |
|---|---|
| `tsubasa-client` と `tsubasa-server` | 固定の UDP 宛先にデータグラムを転送する |
| [Tokio アダプター](docs/tokio.md) | `AsyncRead` / `AsyncWrite` 対応のストリームや UDP フローを開く、またはユーザーの識別情報とともに受け付ける |
| [設定プロファイル](docs/profiles.md) | Mihomo 互換のプロキシとリスナーの設定を JSON Schema で検証する |
| [Chimera との連携](docs/chimera.md) | TCP と UDP の Streams は Chimera Client の CLI で既定で有効です。Chimera Server では `tsubasa` 機能を有効にします |
| `session::StreamPeer` | ピア、ストリームトークン、経路の変更、セッションの切り替えを管理する |
| `streams::Connection` | ソケットのイベントループでキュー、送信ペース、フロー制御を管理する |
| [相互運用テスト](interop/README.md) | Go、Rust、Mihomo、Chimera のクライアントとサーバーを比較する |

ハイブリッドハンドシェイク、短縮ヘッダーと短縮レポート、適応型 FEC、
経路に応じたパケットサイズの調整、マルチパス送信のスケジューリングに対応しています。
比較対象は [Go 版の main ブランチ（c3939fd）](https://github.com/AFK-in-RL/tsubasa/commit/c3939fd228dc0a5829086b379cc5e8ffddf6b4f8) です。
本プロジェクトは実験段階です。使用前に[検証範囲と制限](PRODUCTION-READINESS.md)を
確認してください。TUN モードは対象外です。

## UDP 中継ツールのダウンロード

[最新の正式版](https://github.com/MFSGA/tsubasa-rs/releases/latest)
は [Linux x86_64][linux-x64]、[Linux ARM64][linux-arm]、
[Windows x86_64][windows]、[Apple Silicon][macos] に対応しています。
各アーカイブには両方のコマンド、[セットアップ手順](docs/QUICKSTART.md)、
ソースのリビジョン、ライセンス表記が含まれます。[SHA256SUMS][hashes] で
ダウンロードしたファイルを検証してください。Linux 版は静的リンクです。
Windows 版には Authenticode 署名がなく、macOS 版は未公証です。
コマンドラインツールは固定の宛先に UDP を転送します。TCP と UDP を Streams で
多重化する場合は、ライブラリを利用するか、[Chimera アダプター](docs/chimera.md)を
ソースからビルドしてください。

[linux-x64]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-linux-x86_64.tar.gz
[linux-arm]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-linux-arm64.tar.gz
[windows]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-windows-x86_64.zip
[macos]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-macos-arm64.tar.gz
[hashes]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/SHA256SUMS

[ビルド用ワークフロー](.github/workflows/binaries.yml)では各環境で 7 種類の
サイズの UDP データグラムを検証し、成果物を保存します。正式版を公開するには、
[Publish stable release](https://github.com/MFSGA/tsubasa-rs/actions/workflows/release.yml)
で `master` を選び、`patch`（既定）、`minor`、`major`、`exact` のいずれかを
指定します。バージョンの入力は `exact` の場合のみ必要です。**Preview only**
をオンにすると次のバージョンを確認できます。オフの場合は Cargo の両ファイルを
更新し、テスト後に公開します。通常のプッシュでは公開されません。
[リリース手順](docs/releases.md)も参照してください。

## UDP 中継を試す

ソースからビルドするには `cargo build --release --locked` を実行します。
両方の端末で環境変数 `TSUBASA_PASSWORD` に同じ空でない秘密の値を設定してください。
`127.0.0.1:9000` で UDP サービスを立ち上げ、先にサーバーを起動します。

```sh
target/release/tsubasa-server -listen 127.0.0.1:15300 -upstream 127.0.0.1:9000 -hybrid -cc -fec
```

もう一方の端末でクライアントを起動します。アプリケーション側では 1 つの
UDP ソケットから `127.0.0.1:15301` にデータグラムを送信します。

```sh
target/release/tsubasa-client -listen 127.0.0.1:15301 -server 127.0.0.1:15300 -hybrid -cc -fec
```

## アプリケーションへの組み込み

Cargo のパッケージ名は `tsubasa-wire-research` です。
[Tokio](docs/tokio.md) を使うには、オプションの `transport` 機能を有効にします。
[トランスポートガイド](docs/transport.md)と、[Streams](examples/streams.rs)、
[セッション移行](examples/migrate.rs)、[パケットサイズの制限](examples/limits.rs)の
サンプルを参照してください。サンプルはループバック上で固定のテスト鍵を使用します。
実際に組み込む際はサービスごとに認証情報を用意し、宛先に接続する前に
アクセス権限を確認してください。

## 相互運用性の検証

[v0.2.0 の Linux 性能レポート](interop/results/main/v0.2.0/README.md)では、
v0.2.0、v0.1.0、上流の Go 実装を比較しています。UDP コマンドには公開版を使い、
Streams ゲートウェイは対応するタグからビルドしました。各組み合わせを 32 回
測定したデータと、並行ビルド中に p99 遅延が増えた記録も掲載しています。

[現在のレポート](interop/results/main/README.md)には Go → Go、Rust → Go、
Go → Rust、Rust → Rust の実測データがあります。ペイロードのスループット、
往復時間のパーセンタイル値、パケット損失からの復旧、通信中のセッション移行を測定します。
[Streams のレポート](interop/results/main/streams-udp/README.md)では Mihomo と
Chimera を含む全 16 通りの組み合わせを検証しています。テストはループバックで実施し、
一部の条件では意図的に回線障害を加えています。実際のネットワークではボトルネック、
損失パターン、遅延が異なる場合があります。

```sh
git clone --no-checkout https://github.com/AFK-in-RL/tsubasa.git ../tsubasa
git -C ../tsubasa switch --detach "$(cat interop/upstream.rev)"
nix develop .#interop -c ./interop/batch.sh first-run core
```

CI はプロトコルの変更時、プルリクエスト時、手動実行時に、
[固定したリビジョン](interop/upstream.rev)と上流ブランチを比較します。
新しいリビジョンを採用する際は、変更内容を確認し、固定するリビジョンを更新して
[比較テスト](interop/README.md)を実行してください。比較処理はブランチを変更しません。

## NixOS での開発

Nix flakes を有効にした x86_64-linux または aarch64-linux で、
リポジトリのルートから次のコマンドを実行します。

```sh
nix develop
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

開発シェルには Rust 1.101.0、Cargo、rustfmt、Clippy、C リンカーと標準ライブラリの
ソースが含まれ、`RUST_SRC_PATH` が設定されます。初回の実行時に Nix パッケージと
Cargo の依存関係がダウンロードされる場合があります。単一のコマンドを実行するには
`nix develop -c cargo test --locked` を使います。direnv と nix-direnv を導入済みなら、
`.envrc` を確認してから一度 `direnv allow` を実行すると、以後は自動で読み込まれます。

任意の Go ループバックテストは既定でスキップされます。
[相互運用テストの手順](interop/README.md)に従い、Go 1.27.5 の参照実装を
別途ビルドしてください。`nix develop .#interop` では同じ Rust ツールチェーンに
Go 1.27.5 が加わります。Nix を使わない環境では、rustup が `rust-toolchain.toml`
を読み、同じバージョンを選択します。Rust の更新時は `nix flake update rust-overlay`
を実行し、同ファイルの `channel` を `nix develop -c rustc -V` が示すバージョンに合わせてください。

## 謝辞とライセンス

[プロトコル仕様](https://github.com/AFK-in-RL/tsubasa/blob/c3939fd228dc0a5829086b379cc5e8ffddf6b4f8/PROTOCOL.md)
と Go の参照実装を公開した [AFK-in-RL と Tsubasa のコントリビューター](https://github.com/AFK-in-RL/tsubasa)
に感謝します。本プロジェクトは独立して保守されています。

ライセンスは上流と同じ [PolyForm Noncommercial License 1.0.0](LICENSE) です。
条項を確認し、再配布時には[必須の表記](NOTICE)を残してください。

Required Notice: Copyright 2026 AFK-in-RL (https://github.com/AFK-in-RL)
