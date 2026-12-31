"""Observe real automatic calibration without setting a window on either end."""
import argparse
import csv
import select
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor

from measure import PAIRS
from profiles import endpoints, LO, HI, MAX

# The first traffic contains a consistent larger control alongside the
# missing band. Once it passes, verify a fresh set, including fragmentation.
SEARCH = [1100] * 5 + [410] * 2
VERIFY = [32, 364, 365, 400, 410, 488, 505, 508, 509, 512, 540, 1024,
          1245, 1273, 1452, 4096, 8192] * 3
COLUMNS = ("client server case detect_s verify_s search_sent search_replies "
           "initial_drops verified verify_bytes padded_up padded_down max_down verify_drops").split()


def packet(i, size):
    return i.to_bytes(4, "big") + bytes([i % 251]) * (size - 4)


def trial(client, server, case):
    if case not in {"band", "combined", "dense"}:
        raise ValueError(case)
    search = SEARCH if case != "dense" else [1100]*5 + [410]*6
    cap = MAX if case == "combined" else 1452
    with endpoints(client, server, ["-cc"], False, ["-cc"]) as (app, echo, relay, remote):
        start = time.monotonic()
        backend = None
        query_at = start + .8
        peer = None
        send = start + .8
        i = drops = search_replies = 0
        success = set()
        sent = {}
        verify = None
        counts = [Counter(), Counter()]
        while time.monotonic() - start < 90:
            now = time.monotonic()
            if now >= query_at and verify is None:
                app.send(b"begin")
                query_at = now + (3 if backend else .3)
            if now >= send and backend is not None:
                if verify is None:
                    n = search[i % len(search)]
                else:
                    if i == len(VERIFY):
                        total = time.monotonic() - start
                        row = [client, server, case, round(verify-start, 3), round(total, 3),
                               searches, search_replies, original_drops, i, sum(VERIFY),
                               *(counter[HI+1] for counter in counts), max(counts[1]), drops-original_drops]
                        if min(row[10:12]) < 12 or row[-1] or max(counts[1]) != cap:
                            raise RuntimeError(("profile", row, counts))
                        print("profile", *row, flush=True)
                        return row
                    n = VERIFY[i]
                seq = i if verify is None else 10**6 + i
                if seq in sent:
                    raise TimeoutError(("no reply", client, server, case, seq, n))
                sent[seq] = n
                if verify is None:
                    echo.sendto(packet(seq, n), backend)
                    i += 1
                    send = now + .008
                else:
                    app.send(packet(seq, n))
                    send = now + 3
            for sock in select.select([relay, echo, app], [], [], .005)[0]:
                data, addr = sock.recvfrom(65536)
                if sock is relay:
                    down = addr == remote
                    if not down:
                        peer = addr
                    if verify is not None:
                        counts[down][len(data)] += 1
                    if down and (LO <= len(data) <= HI or len(data) > cap):
                        drops += 1
                        continue
                    relay.sendto(data, peer if down else remote)
                    continue
                if sock is echo and data == b"begin":
                    backend = addr
                    continue
                seq = int.from_bytes(data[:4], "big")
                if seq not in sent or data != packet(seq, sent[seq]):
                    raise ValueError(("payload", seq, len(data)))
                if sock is echo:
                    echo.sendto(data, addr)
                    continue
                if verify is None:
                    search_replies += 1
                    if len(data) == 410:
                        success.add(seq)
                    if len(success) >= 8 and drops:
                        verify = time.monotonic()
                        original_drops, searches = drops, i
                        i, send = 0, verify + .1
                elif seq == 10**6 + i:
                    i += 1
                    send = time.monotonic()
        if case == "dense" and verify is None:
            # Diagnostic for a report interval containing several lost
            # sizes. Keep every timeout visible alongside the successes.
            print("no detection in 90s", client, server, i, drops, flush=True)
            return [client, server, case, None, None, i, search_replies, drops, 0, 0, 0, 0, 0, 0]
        raise TimeoutError((client, server, case, i, drops, search_replies, len(success), counts))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output")
    parser.add_argument("cases", nargs="*")
    parser.add_argument("--repeat", type=int, default=1)
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("repeat count must be positive")
    with open(args.output, "w") as output, ThreadPoolExecutor(4) as pool:
        w = csv.writer(output, lineterminator="\n")
        w.writerow(COLUMNS + (["run"] if args.repeat > 1 else []))
        for run in range(1, args.repeat + 1):
            for scenario in args.cases or ["band", "combined"]:
                jobs = [pool.submit(trial, c, s, scenario) for c, s in PAIRS]
                for job in jobs:
                    w.writerow(job.result() + ([run] if args.repeat > 1 else []))
                    output.flush()
