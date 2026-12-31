"""Drive one session's Streams over two real UDP sockets, including a permanent path cut."""
from contextlib import ExitStack
from collections import deque
import csv
import heapq
import random
import select
import socket
import subprocess
import sys
import time

from matrix import HOST, address, stop, udp
from measure import PAIRS
from migrate import COUNTERS, SIZE, counters

FIELDS = ("client server run case flows echo_bytes elapsed_us echo_mbps ports sids "
          "up0 up1 down0 down1 cut_path lost_up lost_down after_up after_down first_reply_ms max_read_gap_ms").split() + COUNTERS


FLIP = [f"fast_{phase}_{d}" for phase in ("first", "last") for d in ("up", "down")]
START = ("open_ms reply_ms first_up_bytes first_down_bytes first_bulk_up_ms "
         "first_bulk_down_ms first_large_path1_up_ms first_large_path1_down_ms").split()
SWAP = "first_cut first_lost_up first_lost_down first_after_up first_after_down first_gap_ms".split()


TOPOLOGY = {"shared", "independent"}
RATES = {"clear", "line", "fifo", "downlink"} | TOPOLOGY
TRAFFIC = ("wire_up wire_down peak_up_ms peak_down_ms rust_drain_us "
           "rust_restarted rust_measured_us rust_line_loss line_bytes_sec line_all_bytes_sec line_rtt_ms").split()


