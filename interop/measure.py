"""Repeatable binary-to-binary UDP benchmark. Payload checks cover both directions."""
import argparse
import json
import math
import os
import platform
import secrets
import select
import statistics
import subprocess
import time
from contextlib import ExitStack
from pathlib import Path

from matrix import address, stop, udp

PAIRS = [('Go', 'Go'), ('Rust', 'Go'), ('Go', 'Rust'), ('Rust', 'Rust')]
REF = Path(__file__).with_name("upstream.rev").read_text().strip()


def traffic(app, echo, base, count, size, window):
    pending = {}
    requests, replies = set(), set()
    stamps = {}
    packets = [(base+i).to_bytes(4, 'big') + bytes([i % 251])*(size-4) for i in range(count)]
    sent = duplicates = 0
    begin = time.monotonic_ns()
    while sent < count or pending:
        while sent < count and len(pending) < window:
            pending[sent] = time.monotonic_ns()
            app.send(packets[sent])
            sent += 1
        for sock in select.select([echo, app], [], [], 0.005)[0]:
            data, peer = sock.recvfrom(65536)
            now = time.monotonic_ns()
            if sock == app:
                data = data[::-1]
            i = int.from_bytes(data[:4], 'big') - base
            if i < 0:
                continue  # Late packet from an earlier measurement.
            if i >= sent or data != packets[i]:
                raise ValueError("invalid payload")
            seen = requests if sock is echo else replies
            if i in seen:
                duplicates += 1
                continue
            seen.add(i)
            if sock is echo:
                echo.sendto(data[::-1], peer)
            elif i in pending:
                stamps[i] = now - pending.pop(i)
        now = time.monotonic_ns()
        while pending and now - pending[next(iter(pending))] > 500_000_000:
            pending.pop(next(iter(pending)))
        if now - begin > 20_000_000_000:
            raise TimeoutError("traffic stalled")
    elapsed = time.monotonic_ns() - begin
    latencies = sorted(stamps.values())
    if not latencies:
        raise RuntimeError("no valid replies")
    return dict(sent=sent, received=len(requests), echoed=len(stamps), duplicates=duplicates,
                size=size, window=window, elapsed_ns=elapsed,
                mbps=round(8000 * size * len(stamps) / elapsed, 3),
                median_ms=round(statistics.median(latencies)/1e6, 4),
                p95_ms=round(latencies[math.ceil(len(latencies)*0.95)-1]/1e6, 4),
                p99_ms=round(latencies[math.ceil(len(latencies)*0.99)-1]/1e6, 4),
                rtt_ns=[stamps.get(i) for i in range(count)] if window == 1 else None)


def run(client, server, args):
    with ExitStack() as stack:
        app, echo, front, back = [stack.enter_context(udp()) for _ in range(4)]
        dest, wire = front.getsockname(), address(back)
        env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
        commands = []
        for lang, role, sock, link, flags in [
            (server, "server", back, ["-upstream", address(echo)], ["-firewall=false"]),
            (client, "client", front, ["-server", wire], ["-calibrate=false"]),
        ]:
            root = "target/" if lang == "Go" else "target/release/"
            cmd = [root + "tsubasa-" + role, "-listen", address(sock), *link]
            if lang == "Go":
                cmd.extend(flags)
            elif args.handshake:
                cmd.append("-" + args.handshake)
            if args.paths > 1 and role == 'client':
                cmd.extend(["-paths", str(args.paths)])
            if args.cc:
                cmd.append("-cc")
            if args.fec:
                cmd.append("-fec")
            commands.append(cmd)
            if lang == "Rust" and role == "client":
                cmd.extend(flags)
            sock.close()
            proc = subprocess.Popen(cmd, env=env)
            stack.callback(stop, proc)
            time.sleep(0.6)
            if proc.poll() is not None:
                raise RuntimeError(f"{role} exited with {proc.returncode}")
        app.connect(dest)
        traffic(app, echo, 0, 16, 128, 1)
        samples = []
        for i in range(args.repeats):
            ping = traffic(app, echo, 10000*i+1000, 128, 128, 1)
            bulk = traffic(app, echo, 10000*i+2000, 1024, 1200, 16)
            samples.append(dict(ping=ping, bulk=bulk))
            print(client, server, i+1, ping['echoed'], bulk['received'], bulk['echoed'],
                  ping['median_ms'], ping['p95_ms'], bulk['mbps'], flush=True)
        return dict(client=client, server=server, commands=commands, samples=samples)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--cc', action='store_true')
    parser.add_argument('--fec', action='store_true')
    parser.add_argument('--handshake', choices=['pq', 'hybrid'])
    parser.add_argument('--paths', type=int, default=1)
    parser.add_argument('--repeats', type=int, default=3)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    results = dict(upstream=REF, system=platform.system(), arch=platform.machine(),
                   clock="monotonic_ns", runs=[])
    for client, server in PAIRS:
        results['runs'].append(run(client, server, args))
        args.output.write_text(json.dumps(results, indent=2)+'\n')
