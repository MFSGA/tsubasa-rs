"""Alternate two Rust gateway builds with one unchanged Go control on Linux."""
import argparse
from itertools import product
from pathlib import Path

from endpoint_matrix import ROOT, gateway_options, run, write
from endpoint_traffic import destination, summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    gateway_options(parser)
    parser.add_argument("out", type=Path)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--kib", type=int, default=4096)
    args = parser.parse_args()
    if not (1 <= args.rounds <= 100 and 1 <= args.kib <= 65536):
        parser.error("expect 1..100 rounds of 1..65536 KiB per flow")
    versions = ("before", "after")
    builds = dict(zip(versions, (args.baseline, args.rust_gateway)))
    for file in (*builds.values(), ROOT / "target/go-gateway"):
        if not file.is_file():
            parser.error(f"missing gateway {file}")
    args.out.mkdir(parents=True)
    (args.out / "upstream.rev").write_bytes((ROOT / "interop/upstream.rev").read_bytes())
    samples = {v: [] for v in versions}
    with destination(args.separate_target) as target:
        for i in range(args.rounds):
            order = versions if i % 2 == 0 else versions[::-1]
            for client, server in product(("Go", "Rust"), repeat=2):
                for version in order:
                    opts = argparse.Namespace(**(vars(args) | {"rounds": 1, "rust_gateway": builds[version]}))
                    row, = run(client, server, opts, target)
                    row["round"] = i + 1
                    samples[version].append(row)
                    print(i + 1, version, client, server, row["tcp_mbps"], row["udp_mbps"], flush=True)
    for version, rows in samples.items():
        write(args.out / f"{version}.csv", rows)
    write(args.out / "summary.csv", [{"build": version, **r}
                                     for version, rows in samples.items() for r in summary(rows)])


if __name__ == "__main__":
    main()
