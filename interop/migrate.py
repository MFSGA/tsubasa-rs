"""Move 16 concurrent Streams to two fresh sessions of the same local service."""
import csv
from contextlib import ExitStack
import select
import socket
import subprocess
import sys
import time

from matrix import address, stop, udp, HOST
from measure import PAIRS

SIZE = 16 * 512 * 1024
COUNTERS = ("rust_sources rust_groups rust_max_group rust_repairs rust_whole "
            "rust_compact_sources rust_compact_repairs rust_halved rust_departed rust_rerouted").split()
COLUMNS = ("client server run drop_every flows echo_bytes move1_at move2_at elapsed_us "
           "echo_mbps ports sids up_large down_large up_drops down_drops gap1_ms gap2_ms max_read_gap_ms "
           "up0 up1 up2 down0 down1 down2").split() + COUNTERS


def counters(client, fields):
    if client == "Go" and not fields:
        return [""] * len(COUNTERS)
    if client != "Rust" or len(fields) != len(COUNTERS):
        raise RuntimeError(("unexpected coding statistics", client, fields))
    data = list(map(int, fields))
    sources, groups, largest, repairs, whole, compact, compact_repairs, halved, departed, rerouted = data
    if not (0 < compact <= sources and 0 < groups <= sources and 1 <= largest <= 256
            and 0 <= whole <= repairs and compact_repairs == repairs and 0 <= halved <= groups
            and min(departed, rerouted) >= 0):
        raise RuntimeError(("inconsistent coding statistics", data))
    return data


def trial(client, server, period, run=1):
    if HOST != "127.0.0.1":
        raise ValueError("loopback fixture")
    with ExitStack() as stack:
        def bind():
            sock = stack.enter_context(udp())
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
            return sock

        def launch(lang, role, addr):
            exe = "target/go-streams" if lang == "Go" else "target/release/examples/migrate"
            proc = subprocess.Popen([exe, role, addr, "migrate"], stdout=subprocess.PIPE, text=True)
            stack.callback(stop, proc)
            return proc
        front, reserve = bind(), bind()
        remote, addr = reserve.getsockname(), address(reserve)
        reserve.close()
        s = launch(server, "server", addr)
        time.sleep(.15)
        c = launch(client, "client", address(front))
        by_client, by_back = {}, {}
        sessions, active = {}, {}
        counts, drops = [0, 0], [0, 0]
        start = time.monotonic()
        while c.poll() is None:
            if s.poll() is not None or time.monotonic() - start > 55:
                raise TimeoutError((client, server, counts, drops, len(sessions), s.poll()))
            for r in select.select([front, *by_back], [], [], .01)[0]:
                data, sender = r.recvfrom(65536)
                down = r != front
                if not down:
                    if sender not in by_client:
                        if data[:4] != bytes(4):
                            raise RuntimeError("new source did not start with a handshake")
                        back = bind()
                        by_client[sender], by_back[back] = back, sender
                    out, dst = by_client[sender], remote
                else:
                    if sender != remote:
                        raise RuntimeError("unexpected sender")
                    out, dst = front, by_back[r]
                if len(data) >= 800:
                    counts[down] += 1
                    if period and counts[down] % period == 0:
                        drops[down] += 1
                        continue
                    sid = data[:4]
                    active.setdefault(sid, set()).add(dst if down else sender)
                    now = time.monotonic()
                    state = sessions.setdefault(sid, [0, 0, None, None])
                    state[down] += 1
                    if down:
                        state[2] = state[2] or now
                        state[3] = now
                out.sendto(data, dst)
        line = c.stdout.read().split()
        if c.returncode or line[:3] != ["migrated", "16", str(SIZE)] or s.poll() is not None:
            raise RuntimeError((client, server, counts, drops, line, c.returncode, s.poll()))
        at1, at2, us, gap = map(int, line[3:7])
        if not (SIZE // 4 <= at1 < SIZE * 2 // 3 <= at2 < SIZE):
            raise RuntimeError(("switch outside transfer", line))
        groups = list(sessions.values())
        ports = set().union(*active.values())
        if (len(ports) != 3 or len(groups) != 3 or any(len(sources)!=1 for sources in active.values()) or
                any(min(row[:2]) < 16 for row in groups) or (period and not min(drops))):
            raise RuntimeError(("expected three active sessions", client, server, run, period, line,
                                len(by_client), groups, drops))
        gaps = [round(1000 * max(0, new[2] - old[3]), 3) for old, new in zip(groups, groups[1:])]
        result = [client, server, run, period, 16, SIZE, at1, at2, us, round(8 * SIZE / us, 3),
                  len(ports), len(groups), *counts, *drops, *gaps, gap / 1000,
                  *(g[i] for i in (0, 1) for g in groups), *counters(client, line[7:])]
        print(*result, flush=True)
        return result


if __name__ == "__main__":
    with open(sys.argv[1], "w") as f:
        writer = csv.writer(f, lineterminator="\n")
        writer.writerow(COLUMNS)
        for i in range(1, 4):
            for loss in (0, 512):
                for pair in PAIRS:
                    writer.writerow(trial(*pair, loss, i))
                    f.flush()
