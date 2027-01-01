"""Recompute the paired medians and per-round wins without rerunning traffic."""
import argparse
import csv
from decimal import Decimal
from itertools import product
from operator import gt, lt
from pathlib import Path
from statistics import median


PAIRS = [
    *product(("Go", "Rust"), repeat=2), ("Mihomo", "Mihomo"),
    *product(("pinned", "candidate"), repeat=2),
]
METRICS = ("tcp_mbps", "udp_mbps", "tcp_p95_ms", "udp_p95_ms", "tcp_p99_ms", "udp_p99_ms")


def read(path, rounds):
    samples = {pair: {} for pair in PAIRS}
    sizes = set()
    with path.open(newline="") as f:
        for row in csv.DictReader(f):
            pair, i = (row["client"], row["server"]), int(row["round"])
            if pair not in samples or i in samples[pair] or not 1 <= i <= rounds:
                raise ValueError(f"unexpected or duplicate trial for {pair} round {i}")
            sizes.add((int(row["tcp_bytes"]), int(row["udp_echoes"])))
            values = tuple(Decimal(row[k]) * (1000 if k.endswith("_ms") else 1) for k in METRICS)
            if not all(x.is_finite() and x > 0 for x in values):
                raise ValueError(f"invalid rates or latencies for {pair} round {i}")
            samples[pair][i] = values
    if rounds < 1 or any(len(group) != rounds for group in samples.values()):
        raise ValueError("incomplete trial set")
    if len(sizes) != 1 or min(sizes.pop()) <= 0:
        raise ValueError("inconsistent trial sizes")
    return samples


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv", type=Path)
    parser.add_argument("--rounds", type=int, default=8)
    args = parser.parse_args()
    samples = read(args.csv, args.rounds)
    print("| Client → server | TCP Mbit/s | UDP Mbit/s | TCP p95 | UDP p95 | TCP p99 | UDP p99 |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: |")
    mid = {}
    for pair, trials in samples.items():
        mid[pair] = [median(col) for col in zip(*trials.values())]
        print("|", " → ".join(pair), "|", " | ".join(f"{x:,.1f}" for x in mid[pair]), "|")
    print("\nRTTs in µs. Changes and wins in column order. Lower RTT wins.")
    for new, old in (("Rust", "Go"), ("candidate", "pinned"), ("candidate", "Mihomo")):
        a, b = (new, new), (old, old)
        print(f"{new} vs {old}")
        for j, (x, y) in enumerate(zip(mid[a], mid[b])):
            better = gt if METRICS[j].endswith("_mbps") else lt
            wins = sum(better(trial[j], samples[b][i][j]) for i, trial in samples[a].items())
            print(f"  {METRICS[j]} {(x / y - 1) * 100:+.1f}% ({wins}/{args.rounds})")


if __name__ == "__main__":
    main()
