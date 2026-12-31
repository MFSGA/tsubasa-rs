"""Bidirectional rate-limited echo fixture with CC, FEC and application overload."""
from contextlib import ExitStack
import csv
import heapq
import math
import os
import secrets
import select
import socket
from statistics import median
import subprocess
import sys
import time

from matrix import HOST, address, stop, udp
from measure import PAIRS

HEADER = ("client server run stage sent received echoed duplicates bytes offered_mbps "
          "echo_mbps p50_ms p95_ms last_100 up_packets down_packets up_bytes down_bytes "
          "up_drops down_drops").split()
CAPACITY = 1_600_000
DEPTH = 32 * 1024
SIZE = 1200


def trial(client, server, iteration):
    if HOST != "127.0.0.1":
        raise ValueError("local fixture")
    env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
    with ExitStack() as stack:
        app, echo, gate, remote, relay = [stack.enter_context(udp()) for _ in range(5)]
        front, target = gate.getsockname(), remote.getsockname()
        ps = []
        for lang, role, sock, dest in [
            (server, "server", remote, ["-upstream", address(echo)]),
            (client, "client", gate, ["-server", address(relay)]),
        ]:
            root = "target/" if lang == "Go" else "target/release/"
            cmd = [root+"tsubasa-"+role, "-listen", address(sock), *dest, "-cc", "-fec"]
            if lang == "Rust":
                cmd.append("-hybrid")
            if role == "client":
                cmd.append("-calibrate=false")
            elif lang == "Go":
                cmd.append("-firewall=false")
            sock.close()
            p = subprocess.Popen(cmd, env=env)
            ps.append(p)
            stack.callback(stop, p)
            time.sleep(.4)
        app.connect(front)
        for sock in (relay, app, echo):
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)

        peer = None
        due = []
        free = [0., 0.]
        stamp = 0
        base = 0
        packets = [(i.to_bytes(4, 'big') + bytes([i % 251])*(SIZE-4)) for i in range(2500)]
        for stage, count, hz in [("warm", 50, 100), ("steady", 400, 700),
                                 ("overload", 1500, 1500), ("recovery", 400, 700)]:
            start = time.monotonic()
            finish = start + count/hz
            # Also collect replies still queued at the end of the offered load.
            until = finish + (1.5 if stage == "overload" else .35)
            sent = {}
            delivered, answers = set(), set()
            delays = []
            last_at = start
            duplicates = 0
            wire, volume, lost = [0, 0], [0, 0], [0, 0]
            while time.monotonic() < until:
                now = time.monotonic()
                while due and due[0][0] <= now:
                    _, _, data, dst = heapq.heappop(due)
                    relay.sendto(data, dst)
                while len(sent) < count and now >= start+len(sent)/hz:
                    key = base+len(sent)
                    sent[key] = time.monotonic()
                    app.send(packets[key])
                wake = min(until, start+len(sent)/hz if len(sent)<count else until,
                           due[0][0] if due else until)
                for rx in select.select([relay, echo, app], [], [],
                                        max(0., wake-time.monotonic()))[0]:
                    data, addr = rx.recvfrom(65536)
                    at = time.monotonic()
                    if rx == relay:
                        down = addr == target
                        if not down:
                            # Go probes from a temporary port before the session starts.
                            peer = addr
                        wire[down] += 1
                        volume[down] += len(data)
                        stamp += 1
                        departure = max(free[down], at)+len(data)/CAPACITY
                        if departure-at > DEPTH/CAPACITY:
                            lost[down] += 1
                            continue
                        free[down] = departure
                        heapq.heappush(due, (departure+.004, stamp, data, peer if down else target))
                        continue
                    payload = data[::-1] if rx == app else data
                    key = int.from_bytes(payload[:4], 'big')
                    if key < base:
                        continue
                    if key not in sent or payload != packets[key]:
                        raise ValueError("bad echo content")
                    seen = answers if rx == app else delivered
                    if key in seen:
                        duplicates += 1
                        continue
                    seen.add(key)
                    if rx == echo:
                        echo.sendto(data[::-1], addr)
                    else:
                        last_at = at
                        delays.append(1000*(at-sent[key]))
            if (any(p.poll() is not None for p in ps) or len(sent)!=count
                    or not answers or not answers.issubset(delivered) or duplicates):
                raise ValueError((client,server,stage,len(sent),len(delivered),len(answers),duplicates))
            if stage != "warm":
                delays.sort()
                last = len(answers.intersection(range(base+count-100,base+count)))
                row = [client, server, iteration, stage, count, len(delivered), len(answers),
                       duplicates, len(answers)*SIZE, round(hz*8*SIZE/1e6,3),
                       round(len(answers)*8*SIZE/(max(finish,last_at)-start)/1e6,3), round(median(delays),3),
                       round(delays[math.ceil(.95*len(delays))-1],3), last, *wire, *volume, *lost]
                print(*row, flush=True)
                yield row
            base += count


if __name__ == "__main__":
    with open(sys.argv[1], "w") as out:
        writer = csv.writer(out, lineterminator="\n")
        writer.writerow(HEADER)
        for i in range(int(sys.argv[2]) if len(sys.argv)>2 else 3):
            for pairing in PAIRS:
                writer.writerows(trial(*pairing, i+1))
                out.flush()
