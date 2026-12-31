"""Change the UDP route repeatedly while the old path still carries real traffic."""
import csv
from contextlib import ExitStack
import heapq
import select
import socket
import subprocess
import sys
import time

from matrix import HOST, address, stop, udp
from measure import PAIRS
from migrate import COUNTERS, SIZE, counters

def columns(n):
    return ("client server run case flows echo_bytes elapsed_us echo_mbps ports sids".split() +
            [f"move{i}_at" for i in range(1, n)] +
            [f"{d}{i}" for d in ("up", "down") for i in range(n)] +
            "dropped_up dropped_down retired_up retired_down late_up late_down mtu_up mtu_down".split() +
            [f"gap{i}_ms" for i in range(1, n)] + ["max_read_gap_ms"] + COUNTERS)


def trial(client, server, mode, run=1, series=False):
    delays = (.008, .004, .002, .006, .003, .005) if series else (.008, .004, .002)
    ceilings = (1452, 948, 1273, 1024, 1452, 948) if series else (1452, 948, 948)
    milestones = [i * 16 * 80 * 1024 for i in range(1, 6)] if series else [SIZE // 4, SIZE * 2 // 3]
    n = len(delays)
    if HOST != "127.0.0.1" or mode not in ("late", "cutover", "smaller", "outage", "opening", "notices", "deaf", "proof"):
        raise ValueError("unexpected migration fixture")
    with ExitStack() as stack:
        def bind():
            s = stack.enter_context(udp())
            s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
            return s

        def launch(lang, role, addr):
            exe = "target/go-streams" if lang == "Go" else "target/release/examples/migrate"
            name = "outage" if lang == "Rust" and mode == "outage" else "migrate"
            if series:
                name = "series"
            proc = subprocess.Popen([exe, role, addr, name], stdout=subprocess.PIPE, text=True)
            stack.callback(stop, proc)
            return proc

        front, reserve = bind(), bind()
        remote, addr = reserve.getsockname(), address(reserve)
        reserve.close()
        s = launch(server, "server", addr)
        time.sleep(.15)
        c = launch(client, "client", address(front))
        by_client, by_back, sessions, paths = {}, {}, {}, {}
        live = -1
        muted, interrupted = {}, {}
        refused = 0
        first, last = [None] * n, [None] * n
        total = [[0] * n, [0] * n]
        counts, lost, late, retired, large = ([0, 0] for _ in range(5))
        pending = []
        serial = 0
        start = time.monotonic()
        while c.poll() is None:
            now = time.monotonic()
            if s.poll() is not None:
                raise RuntimeError(("server exited", s.returncode, client, server, mode, live, total))
            if now - start > 55:
                raise TimeoutError((client, server, mode, total, lost, late, retired, large))
            while pending and pending[0][0] <= now:
                _, _, path, down, tx, data, dst = heapq.heappop(pending)
                if path < live and mode in ("cutover", "outage"):
                    retired[down] += 1
                    continue
                if len(data) >= 600:
                    total[down][path] += 1
                    if path < live:
                        late[down] += 1
                    if down:
                        first[path] = first[path] or now
                        last[path] = now
                tx.sendto(data, dst)
            wait = min(.01, max(0, pending[0][0] - now)) if pending else .01
            for rx in select.select([front, *by_back], [], [], wait)[0]:
                data, src = rx.recvfrom(65536)
                down = rx != front
                if down:
                    if src != remote:
                        raise RuntimeError("unexpected server address")
                    tx, dst = front, by_back[rx]
                    port = dst
                else:
                    if src not in by_client:
                        if data[:4] != bytes(4) or len(by_client) >= 16:
                            raise RuntimeError(("unexpected port", len(by_client)))
                        back = bind()
                        by_back[back] = src
                        by_client[src] = back
                    tx, dst = by_client[src], remote
                    port = src
                sid = data[:4]
                if (mode in ("opening", "notices", "deaf", "proof") and not down and live >= 0
                        and sid != bytes(4) and len(data) >= 58):
                    # Lose the first packet carrying the new SID, potentially
                    # already combined with data. Opening applies to short
                    # packets until the first bulk flight. Notices continues
                    # dropping short packets even when that flight has passed.
                    # Deaf also drops the bulk flight. Tiny liveness packets
                    # which cannot carry the declaration may still pass.
                    if port not in paths and port not in muted:
                        span = {"opening": .004, "notices": .10, "deaf": .16, "proof": .25}[mode]
                        interrupted[port] = now
                        muted[port] = now + span
                        refused += 1
                        continue
                    if mode == "proof" and port in muted and port in paths and first[paths[port]] is not None:
                        muted[port] = 0.
                    if (now < muted.get(port, 0.) and (mode != "opening" or port not in paths)
                            and (mode == "deaf" or len(data) < 600)):
                        refused += 1
                        continue
                if sid == bytes(4) or (port not in paths and (down or len(data) < 600)):
                    # Go checks other candidate endpoints in advance. Only an
                    # actual data flight on a port changes the live path.
                    tx.sendto(data, dst)
                    continue
                if port not in paths:
                    if live >= n - 1:
                        raise RuntimeError(("unexpected additional data port", total, len(data)))
                    live += 1
                    paths[port] = live
                path = paths[port]
                if len(data) >= 600 and sessions.setdefault(sid, path) != path:
                    raise RuntimeError("a session moved between ports")
                if len(data) >= 600:
                    counts[down] += 1
                    if mode == "smaller" and len(data) > ceilings[path]:
                        large[down] += 1
                        continue
                    if counts[down] % 256 == 0:
                        lost[down] += 1
                        continue
                serial += 1
                due = time.monotonic() + delays[path]
                heapq.heappush(pending, (due, serial, path, down, tx, data, dst))
        line = c.stdout.read().split()
        if c.returncode or line[:3] != ["migrated", "16", str(SIZE)] or s.poll() is not None:
            raise RuntimeError((client, server, mode, total, lost, late, retired, large, line))
        *moves, us, gap = map(int, line[3:n + 4])
        if not all(low <= at < high for low, at, high in
                   zip(milestones, moves, milestones[1:] + [SIZE], strict=True)):
            raise ValueError(("move times", line))
        if (len(sessions) != n or len(paths) != n or min(map(min, total)) < 16
                or min(lost) == 0 or (mode == "late" and sum(late) == 0)
                or (mode in ("cutover", "outage") and sum(retired) == 0)
                or (mode == "smaller" and sum(large) == 0)):
            raise RuntimeError(("incomplete trial", mode, total, lost, late, retired, large))
        gaps = [round(1000 * max(0, first[i + 1] - last[i]), 3) for i in range(n - 1)]
        row = [client, server, run, mode, 16, SIZE, us, round(8 * SIZE / us, 3),
               len(paths), len(sessions), *moves, *total[0], *total[1], *lost,
               *retired, *late, *large, *gaps, gap / 1000, *counters(client, line[n + 4:])]
        if mode == "outage" and client == "Rust" and int(row[-2]) != 2:
            raise ValueError(("expected both retired transports", row))
        if series:
            if mode in ("opening", "notices", "deaf", "proof") and len(set(paths).intersection(muted)) != n - 1:
                raise ValueError(("missing initial loss", len(muted), paths))
            row.append(refused)
            if server == "Rust":
                stop(s)
                queue = [list(map(int, item.split()[1:])) for item in s.stdout
                         if item.startswith("queued ")]
                if len(queue) != n - 1 or any(drops for _, _, drops in queue):
                    raise RuntimeError(("server queue", queue))
                row += [max(v) for v in zip(*queue, strict=True)]
            else:
                row += [""] * 3
            ports = sorted(paths, key=paths.get)
            row += [round(1000 * (first[i] - interrupted[port]), 3) if port in interrupted else ""
                    for i, port in enumerate(ports[1:], start=1)]
        print(*row, flush=True)
        return row


if __name__ == "__main__":
    with open(sys.argv[1], "w") as output:
        w = csv.writer(output, lineterminator="\n")
        series = sys.argv[3:4] == ["series"]
        w.writerow(columns(6) + "opening_drops queue_peak_packets queue_peak_bytes queue_drops".split() + [f"resume{i}_ms" for i in range(1,6)] if series else columns(3))
        modes = sys.argv[4:] if series else sys.argv[3:]
        for i in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3):
            for case in modes or ["late", "cutover", "smaller"]:
                for pair in PAIRS:
                    w.writerow(trial(*pair, case, i + 1, series))
                    output.flush()
