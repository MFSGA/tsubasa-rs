"""Record Linux CPU pressure between trial results from compare_*.py."""
import argparse
import csv
from pathlib import Path
import subprocess
import time

COMPILERS = {"rustc", "rust-lld", "cc1", "cc1plus", "ld.lld", "clang", "gcc"}


def pressure():
    for line in Path("/proc/pressure/cpu").read_text().splitlines():
        if line.startswith("some "):
            return int(line.split("total=")[1])
    raise RuntimeError("Linux CPU pressure data unavailable")


def compilers():
    count = 0
    for path in Path("/proc").glob("[0-9]*/comm"):
        try:
            name = path.read_text().strip()
        except (OSError, UnicodeDecodeError):
            continue
        count += name in COMPILERS
    return count


def observe(output, command):
    with output.open("x", newline="") as f:
        writer = csv.writer(f, lineterminator="\n")
        writer.writerow(["round", "build", "client", "server", "cpu_pressure_pct", "compilers_at_end"])
        start, initial = time.monotonic(), pressure()
        with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as process:
            for line in process.stdout:
                print(line, end="", flush=True)
                cols = line.split()
                if len(cols) < 6 or not cols[0].isdigit() or cols[1] not in ("before", "after"):
                    continue
                now, total = time.monotonic(), pressure()
                percent = (total - initial) / (now - start) / 10_000
                writer.writerow([*cols[:4], round(percent, 2), compilers()])
                f.flush()
                start, initial = now, total
            return process.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("command", nargs="+")
    args = parser.parse_args()
    raise SystemExit(observe(args.output, args.command))
