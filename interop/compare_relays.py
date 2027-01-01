"""Compare two native UDP relay builds against the pinned Go commands on Linux."""
import argparse
import math
import os
import secrets
import subprocess
import tempfile
from contextlib import ExitStack, contextmanager
from itertools import product
from pathlib import Path

from endpoint_matrix import ROOT, resources, running, traffic_options, write
from endpoint_traffic import HOST, Traffic, destination, summary
from matrix import address, udp


@contextmanager
def driver(executable):
    """Run the same load generator and echo target for both builds."""
    if not executable:
        with destination(separate=True) as port:
            yield port, None
        return
    with subprocess.Popen([executable.resolve()], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True) as proc:
        try:
            ready = proc.stdout.readline()
            if not ready or not 1 <= int(ready) <= 65535:
                raise RuntimeError("the native UDP echo process failed to start")
            yield int(ready), proc
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        if proc.returncode:
            raise RuntimeError(f"native UDP driver exited with {proc.returncode}")


def native_trial(proc, port, probes, packets):
    proc.stdin.write(f"{port} {probes} {packets}\n")
    proc.stdin.flush()
    values = proc.stdout.readline().split()
    if len(values) not in (5, 6):
        raise RuntimeError("native UDP driver returned an incomplete result")
    p50, p95, p99 = map(float, values[:3])
    count, rate = int(values[3]), float(values[4])
    if not (0 <= p50 <= p95 <= p99 < math.inf and 0 < rate < math.inf and count == probes + packets):
        raise RuntimeError("invalid native UDP timing or reply count")
    row = {"udp_p50_ms": p50, "udp_p95_ms": p95, "udp_p99_ms": p99,
           "udp_echoes": count, "udp_mbps": rate}
    # Older standalone drivers did not time the first warm-up exchange.
    if len(values) == 6:
        first = float(values[5])
        if not 0 <= first < math.inf:
            raise RuntimeError("invalid native UDP first response time")
        row["first_ms"] = first
    return row


def measure(client, server, directory, target, options, native=None):
    password = secrets.token_hex(24)
    env = dict(os.environ, TSUBASA_PASSWORD=password)
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        front, back = [stack.enter_context(udp()) for _ in range(2)]
        app, wire = front.getsockname()[1], address(back)
        peers = {}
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
            peers[role] = stack.enter_context(running(kind, role, work, cmd, port, password, env, protocol="udp"))
        row = {}
        with resources(row, peers["client"], peers["server"]):
            if native:
                row.update(native_trial(native, app, options.latency_samples, options.udp_count))
            else:
                flow = Traffic(app, target, False, options.latency_samples)
                row.update(flow.udp(options.udp_count, warmup=16))
        return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("baseline", type=Path, help="directory containing the old relay binaries")
    parser.add_argument("--rust-dir", type=Path, default=ROOT / "target/release")
    parser.add_argument("--rounds", type=int, default=6)
    traffic_options(parser, 16384)
    parser.add_argument("--client-cpus")
    parser.add_argument("--server-cpus")
    parser.add_argument("--native-driver", type=Path, help="path to the compiled native_udp.rs fixture")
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
    if args.native_driver:
        (args.out / "driver.txt").write_text("native_udp.rs\n")
    with driver(args.native_driver) as (target, native):
        for i in range(args.rounds):
            order = list(builds) if i % 2 == 0 else list(reversed(builds))
            for client, server in product(("Go", "Rust"), repeat=2):
                for version in order:
                    row = measure(client, server, builds[version], target, args, native)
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
