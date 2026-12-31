"""Exercise the pinned relay library and Rust Streams over real hybrid UDP sessions."""
import csv
import select
import subprocess
import sys
import time
from contextlib import ExitStack

from matrix import udp, stop, address
from measure import PAIRS


def run(client, server, loss, mode=None):
    args = [mode] if mode else []
    size = 32768 if mode else 262144
    exe = {"Go": "target/go-streams", "Rust": "target/release/examples/streams"}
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
        while c.poll() is None:
            if time.monotonic() - start > 15 or s.poll() is not None:
                raise TimeoutError((client, server, count, large, dropped, s.poll()))
            if not select.select([relay], [], [], .01)[0]:
                continue
            data, addr = relay.recvfrom(65536)
            rev = addr == wire
            if not rev:
                peer = addr
            count[rev] += 1
            if len(data) >= 800:
                large[rev] += 1
                if loss and large[rev] in (5, 71):
                    dropped[rev] += 1
                    continue
            relay.sendto(data, peer if rev else wire)
        if c.returncode or dropped != [2*loss, 2*loss]:
            raise RuntimeError((client, server, count, large, dropped, c.returncode))
        time.sleep(.02)
        if s.poll() is not None:
            raise RuntimeError((server, "server exited", s.returncode))
        line = c.stdout.read().split()
        assert line[:3] == ["verified", "4", str(size)], line
        us = int(line[3])
        record = [client, server, mode or loss, 4, size, size, *count, *dropped,
                  us, round(8*size/us, 3)]
        print(*record, flush=True)
        return record


if __name__ == "__main__":
    test_udp = sys.argv[2:] == ["udp"]
    with open(sys.argv[1], "w") as out:
        w = csv.writer(out, lineterminator="\n")
        axis = "mode" if test_udp else "loss"
        w.writerow(f"run client server {axis} streams sent_bytes echoed_bytes up_packets "
                   "down_packets up_drops down_drops elapsed_us echo_mbps".split())
        for iteration in range(1, 4):
            for case in (0, 1):
                for pair in PAIRS:
                    args = (0, ("inline", "packet")[case]) if test_udp else (case,)
                    w.writerow([iteration, *run(*pair, *args)])
                    out.flush()
