"""Verify phase-one delivery after erasing ciphertext symbols on loopback."""
import os
import secrets
import select
import subprocess
import time
from contextlib import ExitStack

from matrix import address, stop, udp


def run(client, server):
    print(f"phase {client} -> {server}", flush=True)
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
            cmd.extend(flags if lang == "Go" else ["-pq"])
            sock.close()
            proc = subprocess.Popen(cmd, env=env)
            stack.callback(stop, proc)
            if role == "server":
                time.sleep(0.5)
        app.connect(dest)
        peer = sid = None
        removed = 0
        phases = set()
        end = time.monotonic() + 5
        next_send = time.monotonic() + 0.8
        while time.monotonic() < end:
            if time.monotonic() >= next_send:
                app.send(b"phase request")
                next_send += 0.3
            for sock in select.select([relay, echo, app], [], [], 0.01)[0]:
                data, addr = sock.recvfrom(65536)
                if sock is relay:
                    reverse = addr == remote
                    if not reverse:
                        peer = addr
                        if data[:4] != bytes(4) and sid is None:
                            sid = data[:4]
                    if data[:4] == sid:
                        if data[4] & 128:
                            phases.add(reverse)
                        elif reverse and removed < 20:
                            removed += 1
                            continue
                    relay.sendto(data, peer if reverse else remote)
                elif sock is echo:
                    if data != b"phase request" or False not in phases:
                        raise ValueError("request before phase change")
                    echo.sendto(b"phase reply", addr)
                elif data == b"phase reply" and len(phases) == 2 and removed == 20:
                    print("phase change and ciphertext recovery OK", flush=True)
                    return
        raise TimeoutError((client, server, removed, phases))


if __name__ == "__main__":
    for pair in [("Rust", "Rust"), ("Rust", "Go"), ("Go", "Rust")]:
        run(*pair)
