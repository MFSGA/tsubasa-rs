"""Check that both UDP drivers send the same packets to a local echo service."""
import argparse
import socket
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from compare_relays import driver, native_trial
from endpoint_traffic import FLIP, HOST, Traffic


def record(sock, count):
    packets, sources = [], set()
    for _ in range(count):
        data, addr = sock.recvfrom(65536)
        sources.add(addr)
        packets.append(data)
        sock.sendto(data.translate(FLIP), addr)
    if len(sources) != 1:
        raise ValueError("expected one UDP source per trial")
    return packets


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    args = parser.parse_args()
    with (driver(args.executable) as (target, proc),
          ThreadPoolExecutor(1) as pool,
          socket.socket(type=socket.SOCK_DGRAM) as sock):
        sock.bind((HOST, 0))
        sock.settimeout(3)
        port = sock.getsockname()[1]
        # Exercise both serial number widths and the 16-packet window boundary.
        for probes, bulk in [(1, 1), (127, 15), (256, 16), (257, 17), (2048, 1024)]:
            count = 16 + probes + bulk
            capture = pool.submit(record, sock, count)
            python = Traffic(port, target, False, probes).udp(bulk, warmup=16)
            expected = capture.result()
            capture = pool.submit(record, sock, count)
            native = native_trial(proc, port, probes, bulk)
            if native.keys() != python.keys() or not all(row["first_ms"] >= 0 for row in (native, python)):
                raise ValueError("timing fields differ between UDP drivers")
            if capture.result() != expected:
                raise ValueError(f"UDP payloads differ for {probes} probes and {bulk} packets")
            # Also check the native echo thread with the Python load generator.
            Traffic(target, target, False, probes).udp(bulk, warmup=16)
            print(f"Matched {count} UDP requests with {probes} serial probes")


if __name__ == "__main__":
    main()
