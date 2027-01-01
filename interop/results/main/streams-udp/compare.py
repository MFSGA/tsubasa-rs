"""Compare two Chimera transport builds and native controls on Linux loopback."""
import argparse
import csv
import sys
from pathlib import Path
from time import monotonic_ns

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from endpoint_matrix import ROOT, gateway_options, run
from endpoint_traffic import destination


def cpu_wait_us():
    """Host-wide time with runnable tasks waiting for a CPU, if available."""
    try:
        some = Path("/proc/pressure/cpu").read_text().splitlines()[0]
        return int(some.split("total=")[1])
    except (OSError, ValueError, IndexError):
        return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    gateway_options(parser)
    parser.add_argument("output", type=Path)
    parser.add_argument("--mihomo", type=Path, default=ROOT / "target/mihomo")
    parser.add_argument("--rounds", type=int, default=8)
    parser.add_argument("--kib", type=int, default=8192)
    for role in ("client", "server"):
        for build in ("pinned", "candidate"):
            parser.add_argument(f"--{build}-{role}", type=Path, required=True)
    args = parser.parse_args()
    if not (1 <= args.rounds <= 100 and 1 <= args.kib <= 65536):
        parser.error("expect 1..100 rounds of 1..65536 KiB per flow")

    cases = [
        ("Go", "Go"), ("pinned", "candidate"), ("Rust", "Rust"),
        ("candidate", "candidate"), ("Rust", "Go"), ("Mihomo", "Mihomo"),
        ("candidate", "pinned"), ("Go", "Rust"), ("pinned", "pinned"),
    ]
    with args.output.open("x", newline="") as f, destination(args.separate_target) as target:
        writer = None
        for i in range(args.rounds):
            # Each pair of rounds runs in opposite order. Rotate the first
            # case between pairs to spread any startup effects.
            shift = (i // 2) % len(cases)
            order = cases[shift:] + cases[:shift]
            if i % 2:
                order.reverse()
            for client, server in order:
                params = vars(args).copy()
                params["rounds"] = 1
                kinds = []
                for role, label in (("client", client), ("server", server)):
                    if label in ("pinned", "candidate"):
                        params["chimera_" + role] = params[label + "_" + role]
                        label = "Chimera"
                    kinds.append(label)
                start, wait = monotonic_ns(), cpu_wait_us()
                (row,) = run(*kinds, argparse.Namespace(**params), target)
                end_wait, end = cpu_wait_us(), monotonic_ns()
                row["cpu_pressure_pct"] = None
                if wait is not None and end_wait is not None:
                    row["cpu_pressure_pct"] = round(100_000 * (end_wait - wait) / (end - start), 2)
                row.update(client=client, server=server, round=i + 1)
                if writer is None:
                    writer = csv.DictWriter(f, fieldnames=row, lineterminator="\n")
                    writer.writeheader()
                writer.writerow(row)
                f.flush()
                print(i + 1, client, server, row["tcp_mbps"], row["udp_mbps"], flush=True)


if __name__ == "__main__":
    main()
