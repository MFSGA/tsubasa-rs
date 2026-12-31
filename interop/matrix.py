"""Compare four real UDP binary pairings on a local IPv4 address."""
import os
import secrets
import socket
import subprocess
import time
from contextlib import ExitStack

HOST = os.environ.get("TSUBASA_TEST_HOST", "127.0.0.1")
SIZES = [1, 20, 512, 1199, 1200, 1201, 1452, 4096, 8192, 16384, 32768, 65507]


def udp():
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind((HOST, 0))
    sock.settimeout(4)
    return sock


def address(sock):
    return f"{HOST}:{sock.getsockname()[1]}"


def stop(proc):
    proc.terminate()
    try:
        proc.wait(timeout=2)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()


def run(client, server, defaults=False, cc=False, pq=False, fec=False, hybrid=False, paths=1):
    print(f"{client} -> {server} defaults={defaults} cc={cc} pq={pq} fec={fec} hybrid={hybrid} paths={paths}", flush=True)
    env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
    with ExitStack() as stack:
        app, echo, front, back = [stack.enter_context(udp()) for _ in range(4)]
        dest = front.getsockname()
        wire = address(back)
        for lang, role, sock, args, flags in [
            (server, "server", back, ["-upstream", address(echo)], ["-firewall=false"]),
            (client, "client", front, ["-server", wire], [] if defaults else ["-calibrate=false"]),
        ]:
            root = "target/" if lang == "Go" else "target/release/"
            cmd = [root + "tsubasa-" + role, "-listen", address(sock), *args]
            if lang == "Go":
                cmd.extend(flags)
            if pq and lang == "Rust":
                cmd.append("-pq")
            if hybrid and lang=="Rust":
                cmd.append("-hybrid")
            if paths > 1 and role=="client":
                cmd.extend(["-paths",str(paths)])
            if cc:
                cmd.append("-cc")
            if fec:
                cmd.append("-fec")
            if lang == "Rust" and role == "client":
                cmd.extend(flags)
            sock.close()
            proc = subprocess.Popen(cmd, env=env)
            stack.callback(stop, proc)
            time.sleep(2 if defaults and role == "client" else 0.7)
            if proc.poll() is not None:
                raise RuntimeError(f"{role} exited: {proc.returncode}")
        app.connect(dest)
        for size in SIZES:
            request = bytes(i % 251 for i in range(size))
            response = bytes(x ^ 255 for x in request)
            app.send(request)
            data, peer = echo.recvfrom(65536)
            if data != request:
                raise ValueError(f"request mismatch at {size}")
            echo.sendto(response, peer)
            if app.recv(65536) != response:
                raise ValueError(f"response mismatch at {size}")
            print(size, end=" ", flush=True)
        print("OK", flush=True)


        # Keep the first client alive while a second client joins and restarts.
        with udp() as second:
            for generation in range(2):
                with udp() as listener:
                    endpoint = listener.getsockname()
                    other = cmd.copy()
                    other[2] = address(listener)
                child = subprocess.Popen(other, env=env)
                try:
                    time.sleep(0.9)
                    second.connect(endpoint)
                    messages = [b"first", b"second" + bytes([generation])]
                    for sock, message in zip((app, second), messages):
                        sock.send(message)
                    received = [echo.recvfrom(65536) for _ in messages]
                    if sorted(data for data, _ in received) != messages:
                        raise ValueError("concurrent requests differ")
                    for data, peer in reversed(received):
                        echo.sendto(data[::-1], peer)
                    for sock, message in zip((app, second), messages):
                        if sock.recv(65536) != message[::-1]:
                            raise ValueError("response delivered to wrong client")
                finally:
                    stop(child)
        print("concurrent clients and restart OK", flush=True)


if __name__ == "__main__":
    failures = []
    cases = [
        ("Go", "Go"), ("Rust", "Go"), ("Go", "Rust"), ("Rust", "Rust"),
        ("Go", "Go", True), ("Go", "Rust", True),
        ("Go", "Go", False, True), ("Rust", "Go", False, True), ("Go", "Rust", False, True),
    ]
    for client, server in [("Rust", "Go"), ("Go", "Rust"), ("Rust", "Rust")]:
        cases.append((client, server, False, False, True))
        cases.append((client, server, False, True, True, True))
    for client, server in [("Go", "Go"), ("Rust", "Go"), ("Go", "Rust"), ("Rust", "Rust")]:
        cases.append((client, server, False, False, False, True))
        cases.append((client, server, False, False, False, False, True))
        cases.append((client, server, False, True, False, True, True, 2))
    for pair in cases:
        try:
            run(*pair)
        except (OSError, RuntimeError, ValueError) as exc:
            failures.append((pair, str(exc)))
            print(exc)
    if failures:
        raise SystemExit(str(failures))
