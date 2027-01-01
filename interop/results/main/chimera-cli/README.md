# Chimera Client with Tsubasa enabled by default

[Chimera Client a2346700](https://github.com/MFSGA/Chimera_Client/tree/a2346700a9b37d4ac3b83145cadc2d7a787813dc)
includes Tsubasa in the CLI's default features. We tested its headless
profile against [Chimera Server 46d0d81](https://github.com/MFSGA/Chimera_Server/tree/46d0d812fb378ea5256e8cc95370fd055914036e).
Both used their checked-in Cargo locks with [transport 6037231](https://github.com/MFSGA/tsubasa-rs/tree/6037231bf60d500acd0edd702965bd8e25e5a9fc).
The other endpoints were the [Rust gateway at 0aab635](https://github.com/MFSGA/tsubasa-rs/tree/0aab6355c8691ff89318010dc1bbca5157ae5156),
[Go e06cc89](https://github.com/AFK-in-RL/tsubasa/tree/e06cc89237427763668f77b8517386c28983a465)
and [Mihomo b461ca1](https://github.com/MetaCubeX/mihomo/tree/b461ca187cddd6420d7a36da48a974db03155c73).

All 16 combinations passed three times. The [48 trials](trials.csv)
verified 384 MiB of TCP data and 55,296 UDP replies. In each of the
[four oversize tests](oversize.csv), a 4 KiB reply was dropped and two
small replies reached the same socket. In isolated IPv4 and IPv6 tests,
both sample configurations allowed TCP and UDP on port 9000 before and
after a denied request. Neither target on port 9001 received traffic.

## Median of three rounds on Linux x86-64 loopback

| Client → server | TCP Mbit/s | TCP p99 µs | UDP Mbit/s | UDP p99 µs |
|---|---:|---:|---:|---:|
| Go → Go | 806.5 | 240.5 | 683.2 | 195.5 |
| Go → Rust | 1,235.6 | 192.5 | 631.8 | 133.6 |
| Go → Mihomo | 569.5 | 283.2 | 617.0 | 168.1 |
| Go → Chimera | 631.7 | 207.1 | 398.2 | 135.3 |
| Rust → Go | 1,200.1 | 232.3 | 639.7 | 162.3 |
| Rust → Rust | 1,612.5 | 182.6 | 720.2 | 127.1 |
| Rust → Mihomo | 716.0 | 215.1 | 680.4 | 185.1 |
| Rust → Chimera | 642.2 | 179.6 | 372.9 | 172.5 |
| Mihomo → Go | 560.3 | 230.5 | 527.1 | 270.9 |
| Mihomo → Rust | 710.6 | 193.0 | 570.6 | 200.2 |
| Mihomo → Mihomo | 425.5 | 298.6 | 533.3 | 189.8 |
| Mihomo → Chimera | 555.1 | 233.2 | 380.2 | 163.5 |
| Chimera → Go | 606.7 | 203.1 | 398.4 | 202.1 |
| Chimera → Rust | 684.9 | 178.9 | 417.2 | 167.7 |
| Chimera → Mihomo | 565.6 | 213.6 | 387.9 | 192.6 |
| Chimera → Chimera | 537.4 | 320.4 | 298.1 | 325.1 |

Chimera and Mihomo include a SOCKS5 client hop and host routing.
The two Chimera endpoints ran more slowly than the fixed-target gateways.
For a separate experiment with a newer transport in both Chimera binaries,
see the [local override results](../streams-packets/README.md#chimera-and-mihomo).
Those trials also used a different client revision.

## Reproduce

Use the [headless build commands](../../../../docs/chimera.md) and
[release settings](../chimera-linux/README.md#reproduce). Run the
[application matrix](../../../README.md#chimera-endpoints) with
`--rounds 3 --separate-target --check-oversize` and all four programs
in both roles. Each round used four 2 MiB TCP streams and 1,024 UDP
payloads of 1,200 bytes with up to 16 outstanding. The rate counts one
direction of verified payload over a round trip. Each p99 came from 128
serial requests per protocol. These short samples are useful for checking
interoperability. CPU affinity was unrestricted and the tail can vary
substantially on this shared host.
