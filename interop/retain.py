"""Observe the last upload stripe during a quiet gap on one open stream."""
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

SIZE = 16 * (72 << 10)
FIELDS = ("client server run case echo_bytes large_up large_down lost_up lost_down "
          "quiet_ms during_up during_down first_up_ms next_request_ms rust_mark_pings "
          "early_bytes early_stripes early_sources early_repairs late_bytes late_stripes "
          "late_sources late_repairs").split()


def trial(client, server, run, mode):
    if HOST != "127.0.0.1":
        raise ValueError("local fixture")
    with ExitStack() as group:
        def launch(lang, role, dst):
            program = "target/go-streams" if lang == "Go" else "target/release/examples/migrate"
            proc = subprocess.Popen([program, role, dst, "retain"], stdout=subprocess.PIPE, text=True)
            group.callback(stop, proc)
            return proc

        peer = group.enter_context(udp())
        peer.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
        fronts, backs = {}, {}
        with udp() as tmp:
            target, wire = address(tmp), tmp.getsockname()
        s = launch(server, "server", target)
        time.sleep(.15)
        c = launch(client, "client", address(peer))
        big, missed, packets = [0, 0], [0, 0], [[], []]
        client_addr = sid = None
        replies = []
        pending = []
        serial = 0
        start = time.monotonic()
        while c.poll() is None:
            now = time.monotonic()
            if now-start > 30 or s.poll() is not None:
                raise RuntimeError((client, server, mode, big, s.poll()))
            while pending and pending[0][0] <= now:
                _, _, sock, data, dst = heapq.heappop(pending)
                sock.sendto(data, dst)
            wait = min(.01, max(0., pending[0][0]-now)) if pending else .01
            for sock in select.select([peer, *backs], [], [], wait)[0]:
                data, src = sock.recvfrom(4096)
                down = sock is not peer
                if down:
                    if src != wire:
                        raise RuntimeError("unexpected server")
                    endpoint = backs[sock]
                else:
                    endpoint = src
                    if src not in fronts:
                        if len(fronts) >= 8 or data[:4] != bytes(4):
                            raise RuntimeError("unexpected data port")
                        back = group.enter_context(udp())
                        back.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
                        fronts[src], backs[back] = back, src
                at = time.monotonic()
                # A Go preflight can use another socket before the transfer.
                if data[:4] != bytes(4) and len(data) >= 800:
                    if sid is None:
                        sid, client_addr = data[:4], endpoint
                    if (data[:4], endpoint) != (sid, client_addr):
                        raise RuntimeError("transfer changed session or endpoint")
                if data[:4] == sid:
                    if endpoint != client_addr:
                        raise RuntimeError("session changed endpoint")
                    packets[down].append(at)
                    if len(data) >= 800:
                        big[down] += 1
                        if mode == "loss" and big[down] in (37, 109, 403):
                            missed[down] += 1
                            continue
                        if down:
                            replies.append(at)
                serial += 1
                heapq.heappush(pending, (at+.004, serial, peer if down else fronts[src], data,
                                         endpoint if down else wire))
        result = c.stdout.read().split()
        if (c.returncode or result[:2] != ["bursts", str(SIZE)] or s.poll() is not None
                or min(big) < 512 or missed != ([3, 3] if mode == "loss" else [0, 0])):
            raise RuntimeError((client, server, run, mode, c.returncode, result, big, missed))
        a, b = max(zip(replies, replies[1:]), key=lambda pair: pair[1]-pair[0])
        if b-a < 2.4:
            raise RuntimeError("missing idle interval")
        during = [[t for t in times if a+.55 < t < b-.25] for times in packets]
        first = round((during[0][0]-a)*1000, 3) if during[0] else ""
        marks = int(result[21]) if client == "Rust" else ""
        held = [""]*8
        if server == "Rust":
            stop(s)
            samples = [list(map(int, line.split()[1:])) for line in s.stdout
                       if line.startswith("held ")]
            if [r[0] for r in samples] != [600, 2200]:
                raise ValueError(("missing samples", samples))
            held = samples[0][1:] + samples[1][1:]
            if len(held) != 8 or held[4] > held[0] or held[5] > held[1]:
                raise ValueError(("retention increased during silence", samples))
        row = [client, server, run, mode, SIZE, *big, *missed, round(1000*(b-a), 3),
               *map(len, during), first, int(result[10])/1000, marks, *held]
        print(*row, flush=True)
        return row


if __name__ == "__main__":
    observed_marks = set()
    released = set()
    with open(sys.argv[1], "w") as f:
        writer = csv.writer(f, lineterminator="\n")
        writer.writerow(FIELDS)
        for i in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3):
            for case in ("clean", "loss"):
                for pair in PAIRS:
                    row = trial(*pair, i+1, case)
                    data = dict(zip(FIELDS, row, strict=True))
                    if data["rust_mark_pings"]:
                        observed_marks.add(pair[1])
                    if (data["early_sources"] or 0) > 32 and not data["late_stripes"]:
                        released.add(pair[0])
                    writer.writerow(row)
                    f.flush()

    if observed_marks != {"Rust", "Go"} or released != {"Rust", "Go"}:
        raise ValueError(("idle watermark not exercised", observed_marks, released))
