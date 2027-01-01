"""Compare two Chimera UDP servers and four Go/Rust controls on Linux loopback."""
import argparse
import csv
import ctypes
import os
import secrets
import select
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from endpoint_matrix import ROOT, endpoint, resources

BIN = ROOT / "target" / "udp-forward"
# Sessions, flows, repeating payload sizes and period per flow in microseconds.
CASES = {
    "large": (8, 64, (1200,), 0),
    "small": (8, 128, (128,), 0),
    "paced": (8, 128, (128,), 1300),
    "tiny": (8, 128, (64,), 0),
    "many": (32, 512, (128,), 0),
    "packed": (4, 512, (128,), 0),
    "peak": (64, 1024, (128,), 0),
    "paced-peak": (64, 1024, (128,), 20480),
    "varied": (8, 128, (64, 128, 512, 1200), 0),
    "equal-burst": (4, 8, (1200,), 0),
    "alternating": (4, 8, (1200, 128), 0),
    "short-tail": (4, 8, (1200, 1200, 1200, 128), 0),
}
BURSTS = {"equal-burst", "alternating", "short-tail"}
PAIRS = [
    ("Go", "Go"), ("Rust", "baseline"), ("Rust", "candidate"), ("Rust", "Go"),
    ("Go", "Rust"), ("Go", "candidate"), ("Go", "baseline"), ("Rust", "Rust"),
]
FIELDS = (
    "case", "round", "client", "server", "chimera_stats", "count", "open_burst", "warmup_limit_s", "warmup_ms",
    "elapsed_ns", "p50_ns", "p95_ns",
    "p99_ns", "p999_ns", "max_ns", "tail_mean_ns", "client_cpu_ms", "client_peak_mib", "client_rss_mib",
    "server_cpu_ns", "server_cpu_ms", "server_peak_mib", "server_rss_mib",
    "client_udp_sockets", "client_udp_drops", "server_udp_sockets", "server_udp_drops",
    "echo_udp_sockets", "echo_udp_drops", "error",
)


def order(round_index):
    # Each pair occupies every position and follows each other pair once in eight rounds.
    for i in range(len(PAIRS)):
        offset = (i + 1) // 2 if i % 2 else -(i // 2)
        yield PAIRS[(round_index + offset) % len(PAIRS)]


@contextmanager
def child(cpus, cmd, password=None):
    run = (["taskset", "-c", cpus] if cpus else []) + cmd
    env = dict(os.environ, TSUBASA_PASSWORD=password) if password else None
    with subprocess.Popen(run, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0) as p:
        try:
            yield p
        finally:
            if p.poll() is None:
                p.kill()
            p.wait()


def read(p, stage, timeout=45):
    if not select.select([p.stdout], [], [], timeout)[0]:
        raise TimeoutError(stage)
    line = p.stdout.readline()
    if not line:
        raise RuntimeError(f"load process stopped during {stage}")
    return line.decode().strip()


def udp_counters(pid, proc=Path("/proc")):
    """Read only this child's live UDP sockets. Duplicated descriptors count once."""
    process = proc / str(pid)
    sockets = set()
    for fd in (process / "fd").iterdir():
        try:
            handle = os.readlink(fd)
        except FileNotFoundError:
            continue  # A descriptor closed between listing it and reading the link.
        if handle.startswith("socket:[") and handle.endswith("]"):
            sockets.add(handle[8:-1])
    found = []
    for name in ("udp", "udp6"):
        table = process / "net" / name
        if name == "udp6" and not table.exists():
            continue
        for line in table.read_text().splitlines()[1:]:
            fields = line.split()
            if fields[9] in sockets:
                found.append(int(fields[-1]))
    if not found:
        raise RuntimeError("missing live UDP socket counters")
    return len(found), sum(found)


def cpu_clock(pid):
    """Return the process clock for a child that remains alive at both barriers."""
    get_id = ctypes.CDLL(None).clock_getcpuclockid
    get_id.argtypes = ctypes.c_int, ctypes.POINTER(ctypes.c_int)
    get_id.restype = ctypes.c_int
    clock = ctypes.c_int()
    rc = get_id(pid, ctypes.byref(clock))
    if rc:
        raise OSError(rc, os.strerror(rc))
    return lambda: time.clock_gettime_ns(clock.value)


