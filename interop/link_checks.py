"""Measure handshake size selection and MTU behavior through a local UDP relay."""
import os
import secrets
import select
import subprocess
import time
from contextlib import ExitStack

from matrix import address, stop, udp
from measure import PAIRS


def run(client, server, test):
    with ExitStack() as stack:
        app, echo, front, back, relay = [stack.enter_context(udp()) for _ in range(5)]
        dest, remote = front.getsockname(), back.getsockname()
        env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
        for lang, role, sock, args in [
            (server, "server", back, ["-upstream", address(echo)]),
            (client, "client", front, ["-server", address(relay), "-keepalive", "250ms"]),
        ]:
            root = "target/" if lang == "Go" else "target/release/"
            cmd = [root + "tsubasa-" + role, "-listen", address(sock), *args]
            if lang == "Rust":
                cmd.append("-hybrid")
            if lang == "Go" and role == "server":
                cmd.append("-firewall=false")
            if role == "client" and test != "mtu" and lang == "Go":
                cmd.append("-calibrate=false")
            sock.close()
            proc = subprocess.Popen(cmd, env=env)
            stack.callback(stop, proc)
            if role == "server":
                time.sleep(0.5)
        app.connect(dest)
        peer = sid = None
        start = time.monotonic()
        send = start + 0.8
        first = None
        flights = {}
        blocked = set()
        received = 0
        while time.monotonic() < start + 24:
            now = time.monotonic()
            if now >= send:
                app.send(bytes([received % 251])*960)
                send = now + 0.08
            for sock in select.select([relay, echo, app], [], [], 0.01)[0]:
                data, addr = sock.recvfrom(65536)
                if sock is echo:
                    echo.sendto(data, addr)
                elif sock is app:
                    assert len(data) == 960 and len(set(data)) == 1
                    received += 1
                    if first is None:
                        first = now
                    if blocked:
                        sizes = list(flights.values())
                        print(test, client, server, sizes, received, flush=True)
                        assert sizes[0] <= 280 and 280 < sizes[1] <= 600
                        if test == "fallback":
                            assert sizes[-1] <= 280
                        return
                else:
                    reverse = addr == remote
                    if not reverse:
                        peer = addr
                        if data[:4] == bytes(4):
                            flights.setdefault(data[4:36], len(data))
                            if test == "fallback" and len(data) > 280:
                                continue
                        elif sid is None:
                            sid = data[:4]
                    if first and now-first > 1.5:
                        blocked.add(sid)
                    if data[:4] not in blocked:
                        relay.sendto(data, peer if reverse else remote)
        raise TimeoutError((test,client,server,list(flights.values()),received))


if __name__ == "__main__":
    for pair in PAIRS:
        run(*pair, "thirds")
        run(*pair, "fallback")
