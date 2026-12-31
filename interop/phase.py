"""Verify phase-one delivery after erasing ciphertext symbols on loopback."""
import os
import secrets
import select
import subprocess
import time
from contextlib import ExitStack

from matrix import address, stop, udp


def run(client, server, hybrid=False):
    print(f"phase {client} -> {server} hybrid={hybrid}", flush=True)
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
            cmd.extend(flags if lang == "Go" else ["-hybrid" if hybrid else "-pq"])
            if lang == "Rust" and role == "client":
                cmd.extend(flags)
            sock.close()
            proc = subprocess.Popen(cmd, env=env)
            stack.callback(stop, proc)
            if role == "server":
                time.sleep(0.5)
        app.connect(dest)
        peer = sid = None
        dropped = [0, 0]
        pieces = [0, 0]
        ephemerals = [None, None]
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
                    if hybrid:
                        if not reverse and data[:4] == bytes(4):
                            key = data[4:36]
                        elif reverse and (ephemerals[1] is None or data[:32] == ephemerals[1]):
                            key = data[:32]
                        else:
                            key = None
                        if key is not None:
                            if ephemerals[reverse] not in (None, key):
                                raise ValueError("restarted handshake")
                            ephemerals[reverse] = key
                            pieces[reverse] += 1
                            if dropped[reverse] < 2:
                                dropped[reverse] += 1
                                continue
                        else:
                            if not data[4] & 128 or sid not in (None, data[:4]):
                                raise ValueError("unexpected phase or session")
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
                elif data == b"phase reply" and len(phases) == 2 and hybrid:
                    if dropped != [2, 2] or min(pieces) < 10:
                        raise ValueError((dropped, pieces))
                    print(f"hybrid recovery OK pieces={pieces} dropped={dropped} phase=1", flush=True)
                    return
                elif data == b"phase reply" and len(phases) == 2 and removed == 20:
                    print("phase change and ciphertext recovery OK", flush=True)
                    return
        raise TimeoutError((client, server, removed, phases))


if __name__ == "__main__":
    for pair in [("Rust", "Rust"), ("Rust", "Go"), ("Go", "Rust")]:
        run(*pair)
    for pair in [("Go", "Go"), ("Rust", "Go"), ("Go", "Rust"), ("Rust", "Rust")]:
        run(*pair, hybrid=True)
