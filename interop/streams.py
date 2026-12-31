"""Exercise the pinned relay library and Rust Streams over real hybrid UDP sessions."""
import csv
import heapq
import os
import select
import subprocess
import sys
import time
from contextlib import ExitStack

from matrix import udp, stop, address
from measure import PAIRS


def run(client, server, loss, mode=None):
    brief = mode == "brief"
    mixed = mode == "mixed"
    flows = 8 if mixed else 4
    args = ["inline" if mode == "serial" else mode] if mode else []
    inline_loss = mode in ("brief", "serial")
    drop_at = (5, 13) if inline_loss else (5, 71)
    size = 294912 if mixed else 32768 if mode else 262144
    fixture = "async_streams" if os.getenv("TSUBASA_TEST_TOKIO") else "streams"
    exe = {"Go": "target/go-streams", "Rust": "target/release/examples/" + fixture}
    with ExitStack() as stack:
        back, relay = [stack.enter_context(udp()) for _ in range(2)]
        target, wire = address(back), back.getsockname()
        back.close()
        s = subprocess.Popen([exe[server], "server", target, *args])
        stack.callback(stop, s)
        time.sleep(.15)
        c = subprocess.Popen([exe[client], "client", address(relay), *args],
                             stdout=subprocess.PIPE, text=True)
        stack.callback(stop, c)
        start = time.monotonic()
        peer = None
        large = [0, 0]
        dropped = [0, 0]
        count = [0, 0]
        due = []
        depart = [start, start]
        while c.poll() is None:
            if time.monotonic() - start > 15 or s.poll() is not None:
                raise TimeoutError((client, server, count, large, dropped, s.poll()))
            wait = .01
            if mixed:
                now = time.monotonic()
                while due and due[0][0] <= now:
                    _, buf, dest = heapq.heappop(due)
                    relay.sendto(buf, dest)
                if due:
                    wait = min(wait, max(0, due[0][0] - time.monotonic()))
            if not select.select([relay], [], [], wait)[0]:
                continue
            data, addr = relay.recvfrom(65536)
            rev = addr == wire
            if not rev:
                peer = addr
            count[rev] += 1
            eligible = len(data) >= 500 and data[:4] != bytes(4) if inline_loss else len(data) >= 800
            if mixed and data[:4] == bytes(4):
                eligible = False
            if eligible:
                large[rev] += 1
                if loss and large[rev] in drop_at:
                    dropped[rev] += 1
                    continue
            target = peer if rev else wire
            if mixed and data[:4] != bytes(4):
                depart[rev] = max(time.monotonic(), depart[rev]) + len(data)/2_500_000
                heapq.heappush(due, (depart[rev]+.004, data, target))
            else:
                relay.sendto(data, target)
        if c.returncode or dropped != [2*loss, 2*loss]:
            raise RuntimeError((client, server, count, large, dropped, c.returncode))
        time.sleep(.02)
        if s.poll() is not None:
            raise RuntimeError((server, "server exited", s.returncode))
        line = c.stdout.read().split()
        assert line[:2] == ["verified", str(flows)], line
        received = int(line[2])
        assert 0 < received <= size and (received % 512 == 0 if brief else received == size), line
        us = int(line[3])
        record = [client, server, loss if mixed else mode or loss, flows, size, received, *count, *dropped,
                  us, received//512 if brief else round(8*size/us, 3)]
        if brief:
            record.extend(line[4:] if client=="Rust" else [""]*6)
        if mixed:
            assert len(line) == 8, line
            record.extend(line[4:])
        print(*record, flush=True)
        return record


if __name__ == "__main__":
    mode = sys.argv[2] if len(sys.argv) > 2 else None
    repeats = int(sys.argv[3]) if len(sys.argv) > 3 else 3
    cases = {
        "udp": [(0, "inline"), (0, "packet")],
        "brief": [(1, "brief")],
        "mixed": [(0, "mixed"), (1, "mixed")],
        "serial": [(1, "serial")],
        None: [(0, None), (1, None)],
    }
    with open(sys.argv[1], "w") as out:
        w = csv.writer(out, lineterminator="\n")
        axis = "mode" if mode and mode != "mixed" else "loss"
        fields = (f"run client server {axis} streams sent_bytes echoed_bytes up_packets "
                  "down_packets up_drops down_drops elapsed_us echo_mbps").split()
        if mode == "brief":
            fields[-2:] = ["last_echo_us", "echoes"]
            fields.extend("rust_sources rust_groups rust_repairs rust_dropped rust_expired rust_rebuilt".split())
        if mode == "mixed":
            fields.extend("tcp_us first_udp_us udp_us max_udp_us".split())
        w.writerow(fields)
        for iteration in range(1, repeats+1):
            for args in cases[mode]:
                for pair in PAIRS:
                    w.writerow([iteration, *run(*pair, *args)])
                    out.flush()
