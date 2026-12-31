"""Append one validated four-pair measure.py run to the incremental report."""
import csv
import json
import statistics
import sys
from pathlib import Path

from measure import PAIRS, REF

src = Path(sys.argv[1])
out = Path(__file__).parent / "results" / "wire.csv"
data = json.loads(src.read_text())
assert data["upstream"] == REF
assert [(r["client"], r["server"]) for r in data["runs"]] == PAIRS
rows = []
for run in data["runs"]:
    samples = run["samples"]
    assert len(samples) == 3
    packets = [s[k] for s in samples for k in ("ping", "bulk")]
    totals = [sum(t[k] for t in packets) for k in ("sent", "received", "echoed", "duplicates")]
    metrics = [statistics.median(s[k][field] for s in samples)
               for k, field in (("ping", "median_ms"), ("ping", "p95_ms"), ("bulk", "mbps"))]
    rows.append([src.stem, run["client"], run["server"], *totals, *metrics])
if out.exists() and any(r[0] == src.stem for r in csv.reader(out.read_text().splitlines())):
    raise ValueError("batch already recorded")
with out.open("a") as f:
    writer = csv.writer(f, lineterminator="\n")
    if not f.tell():
        writer.writerow("batch client server sent received echoed duplicates rtt_median_ms rtt_p95_ms goodput_mbps".split())
    writer.writerows(rows)
