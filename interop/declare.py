"""Drop the first client declarations, then check the server's wire ceiling."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import csv
import os
import secrets
import select
import subprocess
import sys
import time

from matrix import HOST, address, stop, udp
from measure import PAIRS

FIELDS = ("client server run case discarded first_bytes first_passed_bytes retry_ms "
          "maximum_down at_ceiling requests verified reply_bytes").split()


def trial(client, server, run, case):
    if HOST != "127.0.0.1":
        raise ValueError(HOST)
    env = dict(os.environ, TSUBASA_PASSWORD=secrets.token_hex(24))
    with ExitStack() as stack:
        echo, relay, back = [stack.enter_context(udp()) for _ in range(3)]
        remote = back.getsockname()
        cmd = ["target/" + ("" if server == "Go" else "release/") + "tsubasa-server",
               "-listen", address(back), "-upstream", address(echo)]
        if server == "Go":
            cmd.append("-firewall=false")
        back.close()
        service = subprocess.Popen(cmd, env=env)
        stack.callback(stop, service)
        time.sleep(.5)
        launch = "target/go-shape" if client == "Go" else "target/release/examples/declare"
        delay = 12 if case == "ride" else 350
        proc = subprocess.Popen([launch, str(relay.getsockname()[1]), str(delay)], env=env)
        stack.callback(stop, proc)
        drop = 3 if case == "third" else 1
        lost = first = passed = requests = maximum = matched = 0
        begin = retry = peer = session = source = None
        until = time.monotonic() + 7
        while proc.poll() is None and service.poll() is None and time.monotonic() < until:
            for sock in select.select([relay, echo], [], [], .003)[0]:
                data, addr = sock.recvfrom(65536)
                if sock is echo:
                    source = source or addr
                    if source != addr or data != bytes([requests])*128 or requests >= 12:
                        raise ValueError(("unexpected upstream payload", addr, requests, len(data)))
                    echo.sendto(bytes([255-requests])*4132, addr)
                    requests += 1
                    continue
                down = addr == remote
                if not down:
                    peer = peer or addr
                    if addr != peer:
                        raise ValueError("new port")
                    if data[:4] != bytes(4):
                        session = session or data[:4]
                        if data[:4] != session:
                            raise ValueError("new session")
                        if lost < drop:
                            first = first or len(data)
                            begin = begin or time.monotonic()
                            lost += 1
                            continue
                        if retry is None:
                            retry = round(1000*(time.monotonic()-begin), 3)
                            passed = len(data)
                elif requests and data[:4] == session:
                    maximum = max(maximum, len(data))
                    matched += len(data) == 948
                relay.sendto(data, peer if down else remote)
        row = [client, server, run, case, lost, first, passed, retry, maximum, matched,
               requests, 12 if proc.returncode == 0 else 0, requests*4132]
        print("shape", *row, flush=True)
        if (proc.returncode != 0 or service.poll() is not None or lost != drop or first >= 128
                or retry is None or maximum != 948 or matched < 12 or requests != 12):
            raise RuntimeError((row, proc.returncode, service.returncode))
        return row


if __name__ == "__main__":
    with ThreadPoolExecutor(4) as pool, open(sys.argv[1], "w") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(FIELDS)
        for i in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3):
            for case in ["once", "third", "ride"]:
                jobs = [pool.submit(trial, c, s, i+1, case) for c, s in PAIRS]
                for job in jobs:
                    w.writerow(job.result())
                f.flush()
