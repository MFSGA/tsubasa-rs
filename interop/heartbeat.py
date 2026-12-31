"""One-way UDP followed by a fresh echo over the same multiplexed session."""
import csv
import select
import sys
import time
from concurrent.futures import ThreadPoolExecutor

from discovery import packet
from measure import PAIRS
from profiles import endpoints

FIELDS = ("client server run direction sent received bytes small_up small_down "
          "shortest_up gap_up_ms port_changes echo_ms").split()
COUNT = 128
PERIOD = .032
SIZE = 1200


def trial(client, server, run, direction):
    with endpoints(client, server, ["-calibrate=false", "-cc"], False, ["-cc"]) as (app, echo, relay, remote):
        front = dest = session = None
        called = time.monotonic() + .75
        first = last = retry = None
        i = changes = 0
        received = set()
        lengths = []
        tiny = [[], []]
        start = packet(0, 112)
        final = packet(COUNT + 1, 132)
        while time.monotonic() - called < 10:
            now = time.monotonic()
            if called <= now and first is None and retry is None:
                app.send(start)
                retry = now
            if first and i < COUNT and now >= first + i * PERIOD:
                i += 1
                if direction == "up":
                    app.send(packet(i, SIZE))
                else:
                    echo.sendto(packet(i, SIZE), dest)
            if i == COUNT and len(received) == COUNT and last is None:
                app.send(final)
                last = now
            for sock in select.select([app, echo, relay], [], [], .002)[0]:
                data, addr = sock.recvfrom(65536)
                if sock is relay:
                    down = addr == remote
                    if not down:
                        if front and front != addr:
                            changes += 1
                        front = addr
                    if first and first <= now and last is None and data[:4] != bytes(4):
                        session = session or data[:4]
                        if data[:4] != session:
                            raise RuntimeError(("changed SID", client, server))
                        if not down:
                            lengths.append(len(data))
                        if len(data) <= 32:
                            tiny[down].append(now)
                    relay.sendto(data, front if down else remote)
                elif sock is echo and data == start:
                    if dest is not None:
                        raise ValueError("duplicate start")
                    dest = addr
                    echo.sendto(data, addr)
                elif sock is app and data == start:
                    if first is not None:
                        raise ValueError("duplicate start reply")
                    first = time.monotonic() + .15
                elif sock is echo and data == final:
                    if addr != dest:
                        raise ValueError("changed upstream endpoint")
                    echo.sendto(final[::-1], addr)
                elif sock is app and data == final[::-1]:
                    if not last or not session or changes:
                        raise ValueError(("session did not survive", changes))
                    times = [first, *tiny[0], last]
                    gap = max(b-a for a, b in zip(times, times[1:]))
                    # These are wire length bins, not a frame decoder.
                    if direction == "down" and not tiny[0]:
                        raise ValueError(("no short control during download", client, server))
                    result = [client, server, run, direction, i, len(received), SIZE*i,
                              len(tiny[0]), len(tiny[1]), min(lengths, default=0),
                              round(gap*1000, 3), changes, round((time.monotonic()-last)*1000, 3)]
                    print("heartbeat", *result, flush=True)
                    return result
                else:
                    n = int.from_bytes(data[:4], "big")
                    if ((sock is app) != (direction == "down") or (sock is echo and addr != dest)
                            or not 0 < n <= i or n in received or data != packet(n, SIZE)):
                        raise ValueError(("invalid or duplicate", client, server, direction, n))
                    received.add(n)
        raise TimeoutError((client, server, run, direction, i, len(received)))


if __name__ == "__main__":
    with open(sys.argv[1], "w") as f, ThreadPoolExecutor(4) as pool:
        out = csv.writer(f, lineterminator="\n")
        out.writerow(FIELDS)
        for run in range(1, int(sys.argv[2] if len(sys.argv) > 2 else 3) + 1):
            for direction in ("down", "up"):
                jobs = [pool.submit(trial, c, s, run, direction) for c, s in PAIRS]
                for job in jobs:
                    out.writerow(job.result())
                f.flush()
