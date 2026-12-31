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


HISTORY = ("client server run case requests bytes elapsed_ms dropped samples1 large_controls "
           "after_up0 after_up1 tail_up0 tail_up1 tail_down0 tail_down1 "
           "overall_loss overall_n overlap_loss overlap_n").split()


def trial(client, server, run, case=None):
    width = 256 if case else 1024
    total = 6000 if case else COUNT * len(CAPS)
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
        args = [launch, str(front.getsockname()[1])]
        if case:
            args.append(case)
        proc = subprocess.Popen(args, env=env, stdout=subprocess.PIPE, text=True)
        stack.callback(stop, proc)
        peers, backs, ports = {}, {}, {}
        source = sid = None
        requests = 0
        seen = [[], []]
        # The client permits one outstanding request. For each response
        # the last large upstream packet identifies its sequence number.
        times, replies = [], []
        skipped = controls = alternate = oversized = 0
        until = time.monotonic() + 35
        while proc.poll() is None and service.poll() is None and time.monotonic() < until:
            for sock in select.select([front, echo, *backs], [], [], .003)[0]:
                data, addr = sock.recvfrom(65536)
                if sock is echo:
                    source = source or addr
                    expected = requests.to_bytes(2, "big") + bytes([requests % 256]) * (width - 2)
                    if source != addr or data != expected or requests >= total:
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
                    if case and not down:
                        alternate += int(path == 1)
                        # Only drop small packets on path zero. The application
                        # data is 256 bytes plus its tunnel envelope.
                        affected = (50 <= requests < 950 if case == "past"
                                    else 1050 <= requests < total - 50)
                        if path == 0 and affected and len(data) < 128:
                            controls += 1
                            if controls % 2 == 0:
                                skipped += 1
                                continue
                    if case and len(data) >= 508:
                        oversized += 1
                    if (256 <= len(data) < 400 if case else len(data) >= 1024):
                        if len(seen[down]) != requests - int(down):
                            raise RuntimeError(("extra large packet", client, server, requests, down, len(data)))
                        seen[down].append(path)
                        (replies if down else times).append(time.monotonic())
                tx.sendto(data, dst)
        if (proc.returncode != 0 or service.poll() is not None or len(set(ports.values())) != 2
                or requests != total or any(len(row) != requests for row in seen)):
            raise RuntimeError(("incomplete", client, server, requests, proc.returncode, service.returncode))
        if case:
            line = proc.stdout.read().split()
            if len(line) != 5 or line[0] != "history":
                raise ValueError(("no client counters", line))
            observed = line[1:]
            after = [seen[0][COUNT:].count(j) for j in range(2)]
            tail = [half[-512:].count(j) for half in seen for j in range(2)]
            row = [client, server, run, case, requests, requests * width,
                   round(1000 * (times[-1] - times[0]), 3), skipped, alternate, oversized, *after, *tail, *observed]
            print("overlap", *row, flush=True)
            if skipped < 350 or alternate < 800 or seen[0][:COUNT].count(1) != 0:
                raise ValueError(("insufficient initial contrast", row))
            loss, count, interval, samples = map(float, observed)
            if not (loss > .02 and count > samples > 800 and min(tail[2:]) >= 32):
                raise ValueError(("missing comparison samples", row))
            if case == "past" and (interval > .01 or tail[:2] != [512, 0]):
                raise ValueError(("old loss affected path selection", row))
            if case == "recent" and (interval < .10 or tail[:2] != [0, 512]):
                raise ValueError(("ongoing loss did not change path", row))
            return [row]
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
        history = sys.argv[3:] == ["overlap"]
        writer.writerow(HISTORY if history else FIELDS)
        for n in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3):
            for mode in (("past", "recent") if history else (None,)):
                tasks = [pool.submit(trial, c, s, n + 1, mode) for c, s in PAIRS]
                for t in tasks:
                    writer.writerows(t.result())
                    out.flush()