def trial(row, args):
    client, label = row["client"], row["server"]
    sessions, flows, sizes, gap = CASES[row["case"]]
    kind = label
    if label in ("baseline", "candidate"):
        kind = "Chimera"
        args = argparse.Namespace(**vars(args), chimera_server=getattr(args, label))
    password = secrets.token_hex(24)
    with child(args.echo_cpus, [BIN / "release/rust-load", "echo"]) as echo, tempfile.TemporaryDirectory() as tmp:
        target = int(read(echo, "echo startup"))
        with socket.socket(type=socket.SOCK_DGRAM) as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        load = BIN / ("go-load" if client == "Go" else "release/rust-load")
        sizes_arg = ",".join(map(str, sizes))
        params = (port, target, sessions, flows, args.count // flows, sizes_arg, gap, args.open_burst)
        if row["case"] in BURSTS:
            params += ("burst",)
        with endpoint(kind, "server", Path(tmp), port, target, 0, password, args) as server, \
                child(args.client_cpus, [load, *map(str, params)], password) as driver:
            start = time.monotonic_ns()
            if read(driver, "warmup", args.warmup_timeout) != "READY":
                raise RuntimeError("missing warmup barrier")
            row["warmup_ms"] = round((time.monotonic_ns() - start) / 1e6, 3)
            time.sleep(0.015)
            clock = cpu_clock(server.pid)
            with resources(row, driver, server):
                cpu_start = clock()
                driver.stdin.write(b"RUN\n")
                if read(driver, "traffic") != "DONE":
                    raise RuntimeError("missing completion barrier")
                row["server_cpu_ns"] = clock() - cpu_start
            if args.socket_stats:
                for key, proc in (("client", driver), ("server", server), ("echo", echo)):
                    row[key + "_udp_sockets"], row[key + "_udp_drops"] = udp_counters(proc.pid)
            driver.stdin.write(b"REPORT\n")
            data = read(driver, "results").split()
            count, elapsed, p50, p95, p99, p999, maximum, tail = map(int, data)
            if (count != args.count or not 0 < p50 <= p95 <= p99 <= p999 <= maximum <= elapsed
                    or not p99 <= tail <= maximum):
                raise RuntimeError("incomplete or invalid measurement")
            driver.stdin.write(b"END\n")
            if driver.wait(timeout=5) or echo.poll() is not None:
                raise RuntimeError("load or echo process failed")
            row.update(elapsed_ns=elapsed, p50_ns=p50, p95_ns=p95, p99_ns=p99,
                       p999_ns=p999, max_ns=maximum, tail_mean_ns=tail)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rust-gateway", type=Path, default=ROOT / "target/release/examples/gateway")
    parser.add_argument("--client-cpus")
    parser.add_argument("--server-cpus")
    parser.add_argument("output", type=Path)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--echo-cpus")
    parser.add_argument("--socket-stats", action="store_true",
                        help="read lifetime drop counters for each process's live UDP sockets after timing")
    parser.add_argument("--chimera-stats", action="store_true",
                        help="enable user, inbound and outbound counters on both Chimera builds")
    parser.add_argument("--case", action="append", dest="cases", choices=CASES)
    parser.add_argument("--count", type=int, choices=[65536, 524288], default=65536)
    parser.add_argument("--warmup-timeout", type=int, default=45, help="seconds to wait for all flows")
    parser.add_argument("--open-burst", type=int, default=128)
    parser.add_argument("--rounds", type=int, default=8)
    args = parser.parse_args()
    cases = args.cases or ["large", "small", "paced"]
    if not 1 <= args.rounds <= 100 or len(cases) != len(set(cases)):
        parser.error("use 1..100 rounds and no duplicate cases")
    for path in [args.baseline, args.candidate, args.rust_gateway,
                 ROOT / "target/go-gateway", BIN / "go-load", BIN / "release/rust-load"]:
        if not path.is_file() or not os.access(path, os.X_OK):
            parser.error(f"expected an executable at {path}")
    if args.baseline.samefile(args.candidate):
        print("Both labels use the same server executable. This measures run-to-run variation.", file=sys.stderr)
    if not 1 <= args.open_burst <= 512:
        parser.error("use 1..512 flows per warmup group")
    if not 1 <= args.warmup_timeout <= 300:
        parser.error("use a warmup timeout of 1..300 seconds")
    failures = 0
    with args.output.open("x", newline="") as out:
        writer = csv.DictWriter(out, FIELDS, lineterminator="\n")
        writer.writeheader()
        for i in range(args.rounds):
            for case in cases:
                for client, server in order(i):
                    row = dict(case=case, round=i + 1, client=client, server=server, count=args.count,
                               chimera_stats=int(args.chimera_stats), open_burst=args.open_burst,
                               warmup_limit_s=args.warmup_timeout)
                    try:
                        trial(row, args)
                    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
                        row["error"] = type(exc).__name__
                        if isinstance(exc, TimeoutError):
                            row["error"] += " before READY" if "warmup_ms" not in row else " after READY"
                        print(f"{case} {client}→{server} {exc}", file=sys.stderr)
                        failures += 1
                    writer.writerow(row)
                    out.flush()
                    print(i + 1, case, client, server, row.get("error", "OK"), flush=True)
    return int(failures != 0)


if __name__ == "__main__":
    sys.exit(main())