def trial(client, server, mode, run=1):
    if HOST != "127.0.0.1":
        raise ValueError("local fixture")
    with ExitStack() as resources:
        def bind():
            s = resources.enter_context(udp())
            s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
            return s

        def launch(lang, role, addr):
            exe = "target/go-streams" if lang == "Go" else "target/release/examples/migrate"
            name = mode if mode in ("flip", "gaps") and lang == "Rust" and role == "client" else "lanes"
            if mode in RATES and lang == "Rust" and role == "client":
                name = "rate"
            p = subprocess.Popen([exe, role, addr, name], stdout=subprocess.PIPE, text=True)
            resources.callback(stop, p)
            return p

        front, reserve = bind(), bind()
        server_addr, wire = reserve.getsockname(), address(reserve)
        reserve.close()
        s = launch(server, "server", wire)
        time.sleep(.15)
        c = launch(client, "client", address(front))
        backs, sources, ports = {}, {}, {}
        large, lost, after = [[0, 0], [0, 0]], [0, 0], [0, 0]
        sid, cut, cut_at, gap = None, None, None, None
        pending, serial = [], 0
        skipped = [[0, 0], [0, 0]]
        held = [0, 0]
        opened = mode in ("start", "start_loss")
        began = None
        contact = [None, None]
        length = [None, None]
        primary = [False, False]
        bulk = [None, None]
        secondary = [None, None]
        first_cut, first_stats = None, []
        free = [0., 0.]
        arrived = [[0., 0.], [0., 0.]]
        coverage = [[deque(maxlen=1024) for _ in range(2)] for _ in range(2)]
        rng = [random.Random(run * 10 + i) for i in range(2)]
        served = [[0., 0.], [0., 0.]]
        wire_bytes = [0, 0]
        peak = [0., 0.]
        start = time.monotonic()
        while c.poll() is None:
            now = time.monotonic()
            if s.poll() is not None or now - start > 52:
                raise TimeoutError((client, server, mode, large, lost, after, s.poll()))
            while pending and pending[0][0] <= now:
                _, _, tx, data, dst = heapq.heappop(pending)
                tx.sendto(data, dst)
            delay = min(.01, max(0, pending[0][0] - now)) if pending else .01
            for rx in select.select([front, *sources], [], [], delay)[0]:
                data, addr = rx.recvfrom(65536)
                down = rx != front
                if down:
                    if addr != server_addr:
                        raise RuntimeError("unexpected server")
                    tx, port, dst = front, sources[rx], sources[rx]
                else:
                    if addr not in backs:
                        back = bind()
                        backs[addr], sources[back] = back, addr
                    tx, port, dst = backs[addr], addr, server_addr
                    if sid is None and data[:4] != bytes(4):
                        sid = data[:4]
                if sid is None or data[:4] != sid:
                    if sid is not None and data[:4] != bytes(4):
                        raise RuntimeError("session changed")
                    tx.sendto(data, dst)
                    continue
                path = data[4] & 127
                if path > 1 or not (data[4] & 128) or ports.setdefault(path, port) != port:
                    raise RuntimeError(("unexpected path", client, server, run, mode, path, down,
                                        data[4], len(data), ports, port, large))
                if opened:
                    seen = time.monotonic()
                    began = began or seen
                    if len(data) >= 800:
                        bulk[down] = bulk[down] or seen
                    if path == 0:
                        primary[down] = True
                    if path == 1:
                        if contact[down] is None:
                            contact[down] = seen
                            length[down] = len(data)
                            if not down and mode == "start_loss":
                                lost[down] += 1
                                continue
                        if len(data) >= 800:
                            secondary[down] = secondary[down] or seen
                if mode in ("cut", "cut0", "cut1") and cut is None and sum(large[1]) >= 1024:
                    cut = int(large[0][1] > large[0][0]) if mode == "cut" else int(mode[-1])
                    cut_at = time.monotonic()
                if mode == "swap":
                    # The first outage cuts the busier upload. Restore it
                    # before permanently removing the other route.
                    replies = sum(large[1])
                    if first_cut is None and replies >= 768:
                        first_cut = cut = int(large[0][1] > large[0][0])
                        cut_at = time.monotonic()
                    if cut == first_cut and cut is not None and replies >= 1792:
                        first_stats = [first_cut, *lost, *after, gap]
                        cut, gap = None, None
                        lost, after = [0, 0], [0, 0]
                    if cut is None and replies >= 3328:
                        cut = 1-first_cut
                        cut_at = time.monotonic()
                if path == cut:
                    lost[down] += 1
                    continue
                half = int(sum(large[1]) >= 2800)
                faster = path == (int(down) ^ half)
                extra = 0
                if len(data) >= 800:
                    if mode == "flip":
                        coverage[half][down].append(faster)
                    large[down][path] += 1
                    if mode == "gaps":
                        # Independent per-path loss and reordering clocks.
                        n = large[down][path]
                        if n % 137 in (37, 38):
                            skipped[down][path] += 1
                            lost[down] += 1
                            continue
                        if n % 137 == 82:
                            held[down] += 1
                            extra = .008
                    if cut is not None:
                        after[down] += 1
                        if down and gap is None:
                            gap = round(1000 * (time.monotonic()-cut_at), 3)
                if mode in RATES:
                    # A shared bottleneck has one queue per direction.
                    # Independent links have one per path and direction.
                    wire_bytes[down] += len(data)
                    now = time.monotonic()
                    lane = path if mode == "independent" else 0
                    rate = 4_000_000 if mode in TOPOLOGY else 8_000_000
                    if mode == "downlink" and down:
                        rate = 3_000_000
                    when = max(now, served[down][lane]) + len(data) / rate
                    if mode == "fifo" and when - now > 32768 / rate:
                        lost[down] += 1
                        continue
                    served[down][lane] = when
                    peak[down] = max(peak[down], when - now)
                    if mode == "line" and len(data) >= 800 and rng[down].randrange(23) == 0:
                        lost[down] += 1
                        continue
                    serial += 1
                    latency = .008 if mode in TOPOLOGY else .004
                    heapq.heappush(pending, (when + latency, serial, tx, data, dst))
                elif mode == "flip":
                    serial += 1
                    free[down] = max(free[down], time.monotonic()) + len(data)/6_000_000
                    due = free[down] + (.002 if faster else .014)
                    # Keep FIFO order within a path as the delays change.
                    arrived[down][path] = max(arrived[down][path], due)
                    heapq.heappush(pending, (arrived[down][path], serial, tx, data, dst))
                elif mode == "gaps":
                    serial += 1
                    heapq.heappush(pending, (time.monotonic()+.0015+extra, serial, tx, data, dst))
                elif opened:
                    serial += 1
                    heapq.heappush(pending, (time.monotonic()+.0025, serial, tx, data, dst))
                elif mode == "swap":
                    serial += 1
                    free[down] = max(free[down], time.monotonic()) + len(data)/4_000_000
                    heapq.heappush(pending, (free[down]+.004, serial, tx, data, dst))
                elif mode == "skew" and path != int(down):
                    serial += 1
                    heapq.heappush(pending, (time.monotonic()+.012, serial, tx, data, dst))
                else:
                    tx.sendto(data, dst)
        line = c.stdout.read().split()
        if c.returncode or line[:3] != ["lanes", "16", str(SIZE)] or s.poll() is not None:
            raise RuntimeError((client, server, mode, line, c.returncode, s.poll(), large, lost, after))
        if len(set(ports.values())) != 2 or sid is None:
            raise RuntimeError(("expected two active paths", ports, large))
        if mode == "swap" and (not first_stats or first_stats[-1] is None
                               or not sum(first_stats[1:3]) or min(first_stats[3:5]) < 512
                               or first_cut == cut):
            raise RuntimeError(("first outage not observed", first_stats, cut))
        if mode in ("cut", "cut0", "cut1", "swap") and (min(after) < 512 or not sum(lost) or gap is None):
            raise RuntimeError(("insufficient traffic after interruption", large, lost, after, gap))
        helper = ["", ""]
        if mode == "flip" and client == "Rust":
            helper = list(map(int, line[3:5]))
            del line[3:5]
        if mode == "gaps":
            if min(lost) < 40 or min(held) < 20:
                raise ValueError(("missing gaps", lost, held))
            closed = int(line.pop(3)) if client == "Rust" else ""
        model = [""] * 7
        if mode in RATES and client == "Rust":
            model = line[6:10] + line[3:6]
            if mode == "downlink" and (not 1_500_000 < float(model[4]) < 6_000_000
                                       or min(map(float, model[5:])) <= 0):
                raise RuntimeError(("missing or implausible LINE", server, model))
            del line[3:10]
        us = int(line[3])
        result = [client, server, run, mode, 16, SIZE, us, round(8*SIZE/us, 3), 2, 1,
                  *large[0], *large[1], cut, *lost, *after, gap, int(line[4]) / 1000, *counters(client, line[5:])]
        result.extend(first_stats)
        if mode == "gaps":
            result.extend([*skipped[0], *skipped[1], *held, closed])
        if mode in RATES:
            if (min(wire_bytes) < SIZE or min(map(sum, large)) < 1000
                    or mode == "line" and min(lost) < 100
                    or mode == "fifo" and (sum(lost) == 0 or max(peak) > .004097)
                    or (mode in TOPOLOGY or mode == "clear") and sum(lost)):
                raise RuntimeError(("traffic profile missing", mode, wire_bytes, large, peak, lost))
            result.extend([*wire_bytes, *(round(d * 1000, 3) for d in peak), *model])
        if opened:
            # Contact is bidirectional on both sockets. The scheduler can
            # keep the secondary for reports alone after the opening loss.
            if (not all(primary) or None in contact + bulk or lost[0] != int(mode == "start_loss")
                    or min(map(sum, large)) < 512):
                raise RuntimeError(("path did not join", contact, large, lost))

            def offset(at):
                return round(1000 * (at - began), 3) if at is not None else ""

            result.extend([offset(contact[0]), round(1000 * (contact[1]-contact[0]), 3),
                           *length, *map(offset, bulk + secondary)])
        if mode == "flip":
            for rows in coverage:
                for entries in rows:
                    if len(entries) != 1024:
                        raise RuntimeError(("short change window", large, len(entries)))
                    result.append(sum(entries))
            result.extend(helper)
        print(*result, flush=True)
        return result


if __name__ == "__main__":
    scenarios = sys.argv[3:] or ["clean", "skew", "cut"]
    joining = set(scenarios) <= {"start", "start_loss"}
    rates = set(scenarios) <= RATES
    if (scenarios not in (["swap"], ["flip"], ["gaps"]) and not joining and not rates
            and not set(scenarios) <= {"clean", "skew", "cut", "cut0", "cut1"}):
        raise ValueError(scenarios)
    with open(sys.argv[1], "w") as out:
        w = csv.writer(out, lineterminator="\n")
        columns = {
            "flip": FLIP + ["helper_sources", "helper_repairs"],
            "swap": SWAP,
            "gaps": "lost_up0 lost_up1 lost_down0 lost_down1 held_up held_down rust_gap_groups".split(),
        }
        w.writerow(FIELDS + (TRAFFIC if rates else START if joining else columns.get(scenarios[0], [])))
        for it in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3):
            for case in scenarios:
                for pair in PAIRS:
                    w.writerow(trial(*pair, case, it + 1))
                    out.flush()
