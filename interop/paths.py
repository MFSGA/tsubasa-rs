"""Observe actual source ports and path numbers with loopback path outages or opposite one-way delays."""
import argparse
import heapq
import json
import os
import secrets
import select
import socket
import subprocess
import time
from contextlib import ExitStack

from matrix import address, stop, udp

# 100 application requests/s. The relay drops the whole of path 0 (including
# reports and probes) during the middle stage. One NAT mapping per client port.
STAGES = [('before', 300), ('outage', 400), ('after', 600)]


def run(client, server, split_ip=False, asymmetric=False):
    env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
    with ExitStack() as stack:
        app, echo, front, back, relay = [stack.enter_context(udp()) for _ in range(5)]
        dest, remote = front.getsockname(), back.getsockname()
        for lang, role, sock, args, flags in [
            (server, "server", back, ["-upstream", address(echo)], ["-firewall=false"]),
            (client, "client", front, ["-server", address(relay), "-paths", "2"], ["-calibrate=false"]),
        ]:
            root = "target/" if lang == "Go" else "target/release/"
            cmd = [root + "tsubasa-" + role, "-listen", address(sock), *args]
            cmd.extend(flags if lang == "Go" else ["-hybrid"])
            if lang == "Rust" and role == "client":
                cmd.extend(flags)
            sock.close()
            proc = subprocess.Popen(cmd, env=env)
            stack.callback(stop, proc)
            if role == "server":
                time.sleep(0.5)
        app.connect(dest)
        to_server, to_client, ports = {}, {}, {}
        records = []
        sid = None
        sent, received, replies = {}, set(), set()
        pending = []
        serial = 0
        stages = [('opposite', 400), ('reversed', 400)] if asymmetric else STAGES
        for stage, (name, count) in enumerate([('warmup', 0), *stages]):
            begin = time.monotonic()
            end = begin + (count/100 if count else 1)
            if asymmetric and count:
                end += .15
            base = len(sent)
            late = [[0, 0], [0, 0]]
            paths = [[0, 0], [0, 0]]
            dropped = [0, 0]
            while time.monotonic() < end:
                now = time.monotonic()
                while pending and pending[0][0] <= now:
                    _, _, tx, packet, target = heapq.heappop(pending)
                    tx.sendto(packet, target)
                if len(sent) < base+count and now >= begin+(len(sent)-base)/100:
                    i = len(sent)
                    sent[i] = i.to_bytes(4, 'big') + bytes([i % 251])*796
                    app.send(sent[i])
                for sock in select.select([relay, echo, app, *to_client], [], [], 0.001)[0]:
                    data, addr = sock.recvfrom(65536)
                    if sock in (app, echo):
                        payload = data[::-1] if sock is app else data
                        i = int.from_bytes(payload[:4], 'big')
                        seen = replies if sock is app else received
                        if sent.get(i) != payload or i in seen:
                            raise ValueError("duplicate or invalid application data")
                        seen.add(i)
                        if sock is echo:
                            echo.sendto(data[::-1], addr)
                        continue
                    reverse = sock is not relay
                    if reverse:
                        port = to_client[sock]
                    else:
                        port = addr
                        if port not in to_server:
                            if split_ip and to_server:
                                upstream = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
                                upstream.bind(("127.0.0.2",0))
                            else:
                                upstream = stack.enter_context(udp())
                            to_server[port], to_client[upstream] = upstream, port
                        if sid is None and data[:4] != bytes(4):
                            sid = data[:4]
                    if data[:4] == sid:
                        path = data[4] & 127
                        if path > 1 or not data[4] & 128:
                            raise ValueError("invalid path or phase")
                        if path in ports and ports[path] != port:
                            raise ValueError("wrong source port for path")
                        ports[path] = port
                        if len(data) >= 800:
                            paths[reverse][path] += 1
                            if now - begin >= 3.0:
                                late[reverse][path] += 1
                        if name == 'outage' and path == 0:
                            dropped[reverse] += 1
                            continue
                    elif len(data) >= 800 or (name != 'warmup' and data[:4] == bytes(4)):
                        raise ValueError("session changed")
                    tx, target = (relay, port) if reverse else (to_server[port], remote)
                    slow = ((stage or 1) % 2) ^ int(reverse)
                    if asymmetric and data[:4] == sid and path == slow:
                        serial += 1
                        heapq.heappush(pending, (now+.036, serial, tx, data, target))
                    else:
                        tx.sendto(data, target)
            if not count:
                continue
            ids = set(range(base, base+count))
            last = set(range(base+count-100, base+count))
            result = dict(stage=name, sent=len(sent)-base, received=len(ids & received),
                          echoed=len(ids & replies), last_100=len(last & replies),
                          request_wires=paths[0], reply_wires=paths[1], dropped_wires=dropped)
            if asymmetric:
                result.update(slow_up=stage % 2, slow_down=1 - stage % 2,
                              last_second_up=late[0], last_second_down=late[1])
            records.append(result)
            print(client, server, result, flush=True)
            if len(set(ports.values())) != 2 or result['sent'] != count:
                raise ValueError("two distinct paths required")
            if asymmetric:
                if result["echoed"] != count:
                    raise ValueError("asymmetric path delivery failed")
                for direction, counts in enumerate(late):
                    slow = stage % 2 ^ direction
                    if sum(counts) < 90 or counts[slow] > sum(counts) // 10:
                        raise ValueError(("fast path did not carry traffic", name, direction, counts))
            elif name == 'outage':
                if not sum(dropped) or result['last_100'] < 95:
                    raise ValueError("path failover failed")
            elif result['last_100'] < 95 or any(min(side) == 0 for side in paths):
                raise ValueError("expected traffic on both paths")
        return dict(client=client, server=server, stages=records)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--output')
    parser.add_argument('--split-ip', action='store_true')
    parser.add_argument('--asymmetric', action='store_true')
    args = parser.parse_args()
    results = []
    for pair in [('Go', 'Go'), ('Rust', 'Go'), ('Go', 'Rust'), ('Rust', 'Rust')]:
        results.append(run(*pair, split_ip=args.split_ip, asymmetric=args.asymmetric))
        if args.output:
            with open(args.output, 'w') as f:
                json.dump(results, f, indent=2)
