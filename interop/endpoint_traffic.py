"""Checked TCP and UDP workloads for loopback relay and SOCKS5 endpoints."""
import math
import multiprocessing
import random
import socket
import statistics
import struct
import threading
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from time import perf_counter

HOST = "127.0.0.1"
FLIP = bytes(reversed(range(256)))
TIMEOUT = 15
SAMPLES = 128
COUNT = 1024
FLOWS = 4
DEPTH = 16


def bind_pair():
    """Reserve the same loopback port for both local transports."""
    for _ in range(32):
        tcp = socket.socket()
        udp = socket.socket(type=socket.SOCK_DGRAM)
        try:
            tcp.bind((HOST, 0))
            udp.bind(tcp.getsockname())
            return tcp, udp
        except OSError:
            tcp.close()
            udp.close()
    raise OSError("no free port pair")


def exact(conn, size):
    data = bytearray(size)
    buf = memoryview(data)
    while buf:
        n = conn.recv_into(buf)
        if not n:
            raise EOFError(f"missing {len(buf)} of {size} bytes")
        buf = buf[n:]
    return data


def echo(conn):
    with conn:
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        conn.settimeout(TIMEOUT)
        while block := conn.recv(65536):
            conn.sendall(block.translate(FLIP))


def serve_target(pipe):
    with pipe, destination() as port:
        pipe.send(port)
        try:
            pipe.recv()
        except EOFError:
            pass


@contextmanager
def destination(separate=False):
    if separate:
        # Keep the echo threads off the load generator's interpreter lock.
        ctx = multiprocessing.get_context("spawn")
        parent, child = ctx.Pipe()
        process = ctx.Process(target=serve_target, args=(child,))
        process.start()
        child.close()
        try:
            if not parent.poll(10):
                raise TimeoutError("local echo process failed to start")
            yield parent.recv()
        finally:
            parent.close()
            process.join(3)
            if process.is_alive():
                process.terminate()
                process.join()
        if process.exitcode:
            raise RuntimeError(f"local echo process exited with {process.exitcode}")
        return
    tcp, udp = bind_pair()
    tcp.listen(32)
    stop = threading.Event()
    tcp.settimeout(0.1)
    udp.settimeout(0.1)

    def serve(sock):
        while not stop.is_set():
            try:
                if sock is tcp:
                    client, _ = tcp.accept()
                    threading.Thread(target=echo, args=(client,), daemon=True).start()
                else:
                    data, sender = udp.recvfrom(65536)
                    udp.sendto(data.translate(FLIP), sender)
            except TimeoutError:
                continue

    with tcp, udp, ThreadPoolExecutor(2) as pool:
        workers = [pool.submit(serve, s) for s in (tcp, udp)]
        try:
            yield tcp.getsockname()[1]
        finally:
            stop.set()
            for job in workers:
                job.result()


def socks_address(port, ip=HOST):
    kind, family = (4, socket.AF_INET6) if ":" in ip else (1, socket.AF_INET)
    return bytes([kind]) + socket.inet_pton(family, ip) + struct.pack("!H", port)


def socks(conn, command, port, ip=HOST):
    conn.sendall(b"\x05\x01\x00")
    if exact(conn, 2) != b"\x05\x00":
        raise ValueError("SOCKS5 method")
    conn.sendall(bytes([5, command, 0]) + socks_address(port, ip))
    version, status, reserved, kind = exact(conn, 4)
    if (version, reserved) != (5, 0):
        raise ValueError("SOCKS5 response")
    if status:
        raise ConnectionRefusedError(f"SOCKS5 command {command} returned {status}")
    if kind == 1:
        host = socket.inet_ntop(socket.AF_INET, exact(conn, 4))
    elif kind == 4:
        host = socket.inet_ntop(socket.AF_INET6, exact(conn, 16))
    elif kind == 3:
        host = exact(conn, exact(conn, 1)[0]).decode()
    else:
        raise ValueError("SOCKS5 address")
    return host, int.from_bytes(exact(conn, 2), "big")


def percentiles(prefix, samples):
    ordered = sorted(samples)
    return {f"{prefix}_p{p}_ms": round(ordered[math.ceil(len(samples) * p / 100) - 1] * 1000, 4)
            for p in (50, 95, 99)}


def mbps(size, elapsed):
    return round(8e-6 * size / elapsed, 3)


