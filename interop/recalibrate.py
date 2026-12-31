"""Move one UDP ceiling twice and restore it, without replacing the session."""
from concurrent.futures import ThreadPoolExecutor
import csv
import select
import sys
import time

from discovery import packet
from measure import PAIRS
from profiles import endpoints

FIELDS = ("client server direction phase cap elapsed_s sent replies longest_run drops "
          "at_cap first_at_cap_ms largest_passed completed").split()
STEPS = (1452, 1273, 948, 1452)
SIZE = 4132


def trial(client, server, direction):
    if direction not in ("up", "down"):
        raise ValueError(direction)
    changed = direction == "down"
    rows = []
    session = None
    # Isolate the sender's length probes from receiver-directed surveys.
    with endpoints(client, server, ["-cc", "-calibrate=false"], False, ["-cc"]) as (app, echo, relay, remote):
        first = time.monotonic() + .8
        peer = None
        seq = 0
        verified = set()
        for step, ceiling in enumerate(STEPS):
            # Require 12 consecutive fresh replies after the first
            # packet at this ceiling. A single passing probe is insufficient.
            start = first if step == 0 else time.monotonic()
            send = start
            base = seq
            arrived = set()
            consecutive = {}
            drops = at_cap = largest = longest = 0
            reached = None
            first_seq = None
            done = False
            while time.monotonic() - start < 75:
                now = time.monotonic()
                if now >= send:
                    seq += 1
                    app.send(packet(seq, 36 if changed else SIZE))
                    send = now + .04
                for sock in select.select([relay, echo, app], [], [], .006)[0]:
                    data, addr = sock.recvfrom(65536)
                    if sock is relay:
                        down = addr == remote
                        if not down:
                            peer = addr
                        if down == changed and len(data) > 800 and data[:4] != bytes(4):
                            session = session or data[:4]
                            if data[:4] != session:
                                raise RuntimeError(("session changed", client, server, step))
                            if len(data) > ceiling:
                                drops += 1
                                continue
                            largest = max(largest, len(data))
                            if len(data) == ceiling:
                                at_cap += 1
                                if reached is None:
                                    first_seq = seq
                                    reached = round((time.monotonic() - start) * 1000, 3)
                        relay.sendto(data, peer if down else remote)
                        continue
                    i = int.from_bytes(data[:4], "big")
                    server_side = sock is echo
                    n = SIZE if changed != server_side else 36
                    if not 0 < i <= seq or data != packet(i, n):
                        raise ValueError(("wrong data", client, server, i, step, len(data)))
                    if server_side:
                        echo.sendto(packet(i, SIZE if changed else 36), addr)
                    else:
                        if i in verified:
                            raise ValueError(("duplicate", i))
                        verified.add(i)
                        if i <= base:
                            continue
                        arrived.add(i)
                        if first_seq is None or i < first_seq:
                            continue
                        # Merge runs on either side, even when the new
                        # reply fills a hole in an older run.
                        left, right = consecutive.get(i-1, 0), consecutive.get(i+1, 0)
                        success = left + 1 + right
                        consecutive[i-left] = consecutive[i+right] = success
                        longest = max(longest, success)
                if longest >= 12 and at_cap >= 12 and (step in (0, 3) or drops):
                    done = True
                    break
            row = [client, server, direction, step, ceiling, round(time.monotonic() - start, 3),
                   seq - base, len(arrived), longest, drops, at_cap, reached, largest, int(done)]
            print("ceiling", *row, flush=True)
            rows.append(row)
            if not done:
                break
    return rows


if __name__ == "__main__":
    with open(sys.argv[1], "w") as file, ThreadPoolExecutor(4) as pool:
        w = csv.writer(file, lineterminator="\n")
        w.writerow(FIELDS)
        failed = []
        for way in sys.argv[2:] or ["up", "down"]:
            jobs = [pool.submit(trial, c, s, way) for c, s in PAIRS]
            for job in jobs:
                rows = job.result()
                w.writerows(rows)
                if len(rows) != len(STEPS) or not all(r[-1] for r in rows):
                    failed.append(rows[-1])
                file.flush()
        if failed:
            raise RuntimeError(("ceiling changes did not finish", failed))
