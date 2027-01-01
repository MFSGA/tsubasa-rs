"""Compute medians after checking all requested rounds and pairings."""
import argparse
import csv
import math
from collections import defaultdict
from pathlib import Path
from statistics import median

from compare import CASES, FIELDS, PAIRS


def summarize(path, cases, rounds):
    measurements = defaultdict(list)
    drops = defaultdict(list)
    seen = set()
    counts = set()
    with path.open(newline="") as f:
        reader = csv.DictReader(f)
        if reader.fieldnames != list(FIELDS):
            raise ValueError("unexpected columns")
        for row in reader:
            case, i = row["case"], int(row["round"])
            pair = (row["client"], row["server"])
            key = case, i, pair
            if case not in cases or not 1 <= i <= rounds or pair not in PAIRS or key in seen:
                raise ValueError(f"duplicate or unexpected trial {key}")
            seen.add(key)
            if row["error"] or None in row or None in row.values():
                raise ValueError(f"failed or incomplete trial {key}")
            count, elapsed, cpu = map(int, (row["count"], row["elapsed_ns"], row["server_cpu_ms"]))
            cpu_ns = int(row["server_cpu_ns"])
            if cpu_ns <= 0:
                raise ValueError(f"invalid process CPU clock for {key}")
            durations = [int(row[k]) for k in ("p50_ns", "p95_ns", "p99_ns", "p999_ns", "max_ns")]
            memory = [float(row[k]) for k in FIELDS if k.endswith("_mib")]
            if (count not in (65536, 524288) or elapsed <= 0 or cpu < 0 or int(row["client_cpu_ms"]) < 0
                    or not all(math.isfinite(n) and n >= 0 for n in memory)
                    or not 0 < durations[0] <= durations[-1] <= elapsed
                    or sorted(durations) != durations):
                raise ValueError(f"invalid counters for {key}")
            tail = int(row["tail_mean_ns"])
            if not durations[2] <= tail <= durations[-1]:
                raise ValueError(f"invalid tail mean for {key}")
            wave = int(row["open_burst"])
            limit = int(row["warmup_limit_s"])
            warmup = float(row["warmup_ms"])
            if not 1 <= wave <= 512 or not 1 <= limit <= 300 or not math.isfinite(warmup) or warmup <= 0:
                raise ValueError(f"invalid warmup for {key}")
            stats = int(row["chimera_stats"])
            if stats not in (0, 1):
                raise ValueError(f"invalid accounting option for {key}")
            values = [row[role + "_udp_" + name] for role in ("client", "server", "echo")
                      for name in ("sockets", "drops")]
            if any(values):
                counters = list(map(int, values))
                if min(counters[::2]) <= 0 or min(counters[1::2]) < 0:
                    raise ValueError(f"invalid socket counters for {key}")
                drops[case, pair].append(counters[1::2])
            counts.add((count, wave, limit, any(values), stats))
            sizes = CASES[case][2]
            size = sum(sizes) / len(sizes)
            measurements[case, pair].append((
                count * size * 8000 / elapsed, cpu_ns / 1000 / count, cpu_ns * 100 / elapsed,
                *(n / 1000 for n in durations[:4]), tail / 1000, warmup,
                float(row["client_rss_mib"]), float(row["server_rss_mib"]),
            ))
    if len(counts) != 1 or len(seen) != len(cases) * rounds * len(PAIRS):
        raise ValueError("missing trials or inconsistent workload, warmup or counter options")
    stats = counts.pop()[-1]
    for case in cases:
        for pair in PAIRS:
            values = measurements[case, pair]
            totals = tuple(map(sum, zip(*drops[case, pair]))) or ("", "", "")
            yield case, *pair, len(values), *(round(median(col), 3) for col in zip(*values)), stats, *totals


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=Path)
    parser.add_argument("--rounds", type=int, default=8)
    parser.add_argument("--case", action="append", dest="cases", choices=CASES)
    args = parser.parse_args()
    cases = args.cases or ["large", "small", "paced"]
    if not 1 <= args.rounds <= 100 or len(cases) != len(set(cases)):
        parser.error("use 1..100 rounds and no duplicate cases")
    rows = list(summarize(args.input, cases, args.rounds))
    print("case,client,server,runs,mbps,server_cpu_us_per_echo,server_cpu_pct,p50_us,p95_us,p99_us,p999_us,tail_mean_us,warmup_ms,"
          "client_rss_mib,server_rss_mib,chimera_stats,"
          "client_udp_drops,server_udp_drops,echo_udp_drops")
    for row in rows:
        print(*row, sep=",")


if __name__ == "__main__":
    main()
