"""Recompute the paired medians from the raw Linux loopback trials."""
import csv
from collections import Counter
from decimal import Decimal
from itertools import product
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parent
PAIRS = [("Go", "Go"), ("Rust", "Go"), ("Go", "Rust"), ("Rust", "Rust")]


def read(name):
    with (ROOT / name).open() as f:
        return list(csv.DictReader(f))


def pooled(rows):
    for r in rows:
        if r["series"] == "candidate":
            yield r
        elif r["series"] == "repeat":
            yield dict(r, round=int(r["round"]) + 8)


def summarize(label, rows, proto, rounds):
    expected = Counter(product(range(1, rounds + 1), ("before", "after"), PAIRS))
    actual = Counter((int(r["round"]), r["build"], (r["client"], r["server"])) for r in rows)
    if actual != expected:
        raise ValueError(f"incomplete pairing in {label}")
    if any(int(r["udp_echoes"]) != 18432 for r in rows):
        raise ValueError(f"UDP count in {label}")
    if proto == "tcp" and any(int(r["tcp_bytes"]) != 33554432 for r in rows):
        raise ValueError(f"TCP count in {label}")
    pressure = median(Decimal(r["cpu_pressure_pct"]) for r in rows)
    print(f"{label}  {proto.upper()}  {rounds} rounds  CPU pressure {pressure:.1f}%")
    for build in ("before", "after"):
        for client, server in PAIRS:
            trials = [r for r in rows if (r["build"], r["client"], r["server"]) == (build, client, server)]
            rate, p95, p99 = (median(Decimal(r[f"{proto}_{k}"]) for r in trials)
                              for k in ("mbps", "p95_ms", "p99_ms"))
            print(f"  {build} {client} -> {server}  {rate:.1f} Mbit/s  p95 {p95*1000:.1f} us  p99 {p99*1000:.1f} us")


def main():
    relays, streams = read("relays.csv"), read("streams.csv")
    for paths in ("1", "2"):
        both = [r for r in pooled(relays) if r["paths"] == paths and r["driver"] == "native"]
        summarize(f"combined native paths={paths}", both, "udp", 16)
        for series, driver, n in (("candidate", "native", 8), ("repeat", "native", 8),
                                  ("candidate", "python", 4), ("local", "native", 4),
                                  ("local", "python", 4)):
            rows = [r for r in relays if (r["series"], r["driver"], r["paths"]) == (series, driver, paths)]
            flag = "1" if paths == "2" else "0"
            if any(r["cc"] != flag or r["fec"] != flag for r in rows):
                raise ValueError("inconsistent path settings")
            summarize(f"{series} {driver} paths={paths}", rows, "udp", n)
    for series, n in (("combined", 16), ("candidate", 8), ("repeat", 8), ("local", 4)):
        rows = list(pooled(streams)) if series == "combined" else [r for r in streams if r["series"] == series]
        for proto in ("tcp", "udp"):
            summarize(f"{series} Streams", rows, proto, n)
    if (len(relays), len(streams)) != (448, 160):
        raise ValueError("unexpected trial count")


if __name__ == "__main__":
    main()
