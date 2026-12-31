"""Change the UDP route twice while the old path still carries real traffic."""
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

COLUMNS = ("client server run case flows echo_bytes elapsed_us echo_mbps ports sids move1_at move2_at "
           "up0 up1 up2 down0 down1 down2 dropped_up dropped_down retired_up retired_down "
           "late_up late_down mtu_up mtu_down gap1_ms gap2_ms max_read_gap_ms").split() + COUNTERS


def trial(client, server, mode, run=1):
    if HOST != "127.0.0.1" or mode not in ("late", "cutover", "smaller", "outage"):
        raise ValueError("unexpected migration fixture")
    with ExitStack() as stack:
        def bind():
            s = stack.enter_context(udp())
            s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
            return s

        def launch(lang, role, addr):
            exe = "target/go-streams" if lang == "Go" else "target/release/examples/migrate"
            name = "outage" if lang == "Rust" and mode == "outage" else "migrate"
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
        first, last = [None] * 3, [None] * 3
        total = [[0, 0, 0], [0, 0, 0]]
        counts, lost, late, retired, large = ([0, 0] for _ in range(5))
        pending = []
        serial = 0
        start = time.monotonic()
        while c.poll() is None:
            now = time.monotonic()
            if s.poll() is not None or now - start > 55:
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
                if sid == bytes(4) or (port not in paths and (down or len(data) < 600)):
                    # Go checks other candidate endpoints in advance. Only an
                    # actual data flight on a port changes the live path.
                    tx.sendto(data, dst)
                    continue
                if port not in paths:
                    if live >= 2:
                        raise RuntimeError(("fourth data port", total, len(data)))
                    live += 1
                    paths[port] = live
                path = paths[port]
                if len(data) >= 600 and sessions.setdefault(sid, path) != path:
                    raise RuntimeError("a session moved between ports")
                if len(data) >= 600:
                    counts[down] += 1
                    if mode == "smaller" and path and len(data) > 948:
                        large[down] += 1
                        continue
                    if counts[down] % 256 == 0:
                        lost[down] += 1
                        continue
                serial += 1
                due = time.monotonic() + (.008, .004, .002)[path]
                heapq.heappush(pending, (due, serial, path, down, tx, data, dst))
        line = c.stdout.read().split()
        if c.returncode or line[:3] != ["migrated", "16", str(SIZE)] or s.poll() is not None:
            raise RuntimeError((client, server, mode, total, lost, late, retired, large, line))
        a, b, us, gap = map(int, line[3:7])
        if not (SIZE // 4 <= a < SIZE * 2 // 3 <= b < SIZE):
            raise ValueError(("move times", line))
        if (len(sessions) != 3 or len(paths) != 3 or min(map(min, total)) < 16
                or min(lost) == 0 or (mode == "late" and sum(late) == 0)
                or (mode in ("cutover", "outage") and sum(retired) == 0)
                or (mode == "smaller" and sum(large) == 0)):
            raise RuntimeError(("incomplete trial", mode, total, lost, late, retired, large))
        gaps = [round(1000 * max(0, first[i + 1] - last[i]), 3) for i in range(2)]
        row = [client, server, run, mode, 16, SIZE, us, round(8 * SIZE / us, 3),
               len(paths), len(sessions), a, b, *total[0], *total[1], *lost,
               *retired, *late, *large, *gaps, gap / 1000, *counters(client, line[7:])]
        if mode == "outage" and client == "Rust" and int(row[-2]) != 2:
            raise ValueError(("expected both retired transports", row))
        print(*row, flush=True)
        return row


if __name__ == "__main__":
    with open(sys.argv[1], "w") as output:
        w = csv.writer(output, lineterminator="\n")
        w.writerow(COLUMNS)
        for i in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3):
            for case in sys.argv[3:] or ["late", "cutover", "smaller"]:
                for pair in PAIRS:
                    w.writerow(trial(*pair, case, i + 1))
                    output.flush()
