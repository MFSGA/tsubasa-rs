"""Compare two native UDP relay builds against the pinned Go commands on Linux."""
import argparse
import os
import secrets
import tempfile
from contextlib import ExitStack
from itertools import product
from pathlib import Path

from endpoint_matrix import ROOT, running, traffic_options, write
from endpoint_traffic import HOST, Traffic, destination, summary
from matrix import address, udp


def measure(client, server, directory, target, options):
    password = secrets.token_hex(24)
    env = dict(os.environ, TSUBASA_PASSWORD=password)
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        front, back = [stack.enter_context(udp()) for _ in range(2)]
        app, wire = front.getsockname()[1], address(back)
        for kind, role, sock, cpus, link in [
            (server, "server", back, options.server_cpus, ["-upstream", f"{HOST}:{target}"]),
            (client, "client", front, options.client_cpus, ["-server", wire, "-calibrate=false"]),
        ]:
            folder = ROOT / "target" if kind == "Go" else directory
            cmd = [folder / ("tsubasa-" + role), "-listen", address(sock), *link]
            if kind == "Rust":
                cmd.append("-hybrid")
            elif role == "server":
                cmd.append("-firewall=false")
            if options.cc:
                cmd.append("-cc")
            if options.fec:
                cmd.append("-fec")
            if role == "client" and options.paths > 1:
                cmd.extend(["-paths", str(options.paths)])
            if cpus:
                cmd = ["taskset", "-c", cpus, *cmd]
            work = root / role
            work.mkdir()
            port = sock.getsockname()[1]
            sock.close()
            stack.enter_context(running(kind, role, work, cmd, port, password, env, protocol="udp"))
        flow = Traffic(app, target, False, options.latency_samples)
        return flow.udp(options.udp_count, warmup=16)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("baseline", type=Path, help="directory containing the old relay binaries")
    parser.add_argument("--rust-dir", type=Path, default=ROOT / "target/release")
    parser.add_argument("--rounds", type=int, default=6)
    traffic_options(parser, 16384)
    parser.add_argument("--client-cpus")
    parser.add_argument("--server-cpus")
    parser.add_argument("--cc", action="store_true")
    parser.add_argument("--fec", action="store_true")
    parser.add_argument("--paths", type=int, choices=range(1, 17), default=1)
    args = parser.parse_args()
    if not 1 <= args.rounds <= 100:
        parser.error("expect 1..100 rounds")
    builds = {"before": args.baseline.resolve(), "after": args.rust_dir.resolve()}
    for folder in (*builds.values(), ROOT / "target"):
        for name in ("tsubasa-client", "tsubasa-server"):
            if not (folder / name).is_file():
                parser.error(f"missing relay {folder / name}")
    args.out.mkdir(parents=True)
    (args.out / "upstream.rev").write_bytes((ROOT / "interop/upstream.rev").read_bytes())
    samples = {version: [] for version in builds}
    with destination(separate=True) as target:
        for i in range(args.rounds):
            order = list(builds) if i % 2 == 0 else list(reversed(builds))
            for client, server in product(("Go", "Rust"), repeat=2):
                for version in order:
                    row = measure(client, server, builds[version], target, args)
                    samples[version].append({
                        "client": client, "server": server, "round": i + 1,
                        "paths": args.paths, "cc": int(args.cc), "fec": int(args.fec), **row,
                    })
                    print(i + 1, version, client, server, row["udp_mbps"], row["udp_p95_ms"], flush=True)
    for version, rows in samples.items():
        write(args.out / f"{version}.csv", rows)
    write(args.out / "summary.csv", [{"build": v, **r} for v, rows in samples.items() for r in summary(rows)])


if __name__ == "__main__":
    main()
