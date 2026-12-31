"""Check a configured size profile, packet lengths and payloads in both directions."""
import csv
import errno
import os
import secrets
import select
import socket
import subprocess
import sys
import time
from collections import Counter
from contextlib import ExitStack, contextmanager

from matrix import address, stop, udp, HOST
from measure import PAIRS

# IP totals 421..564, UDP payloads 393..536.
LO, HI, MAX = 393, 536, 1273
LENGTHS = [*range(330, 560), *range(1190, 1290), 2828, 3000, 4096, 8192, 65507]


def listener():
    # Each CLI rebinds the address after the reservation closes. Stay
    # below the ephemeral range used by the simultaneous UDP dials.
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        for _ in range(64):
            try:
                sock.bind((HOST, 10_000 + secrets.randbelow(20_000)))
                return sock
            except OSError as error:
                if error.errno != errno.EADDRINUSE:
                    raise
        raise RuntimeError("no local fixture port")
    except BaseException:
        sock.close()
        raise


@contextmanager
def endpoints(client, server, flags, fec, server_flags=()):
    if HOST != "127.0.0.1":
        raise ValueError("local fixture")
    with ExitStack() as stack:
        app, echo, relay = [stack.enter_context(udp()) for _ in range(3)]
        front, back = [stack.enter_context(listener()) for _ in range(2)]
        processes = []
        dest, remote = front.getsockname(), back.getsockname()
        env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
        for lang, role, sock, args in [
            (server, "server", back, ["-upstream", address(echo), *server_flags]),
            (client, "client", front, ["-server", address(relay), "-keepalive", "250ms", *flags]),
        ]:
            root = "target/" if lang == "Go" else "target/release/"
            cmd = [root + "tsubasa-" + role, "-listen", address(sock), *args]
            if lang == "Rust":
                cmd.append("-hybrid")
            if lang == "Go" and role == "server":
                cmd.append("-firewall=false")
            if fec:
                cmd.append("-fec")
            sock.close()
            proc = subprocess.Popen(cmd, env=env)
            stack.callback(stop, proc)
            processes.append(proc)
            if role == "server":
                time.sleep(.5)
        app.connect(dest)
        yield app, echo, relay, remote
        for child in processes:
            if child.poll() is not None:
                raise RuntimeError((child.args[0], child.returncode))


def run(client, server, fec):
    flags = ["-window", "421-564", "-mtu", str(MAX), "-calibrate=false"]
    with endpoints(client, server, flags, fec, flags[:-1]) as (app, echo, relay, remote):
        start = time.monotonic()
        peer = None
        counts = [Counter(), Counter()]
        dropped = [0, 0]
        for i, n in enumerate([32, *LENGTHS]):
            packet = i.to_bytes(4, "big") + bytes([i % 251]) * (n-4)
            until = time.monotonic() + 3
            sent = False
            while True:
                now = time.monotonic()
                if now > until:
                    raise TimeoutError((client, server, fec, i, n, dropped, [c.most_common(4) for c in counts]))
                if not sent and now >= start + .75:
                    app.send(packet)
                    sent = True
                for s in select.select([app, echo, relay], [], [], .01)[0]:
                    data, addr = s.recvfrom(65536)
                    if s is app:
                        if data != packet[::-1]:
                            raise ValueError((client, server, i, "wrong response"))
                        break
                    if s is echo:
                        if data != packet:
                            raise ValueError((client, server, i, "wrong request"))
                        echo.sendto(data[::-1], addr)
                        continue
                    down = addr == remote
                    if not down:
                        peer = addr
                    size = len(data)
                    if i and data[:4] != bytes(4):
                        if LO <= size <= HI or size > MAX:
                            dropped[down] += 1
                            continue
                        counts[down][size] += 1
                    relay.sendto(data, peer if down else remote)
                else:
                    continue
                break
        if any(dropped):
            raise ValueError((client, server, fec, "out of profile", dropped))
        for c in counts:
            if c[HI+1] < 100 or max(c) < MAX-16:
                raise ValueError((client, server, fec, "missing padding or large packets", c[HI+1], max(c), c.most_common(9), dropped))
        row = [client, server, int(fec), len(LENGTHS), sum(LENGTHS), *dropped,
               *(c[HI+1] for c in counts), *(max(c) for c in counts),
               *(sum(c.values()) for c in counts)]
        print(*row, flush=True)
        return row


if __name__ == "__main__":
    with open(sys.argv[1], "w") as output:
        w = csv.writer(output, lineterminator="\n")
        w.writerow(("client server fec echoes bytes dropped_up dropped_down "
                    "wire537_up wire537_down max_up max_down packets_up packets_down").split())
        for fec in [False, True]:
            for pair in PAIRS:
                w.writerow(run(*pair, fec))
                output.flush()
