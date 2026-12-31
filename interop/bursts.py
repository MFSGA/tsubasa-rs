"""Sixteen timed requests over a single stream and a delayed local UDP link."""
import csv
from contextlib import ExitStack
from concurrent.futures import ThreadPoolExecutor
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


def trial(client, server, case, run, paired=False, rpc=False):
    rest = case in ("rest0", "rest1")
    if HOST != "127.0.0.1" or (not rest and case not in ("clean", "loss", "pause")):
        raise ValueError("local fixture")
    with ExitStack() as stack:
        def launch(lang, role, addr):
            exe = "target/go-streams" if lang == "Go" else "target/release/examples/migrate"
            p = subprocess.Popen([exe, role, addr, "rest" if rest else "rpc" if rpc else "quick" if paired else "bursts"], stdout=subprocess.PIPE, text=True)
            stack.callback(stop, p)
            return p

        sock = stack.enter_context(udp())
        with udp() as tmp:
            target, wire = address(tmp), tmp.getsockname()
        s = launch(server, "server", target)
        time.sleep(.15)
        c = launch(client, "client", address(sock))
        peers, backs, sid = {}, {}, None
        ports = {}
        records = [[0, 0], [0, 0]]
        drops = (4, 7, 13) if paired else (120, 121, 250)
        size = (4 * 524288 + 16384) if rpc else 16384 if paired else 524288
        queue = []
        counts, lost, big = [0, 0], [0, 0], [0, 0]
        free = [0., 0.]
        wire_bytes = [0, 0]
        small = [0, 0]
        queued = [0., 0.]
        resume = None
        blocked = int(case[-1]) if rest else None
        after = [0, 0]
        resumed_bytes = [0, 0]
        medium = [0, 0]
        last_pass = after_at = None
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
                    if len(peers) >= 8 or not paired and data[:4] != bytes(4):
                        raise ValueError(("unexpected data port", len(peers), len(data)))
                    other = stack.enter_context(udp())
                    peers[src], backs[other] = other, src
                tx, dst = peers[src], wire
            counts[down] += 1
            wire_bytes[down] += len(data)
            small[down] += len(data) <= 200
            # Go can send preflight probes on another session. Check
            # the session of every large packet in the transfer.
            if paired and not down and data[:4] != bytes(4):
                sid = sid or data[:4]
                if data[:4] != sid:
                    raise ValueError("unexpected additional session")
            if paired and sid and data[:4] == sid:
                path = data[4] & 127
                port = dst if down else src
                if not data[4] & 128 or path >= 2 or ports.setdefault(path, port) != port:
                    raise RuntimeError(("port changed", client, server, run, down, path, port, ports))
                if rest and path == blocked:
                    if now - begin >= 1:
                        lost[down] += 1
                        continue
                    if not down:
                        last_pass = now
                if rest and now - begin > 20 and len(data) >= 400:
                    # A lost packet may return as two shorter repair symbols.
                    after[down] += 1
                    resumed_bytes[down] += len(data)
                    medium[down] += int(len(data) < 800)
                    after_at = after_at or now
            if data[:4] != bytes(4) and len(data) >= 800 and (not paired or sid):
                sid = sid or data[:4]
                if data[:4] != sid:
                    raise ValueError(("unexpected additional data session", len(data), big))
                big[down] += 1
                if paired:
                    records[down][path] += 1
                if case == "loss" and (big[down] % 97 == 0 if rpc else big[down] in drops):
                    lost[down] += 1
                    continue
                if case == "pause" and down and big[down] == 4:
                    resume = time.monotonic() + .120
            if resume is not None and time.monotonic() < resume:
                lost[down] += 1
                continue
            arrival = time.monotonic()
            queued[down] = max(queued[down], free[down] - arrival)
            free[down] = max(free[down], arrival) + len(data) / (2_500_000 if rpc else 10_000_000)
            heapq.heappush(queue, (free[down] + .004, sum(counts), tx, data, dst))
        line = c.stdout.read().split()
        if rpc:
            expected = [n // 97 for n in big] if case == "loss" else [0, 0]
            if (s.poll() is not None or c.returncode or line[:2] != ["rpc", str(size)]
                    or not sid or lost != expected or min(big) < 1200
                    or len(line) != (24 if client == "Rust" else 20)):
                raise RuntimeError((client, server, case, counts, lost, line, c.returncode, s.poll()))
            us, overlap = map(int, line[2:4])
            times = [int(v) / 1000 for v in line[4:20]]
            if min(times) <= 0 or not 8 <= overlap <= 16:
                raise ValueError(("insufficient overlap", line))
            stats = line[20:] if client == "Rust" else [""] * 4
            row = [client, server, run, case, size, round(median(times), 4), max(times),
                   *counts, *lost, us, round(size * 8 / us, 3), overlap, *stats, *times,
                   *wire_bytes, *small, *(round(v * 1000, 3) for v in queued)]
            print(*row, flush=True)
            return row
        if rest:
            losses_ok = (sum(lost) > 0 and min(after) >= 8 and min(resumed_bytes) >= 8192 and last_pass is not None
                         and after_at and after_at - last_pass > 20)
        elif case == "pause":
            losses_ok = resume is not None and time.monotonic() >= resume and lost[1] > 0
        else:
            losses_ok = lost == [3 if case == "loss" else 0] * 2
        if (s.poll() is not None or c.returncode or line[:2] != ["bursts", str(size)]
                or not sid or not losses_ok):
            if rest:
                raise RuntimeError((client, server, case, lost, after, resumed_bytes, medium, after_at, last_pass, line))
            raise RuntimeError((client, server, case, counts, lost, line, c.returncode, s.poll()))
        times = [int(v) / 1000 for v in line[2:18]]
        stats = line[18:] if client == "Rust" else [""] * 3
        extra = []
        pings = ""
        if rest and client == "Rust":
            pings = int(stats.pop())
            if pings == 0:
                raise RuntimeError(("no idle ping", client, server, case, line))
        if paired:
            if len(set(ports.values())) != 2 or min(big[d] + medium[d] // 2 for d in (0, 1)) < 16:
                raise RuntimeError(("missing second path", client, server, ports, big))
            extra = [*records[0], *records[1], stats.pop() if client == "Rust" else ""]
        if rest:
            observed = ""
            if server == "Rust":
                stop(s)
                paths = [int(item.split()[1]) for item in s.stdout if item.startswith("stale ")]
                if paths != [blocked]:
                    raise RuntimeError(("stale path", client, server, blocked, paths, lost, after))
                observed = paths[0]
            extra += [blocked, round(after_at - last_pass, 3), *after, *resumed_bytes, *medium, observed, pings]
        if len(times) != 16 or len(stats) != 3 or min(times) <= 0:
            raise ValueError(line)
        row = [client, server, run, case, size, round(median(times), 4), max(times), *counts, *lost,
               *stats, *times, *extra]
        print(*row, flush=True)
        return row


if __name__ == "__main__":
    mode = sys.argv[3] if len(sys.argv) > 3 else None
    paired = mode in ("quick", "pause", "rest")
    with open(sys.argv[1], "w") as f:
        w = csv.writer(f, lineterminator="\n")
        if mode == "rest":
            w.writerow(COLUMNS + ("up0 up1 down0 down1 rust_copies blocked quiet_s "
                                  "after_up after_down bytes_up bytes_down mid_up mid_down rust_stale rust_idle_pings").split())
            with ThreadPoolExecutor(4) as pool:
                for i in range(int(sys.argv[2])):
                    for kind in ("rest0", "rest1"):
                        jobs = [pool.submit(trial, c, s, kind, i + 1, True) for c, s in PAIRS]
                        for job in jobs:
                            w.writerow(job.result())
                            f.flush()
            sys.exit(0)
        if mode == "rpc":
            w.writerow(COLUMNS[:11] + ("elapsed_us mbps overlap rust_sources rust_groups "
                                     "rust_repairs rust_beside").split() + COLUMNS[14:] +
                       "wire_up wire_down small_up small_down max_queue_up_ms max_queue_down_ms".split())
        else:
            w.writerow(COLUMNS + ("up0 up1 down0 down1 rust_copies".split() if paired else []))
        for i in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3):
            for kind in (("pause",) if mode == "pause" else ("clean", "loss")):
                for pair in PAIRS:
                    w.writerow(trial(*pair, kind, i + 1, paired, mode == "rpc"))
                    f.flush()
