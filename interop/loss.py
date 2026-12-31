"""Drop large encrypted packets in each direction without reading its contents."""
import os
import secrets
import select
import subprocess
import time
from contextlib import ExitStack

from matrix import address, stop, udp


def run(client, server, fec=True, losses=1, delayed=False, hybrid=False):
    print(f"loss {client} -> {server} fec={fec} losses={losses} delayed={delayed} hybrid={hybrid}", flush=True)
    env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
    with ExitStack() as stack:
        app, echo, front, back, relay = [stack.enter_context(udp()) for _ in range(5)]
        dest, remote = front.getsockname(), back.getsockname()
        for lang, role, sock, args, flags in [
            (server, "server", back, ["-upstream", address(echo)], ["-firewall=false"]),
            (client, "client", front, ["-server", address(relay)], ["-calibrate=false"]),
        ]:
            root = "target/" if lang == "Go" else "target/release/"
            cmd = [root + "tsubasa-" + role, "-listen", address(sock), *args]
            if lang == "Go":
                cmd.extend(flags)
            elif hybrid:
                cmd.append("-hybrid")
            if fec:
                cmd.append("-fec")
            if lang == "Rust" and role == "client":
                cmd.extend(flags)
            sock.close()
            proc = subprocess.Popen(cmd, env=env)
            stack.callback(stop, proc)
            if role == "server":
                time.sleep(0.45)
        app.connect(dest)
        peer = None
        # Pump handshakes while the binaries initialize their application sockets.
        held = []
        established = False
        released = False
        greetings = set()
        start = time.monotonic()
        while time.monotonic() - start < (1.2 if delayed else 0.65):
            if select.select([relay], [], [], 0.01)[0]:
                data, addr = relay.recvfrom(65536)
                if addr != remote:
                    peer = addr
                    if delayed and data.startswith(bytes(4)):
                        greetings.add(data[4:36])
                        if len(greetings) > 2:
                            raise RuntimeError("unexpected third greeting")
                    elif delayed and released:
                        established = True
                elif delayed and not established:
                    if len(greetings) < 2:
                        # Go peers can split one handshake reply across datagrams.
                        held.append(data)
                    elif not released and held:
                        for part in held:
                            relay.sendto(part, peer)
                        released = True
                    continue
                relay.sendto(data, peer if addr == remote else remote)
        if delayed and not released:
            raise RuntimeError("expected a second handshake before releasing the first reply")
        dropped = [0, 0]
        for request in ([b"warmup"] if delayed else [b"warmup", bytes(range(256)) * 32]):
            large = len(request) > 900
            count = replies = 0
            app.send(request)
            deadline = time.monotonic() + (2 if fec or not large else 0.6)
            while time.monotonic() < deadline:
                ready, _, _ = select.select([relay, echo, app], [], [], 0.01)
                for sock in ready:
                    data, addr = sock.recvfrom(65536)
                    if sock is relay:
                        reverse = addr == remote
                        if not reverse:
                            if delayed and data.startswith(bytes(4)):
                                raise RuntimeError("client retried instead of using delayed reply")
                            peer = addr
                        if large and len(data) > 900 and dropped[reverse] < losses:
                            dropped[reverse] += 1
                            continue
                        relay.sendto(data, peer if reverse else remote)
                    elif sock is echo:
                        count += 1
                        if data != request or count > 1:
                            raise ValueError("duplicate or corrupted request")
                        echo.sendto(request[::-1], addr)
                    else:
                        replies += 1
                        if data != request[::-1] or replies > 1:
                            raise ValueError("duplicate or corrupted reply")
                        deadline = time.monotonic() + 0.12
            if large and not fec:
                if count or replies or dropped != [1, 0]:
                    raise ValueError("loss control did not lose request")
            elif (count, replies) != (1, 1) or (large and dropped != [losses, losses]):
                raise ValueError((len(request), count, replies, dropped))
        print("loss check OK", flush=True)


if __name__ == "__main__":
    run("Rust", "Rust", False)
    for c, s in [("Go", "Go"), ("Rust", "Go"), ("Go", "Rust"), ("Rust", "Rust")]:
        run(c, s)
        run(c, s, losses=2)
        run(c, s, losses=2, hybrid=True)
    for c, s in [("Rust", "Rust"), ("Rust", "Go"), ("Go", "Rust"), ("Go", "Go")]:
        run(c, s, fec=False, delayed=True)
