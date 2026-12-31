"""Verify a change of active return paths on one ordinary authenticated session."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import csv
import os
import secrets
import select
import subprocess
import sys
import time

from matrix import HOST, address, stop, udp
from measure import PAIRS

COUNT = 1000
CAPS = [2, 1, 0]
FIELDS = ("client server run cap requests bytes elapsed_ms up0 up1 down0 down1 "
          "tail_up0 tail_up1 tail_down0 tail_down1 last_minority last_minority_ms").split()


def trial(client, server, run):
    if HOST != "127.0.0.1":
        raise ValueError("loopback only")
    env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
    with ExitStack() as stack:
        echo, front, unused = [stack.enter_context(udp()) for _ in range(3)]
        remote = unused.getsockname()
        cmd = ["target/" + ("" if server == "Go" else "release/") + "tsubasa-server",
               "-listen", address(unused), "-upstream", address(echo)]
        if server == "Go":
            cmd.append("-firewall=false")
        unused.close()
        service = subprocess.Popen(cmd, env=env)
        stack.callback(stop, service)
        time.sleep(.5)
        launch = "target/go-limits" if client == "Go" else "target/release/examples/limits"
        proc = subprocess.Popen([launch, str(front.getsockname()[1])], env=env)
        stack.callback(stop, proc)
        peers, backs, ports = {}, {}, {}
        source = sid = None
        requests = 0
        seen = [[], []]
        # The client permits one outstanding request. For each response
        # the last large upstream packet identifies its sequence number.
        times, replies = [], []
        until = time.monotonic() + 20
        while proc.poll() is None and service.poll() is None and time.monotonic() < until:
            for sock in select.select([front, echo, *backs], [], [], .003)[0]:
                data, addr = sock.recvfrom(65536)
                if sock is echo:
                    source = source or addr
                    expected = requests.to_bytes(2, "big") + bytes([requests % 256]) * 1022
                    if source != addr or data != expected or requests >= COUNT * len(CAPS):
                        raise ValueError(("unexpected upstream payload", addr, requests, len(data)))
                    echo.sendto(bytes(b ^ 255 for b in data), addr)
                    requests += 1
                    continue
                down = sock is not front
                if down:
                    if addr != remote:
                        raise RuntimeError("unexpected server")
                    endpoint = backs[sock]
                    tx, dst = front, endpoint
                else:
                    endpoint = addr
                    if addr not in peers:
                        if len(peers) >= 2:
                            raise RuntimeError("unexpected client port")
                        back = stack.enter_context(udp())
                        peers[addr], backs[back] = back, addr
                    tx, dst = peers[addr], remote
                # A classic handshake reply starts with the negotiated
                # session ID. Only subsequent packets have a path counter.
                if not down and sid is None and data[:4] != bytes(4):
                    sid = data[:4]
                if sid is not None:
                    path = data[4] & 127
                    if data[:4] != sid or path >= 2 or ports.setdefault(path, endpoint) != endpoint:
                        raise ValueError(("path or session changed", client, server, path, ports, endpoint))
                    if len(data) >= 1024:
                        if len(seen[down]) != requests - int(down):
                            raise RuntimeError(("extra large packet", client, server, requests, down, len(data)))
                        seen[down].append(path)
                        (replies if down else times).append(time.monotonic())
                tx.sendto(data, dst)
        if (proc.returncode != 0 or service.poll() is not None or len(set(ports.values())) != 2
                or requests != COUNT * len(CAPS) or any(len(row) != requests for row in seen)):
            raise RuntimeError(("incomplete", client, server, requests, proc.returncode, service.returncode))
        rows = []
        for i, cap in enumerate(CAPS):
            a, b = i * COUNT, (i + 1) * COUNT
            values = [half[a:b].count(j) for half in seen for j in range(2)]
            tail = [half[b - 256:b].count(j) for half in seen for j in range(2)]
            minor = int(tail[2] > tail[3])
            last = max((j + 1 for j, p in enumerate(seen[1][a:b]) if p == minor), default=0)
            row = [client, server, run, cap, COUNT, COUNT * 1024, round(1000 * (times[b - 1] - times[a]), 3),
                   *values, *tail, last, round(1000 * (replies[a + last - 1] - times[a]), 3) if last else 0]
            print("limits", *row, flush=True)
            if (min(tail[:2]) < 32 or (cap == 1 and min(tail[2:]) != 0)
                    or (cap != 1 and min(tail[2:]) < 32)):
                raise RuntimeError(("unexpected active paths", row))
            rows.append(row)
        return rows


if __name__ == "__main__":
    with ThreadPoolExecutor(4) as pool, open(sys.argv[1], "w") as out:
        writer = csv.writer(out, lineterminator="\n")
        writer.writerow(FIELDS)
        for n in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3):
            tasks = [pool.submit(trial, c, s, n + 1) for c, s in PAIRS]
            for t in tasks:
                writer.writerows(t.result())
                out.flush()
