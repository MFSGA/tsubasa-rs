"""Pair the detailed path counters with their echo counts, preserving direction."""
import csv
import json
import sys
from pathlib import Path

from measure import PAIRS


def summarize(src, dest):
    runs = json.loads(Path(src).read_text())
    if [(r['client'], r['server']) for r in runs] != list(PAIRS):
        raise ValueError("partial path trial set")
    with Path(dest).open("w") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(("client server stage sent received echoed last_100 up0 up1 down0 down1 "
                    "drop_up drop_down slow_up slow_down last_up0 last_up1 last_down0 last_down1").split())
        for r in runs:
            for s in r['stages']:
                w.writerow([r['client'], r['server'], s['stage'], s['sent'], s['received'],
                            s['echoed'], s['last_100'], *s['request_wires'], *s['reply_wires'],
                            *s['dropped_wires'], s.get('slow_up'), s.get('slow_down'),
                            *s.get('last_second_up', ('', '')), *s.get('last_second_down', ('', ''))])


if __name__ == "__main__":
    summarize(*sys.argv[1:])
