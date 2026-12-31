"""Sixteen timed requests over a single stream and a delayed local UDP link."""
import csv
from contextlib import ExitStack
import heapq
import select
from statistics import median
import subprocess
import sys
import time

from matrix import HOST, udp, address, stop
from measure import PAIRS

COLUMNS = ("client server run case echo_bytes p50_ms max_ms up_packets down_packets "
           "lost_up lost_down rust_samples rust_rate_Bps rust_held").split() + [
               f"request_{i}_ms" for i in range(1, 17)]


def trial(client, server, case, run):
    if HOST != "127.0.0.1" or case not in ("clean", "loss"):
        raise ValueError("local fixture")
    with ExitStack() as stack:
        def launch(lang, role, addr):
            exe = "target/go-streams" if lang == "Go" else "target/release/examples/migrate"
            p = subprocess.Popen([exe, role, addr, "bursts"], stdout=subprocess.PIPE, text=True)
            stack.callback(stop, p)
            return p

        sock = stack.enter_context(udp())
        with udp() as tmp:
            target, wire = address(tmp), tmp.getsockname()
        s = launch(server, "server", target)
        time.sleep(.15)
        c = launch(client, "client", address(sock))
        peers, backs, sid = {}, {}, None
        queue = []
        counts, lost, big = [0, 0], [0, 0], [0, 0]
        free = [0., 0.]
        begin = time.monotonic()
        while c.poll() is None:
            now = time.monotonic()
            if s.poll() is not None or now - begin > 44:
                raise RuntimeError((client, server, case, counts, lost, s.poll()))
            while queue and queue[0][0] <= now:
                _, _, tx, data, dst = heapq.heappop(queue)
                tx.sendto(data, dst)
            wait = min(.01, max(0., queue[0][0] - now)) if queue else .01
            ready = select.select([sock, *backs], [], [], wait)[0]
            if not ready:
                continue
            rx = ready[0]
            data, src = rx.recvfrom(4096)
            down = rx != sock
            if down:
                if src != wire:
                    raise ValueError("unexpected server")
                tx, dst = sock, backs[rx]
            else:
                if src not in peers:
                    if len(peers) >= 8 or data[:4] != bytes(4):
                        raise ValueError(("unexpected data port", len(peers), len(data)))
                    other = stack.enter_context(udp())
                    peers[src], backs[other] = other, src
                tx, dst = peers[src], wire
            counts[down] += 1
            # Go can send preflight probes on another session. Check
            # the session of every large packet in the transfer.
            if data[:4] != bytes(4) and len(data) >= 800:
                sid = sid or data[:4]
                if data[:4] != sid:
                    raise ValueError(("unexpected additional data session", len(data), big))
                big[down] += 1
                if case == "loss" and big[down] in (120, 121, 250):
                    lost[down] += 1
                    continue
            free[down] = max(free[down], time.monotonic()) + len(data) / 10_000_000
            heapq.heappush(queue, (free[down] + .004, sum(counts), tx, data, dst))
        line = c.stdout.read().split()
        if (s.poll() is not None or c.returncode or line[:2] != ["bursts", "524288"]
                or not sid or lost != [3 if case == "loss" else 0] * 2):
            raise RuntimeError((client, server, case, counts, lost, line, c.returncode, s.poll()))
        times = [int(v) / 1000 for v in line[2:18]]
        stats = line[18:] if client == "Rust" else [""] * 3
        if len(times) != 16 or len(stats) != 3 or min(times) <= 0:
            raise ValueError(line)
        row = [client, server, run, case, 524288, round(median(times), 4), max(times), *counts, *lost,
               *stats, *times]
        print(*row, flush=True)
        return row


if __name__ == "__main__":
    with open(sys.argv[1], "w") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(COLUMNS)
        for i in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3):
            for kind in ("clean", "loss"):
                for pair in PAIRS:
                    w.writerow(trial(*pair, kind, i + 1))
                    f.flush()
