"""Start the server late, keep a session idle, then replace the server."""
import os
import secrets
import socket
import subprocess
import time
from contextlib import ExitStack

from matrix import address, stop, udp


def run(client, server):
    print(f"lifecycle {client} -> {server}", flush=True)
    env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
    with ExitStack() as stack:
        app, echo, front, back = [stack.enter_context(udp()) for _ in range(4)]
        dest = front.getsockname()
        wire = address(back)
        echo.settimeout(0.2)
        app.settimeout(0.4)

        def launch(lang, role, args):
            root = "target/" if lang == "Go" else "target/release/"
            proc = subprocess.Popen([root + "tsubasa-" + role, *args], env=env)
            stack.callback(stop, proc)
            return proc

        def start_server():
            flags = ["-firewall=false"] if server == "Go" else ["-idle", "1s"]
            return launch(server, "server", ["-listen", wire, "-upstream", address(echo), *flags])

        def exchange(label):
            until = time.monotonic() + 20
            while time.monotonic() < until:
                if proc.poll() is not None:
                    raise RuntimeError("client exited")
                app.sendto(label, dest)
                try:
                    data, peer = echo.recvfrom(65536)
                    if data != label:
                        continue
                    echo.sendto(data[::-1], peer)
                    if app.recv(65536) == label[::-1]:
                        return peer
                except socket.timeout:
                    pass
            raise TimeoutError(label)

        listen = address(front)
        front.close()
        back.close()
        flags = ["-calibrate=false"] if client == "Go" else []
        proc = launch(client, "client", ["-listen", listen, "-server", wire,
                                          "-keepalive", "250ms", *flags])
        time.sleep(1)
        first = start_server()
        peer = exchange(b"initial")
        time.sleep(2)
        if exchange(b"idle") != peer:
            raise RuntimeError("idle session was replaced")
        stop(first)
        time.sleep(0.4)
        start_server()
        exchange(b"after restart")
        print("late start, idle continuity and restart OK", flush=True)


if __name__ == "__main__":
    run("Go", "Go")
    run("Rust", "Go")
    run("Go", "Rust")
    run("Rust", "Rust")