def serial_payloads(count):
    # Preserve the original 128 samples. Longer runs need two bytes so
    # a delayed reply cannot pass validation after a sequence wrap.
    width = 1 if count <= 256 else 2
    for index in range(count):
        yield index.to_bytes(width, "big") * (128 // width)


class Traffic:
    def __init__(self, port, target, via_socks, latency_samples=SAMPLES):
        self.port, self.target, self.via_socks = port, target, via_socks
        self.latency_samples = latency_samples

    def connection(self):
        sock = socket.create_connection((HOST, self.port), timeout=TIMEOUT)
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        return sock

    def connect(self, stack):
        sock = stack.enter_context(self.connection())
        if self.via_socks:
            socks(sock, 1, self.target)
        return sock

    def prime(self):
        with ExitStack() as stack:
            start = perf_counter()
            sock = self.connect(stack)
            sock.sendall(b"first")
            if exact(sock, 5) != b"first".translate(FLIP):
                raise ValueError("first response")
            return round((perf_counter() - start) * 1000, 3)

    def tcp(self, size):
        with ExitStack() as stack:
            sock = self.connect(stack)
            samples = []
            for payload in serial_payloads(self.latency_samples):
                t = perf_counter()
                sock.sendall(payload)
                reply = exact(sock, 128)
                samples.append(perf_counter() - t)
                if reply != payload.translate(FLIP):
                    raise ValueError("serial TCP response")
        data = [random.Random(i).randbytes(size) for i in range(FLOWS)]
        expected = [buf.translate(FLIP) for buf in data]
        with ExitStack() as stack, ThreadPoolExecutor(FLOWS * 2) as pool:
            peers = [self.connect(stack) for _ in data]
            reads = [pool.submit(exact, s, size) for s in peers]
            start = perf_counter()
            writes = [pool.submit(s.sendall, b) for s, b in zip(peers, data)]
            for write in writes:
                write.result()
            responses = [r.result() for r in reads]
            elapsed = perf_counter() - start
            if responses != expected:
                raise ValueError("bulk TCP response")
        return {**percentiles("tcp", samples),
                "tcp_bytes": size * FLOWS, "tcp_mbps": mbps(size * FLOWS, elapsed)}

    def udp(self, count=COUNT, warmup=0):
        with ExitStack() as stack:
            sock = stack.enter_context(socket.socket(type=socket.SOCK_DGRAM))
            sock.bind((HOST, 0))
            port, header = self.port, b""
            if self.via_socks:
                control = stack.enter_context(self.connection())
                host, port = socks(control, 3, sock.getsockname()[1])
                if host not in (HOST, "0.0.0.0", "::", "::1", "::ffff:127.0.0.1"):
                    raise ValueError("non-local SOCKS5 relay")
                header = b"\0\0\0" + socks_address(self.target)
            sock.connect((HOST, port))
            sock.settimeout(3)
            extra = {}
            for i in range(warmup):
                payload = struct.pack("!I", i) + b"w" * 124
                start = perf_counter()
                sock.send(header + payload)
                response = sock.recv(65536)
                if i == 0:
                    extra["first_ms"] = round((perf_counter() - start) * 1000, 4)
                if response != header + payload.translate(FLIP):
                    raise ValueError(f"warm-up UDP response {i}")
            samples = []
            for i, payload in enumerate(serial_payloads(self.latency_samples)):
                t = perf_counter()
                sock.send(header + payload)
                response = sock.recv(65536)
                samples.append(perf_counter() - t)
                if response != header + payload.translate(FLIP):
                    raise ValueError(f"serial UDP response {i}, length {len(response)}")
            payloads = [struct.pack("!I", i) + bytes([i % 251]) * 1196 for i in range(count)]
            sent = 0
            pending = set()
            start = perf_counter()
            for _ in range(count):
                while sent < count and len(pending) < DEPTH:
                    sock.send(header + payloads[sent])
                    pending.add(sent)
                    sent += 1
                reply = sock.recv(65536)
                idx = int.from_bytes(reply[len(header):len(header) + 4].translate(FLIP), "big")
                if idx not in pending or reply != header + payloads[idx].translate(FLIP):
                    raise ValueError(f"bulk UDP response {idx}")
                pending.remove(idx)
            elapsed = perf_counter() - start
        return {**percentiles("udp", samples), "udp_echoes": count + len(samples),
                "udp_mbps": mbps(count * 1200, elapsed), **extra}


def summary(rows):
    pairs = dict.fromkeys((row["client"], row["server"]) for row in rows)
    for client, server in pairs:
        sample = [r for r in rows if (r["client"], r["server"]) == (client, server)]
        yield {"client": client, "server": server, "rounds": len(sample),
               **{k: round(statistics.median(r[k] for r in sample), 4) for k in rows[0]
                  if k not in ("client", "server", "round")}}
