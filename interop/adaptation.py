"""Count large UDP datagrams before, during and after a clean FEC interval."""
import argparse
import json
import os
import secrets
import select
import subprocess
import time
from contextlib import ExitStack

from matrix import address, stop, udp


def run(client, server):
    env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
    with ExitStack() as stack:
        app, echo, front, back, relay = [stack.enter_context(udp()) for _ in range(5)]
        dest, remote = front.getsockname(), back.getsockname()
        for lang, role, sock, args, flags in [
            (server, "server", back, ["-upstream", address(echo)], ["-firewall=false"]),
            (client, "client", front, ["-server", address(relay)], ["-calibrate=false"]),
        ]:
            root = "target/" if lang == "Go" else "target/release/"
            cmd = [root + "tsubasa-" + role, "-listen", address(sock), *args, "-fec"]
            cmd.extend(flags if lang == "Go" else ["-hybrid"])
            if lang == "Rust" and role == "client":
                cmd.extend(flags)
            sock.close()
            proc = subprocess.Popen(cmd, env=env)
            stack.callback(stop, proc)
            if role == "server":
                time.sleep(0.5)
        app.connect(dest)
        peer = None
        sent, received, replies = {}, set(), set()
        records = {}
        for stage, total, interval, wait in [
            ('warmup', 0, 0, 0.9),
            ('initial', 8, 0.05, 0.1),
            ('busy', 4096, 0.0005, 3.0),
            ('clean', 8, 0.05, 0.1),
            ('gap', 2, 0.05, 0.15),
            ('resumed', 8, 0.05, 0.1),
        ]:
            large = [0, 0]
            removed = 0
            base = len(sent)
            first = time.monotonic()
            end = first + total*interval + wait
            while time.monotonic() < end:
                now = time.monotonic()
                if len(sent) < base+total and now >= first + (len(sent)-base)*interval:
                    i = len(sent)
                    sent[i] = i.to_bytes(4, 'big') + bytes([i % 251])*796
                    app.send(sent[i])
                for sock in select.select([relay, app, echo], [], [], 0.001)[0]:
                    data, addr = sock.recvfrom(65536)
                    if sock is relay:
                        reverse = addr == remote
                        if not reverse:
                            peer = addr
                        if len(data) >= 800:
                            large[reverse] += 1
                            if stage == 'gap' and not reverse and removed == 0:
                                removed += 1
                                continue
                        relay.sendto(data, peer if reverse else remote)
                        continue
                    payload = data if sock is echo else data[::-1]
                    i = int.from_bytes(payload[:4], 'big')
                    seen = received if sock is echo else replies
                    if sent.get(i) != payload or i in seen:
                        raise ValueError("duplicate or corrupted datagram")
                    seen.add(i)
                    if sock is echo:
                        echo.sendto(data[::-1], addr)
            if total:
                ids = set(range(base, base+total))
                result = dict(sent=len(sent)-base, received=len(ids & received), echoed=len(ids & replies),
                              large_requests=large[0], large_replies=large[1], dropped=removed)
                records[stage] = result
                print(client, server, stage, result, flush=True)
                if len(sent)-base != total or len(ids & replies) != total:
                    raise ValueError(f"unexpected delivery during {stage}")
        for direction in ['large_requests', 'large_replies']:
            if records['initial'][direction] <= 8 or records['clean'][direction] != 8:
                raise ValueError(f"expected sparse rest on {direction}")
        if records['gap']['dropped'] != 1 or records['resumed']['large_requests'] <= 8:
            raise ValueError("expected repairs after the gap")
        return dict(client=client, server=server, stages=records)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--output')
    args = parser.parse_args()
    results = []
    for pair in [('Go', 'Go'), ('Rust', 'Go'), ('Go', 'Rust'), ('Rust', 'Rust')]:
        results.append(run(*pair))
        if args.output:
            with open(args.output, 'w') as f:
                json.dump(results, f, indent=2)
