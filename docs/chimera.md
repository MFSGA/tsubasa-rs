# Tsubasa in Chimera

[Chimera Client](https://github.com/MFSGA/Chimera_Client/tree/9e2e3c7b6e28d48e997b0008cc454e8b453f14cb)
enables the native Streams outbound by default in the `clash-rs` CLI.
For [Chimera Server](https://github.com/MFSGA/Chimera_Server/tree/907400fc0925283cf53c0cacce8f996e445cda6e),
use the linked integration revision and enable the `tsubasa` feature for
the inbound. Both integration branches pin [transport 720ea7e](https://github.com/MFSGA/tsubasa-rs/tree/720ea7e055bdac9accbdda7e7e3bf5fcde8d1162)
under the [PolyForm Noncommercial license](../LICENSE). Installing a newer
stand-alone UDP relay does not update this dependency.

```mermaid
flowchart LR
    A["Application"] -->|"SOCKS5 on loopback"| C["Chimera Client"]
    C -->|"Tsubasa Streams over UDP"| S["Chimera Server"]
    S --> R{"Routing and Freedom rules"}
    R -->|"Allow"| D["TCP or UDP target"]
    R -->|"Deny"| B["Blackhole"]
```

## Try both ends on one machine

Use the exact revisions linked above. From each checkout, enter its
development shell with `nix develop` or use the repository's Rust toolchain.
Copy the sample configurations outside the working trees. Replace the
public password in both private copies with the same fresh secret.
The examples bind only to loopback. The server permits a single destination,
`127.0.0.1:9000`, on TCP and UDP.

Start the server with a private copy of the
[server example](https://github.com/MFSGA/Chimera_Server/blob/907400fc0925283cf53c0cacce8f996e445cda6e/examples/tsubasa.json).

```sh
cargo build --release --locked -p chimera_server_app --no-default-features --features tsubasa,freedom-protection,traffic
target/release/chimera_server_app -c /path/to/server.json --check
target/release/chimera_server_app -c /path/to/server.json
```

Then start the client with a private copy of the
[client example](https://github.com/MFSGA/Chimera_Client/blob/9e2e3c7b6e28d48e997b0008cc454e8b453f14cb/examples/tsubasa.yaml).
This headless build selects `tsubasa` explicitly because it disables the
CLI defaults.

```sh
cargo build --release --locked -p clash-rs --no-default-features --features mixed_port,aws-lc-rs-crypto,tsubasa
target/release/clash-rs -c /path/to/client.yaml -t
target/release/clash-rs -c /path/to/client.yaml
```

With an HTTP test service on port 9000, check the route through SOCKS5.
An empty `--noproxy` prevents the environment from bypassing the proxy
for localhost.

```sh
curl --noproxy "" --socks5-hostname 127.0.0.1:1080 http://127.0.0.1:9000/
```

## Configuration and lifecycle

| Component | Matching settings and limits |
| --- | --- |
| Client | A [Mihomo-style proxy](../schemas/tsubasa-client.schema.json) in `proxies`. The client owns DNS, interface selection and socket protection. A network reset closes the session. A later request dials again. |
| Server | A [Chimera inbound](https://github.com/MFSGA/Chimera_Server/blob/907400fc0925283cf53c0cacce8f996e445cda6e/schemas/tsubasa-inbound.schema.json) with native [settings](../schemas/tsubasa-settings.schema.json). Use the tag for routing and a named user for per-user accounting. Credential changes require restarting the inbound. |
| Wire | One authenticated session carries TCP streams and per-target UDP flows. A single oversized UDP message can be lost without losing the flow. |
| Authorization | A successful handshake authenticates the account. The server decides which targets the account may reach. The example blocks all destinations except the test service. |

The [profile guide](profiles.md) explains unsupported Mihomo fields. In
particular these adapters use native framing, automatic sizing and one
endpoint. They do not implement TUN. The separate stand-alone UDP relay
commands operate in fixed-target mode. Use the
[application matrix](../interop/README.md#chimera-endpoints) to compare
the client and server with Go, the Rust gateway and Mihomo. See the
[measurements and their limits](../interop/results/main/streams-udp/README.md)
for the tested revisions.
