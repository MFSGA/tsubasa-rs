"""Run isolated native Tsubasa processes against one local TCP/UDP target on Linux."""
import argparse
import csv
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager

from endpoint_traffic import COUNT, HOST, SAMPLES, Traffic, bind_pair, destination, summary

ROOT = Path(__file__).resolve().parents[1]
DEFAULT = ("Go", "Rust", "Mihomo")
NAMES = (*DEFAULT, "Chimera")


def usage(process):
    stat = Path(f"/proc/{process.pid}/stat").read_text().rsplit(")", 1)[1].split()
    cpu = (int(stat[11]) + int(stat[12])) / os.sysconf("SC_CLK_TCK")
    status = Path(f"/proc/{process.pid}/status").read_text()
    peak = int(status.split("VmHWM:")[1].split()[0]) / 1024
    rss = int(status.split("VmRSS:")[1].split()[0]) / 1024
    return cpu, peak, rss


@contextmanager
def resources(row, client, server):
    """Measure process CPU for this interval and memory before teardown."""
    before = [usage(p)[0] for p in (client, server)]
    yield
    for key, old, proc in zip(("client", "server"), before, (client, server)):
        cpu, peak, rss = usage(proc)
        row[key + "_cpu_ms"] = round((cpu - old) * 1000)
        row[key + "_peak_mib"] = round(peak, 1)
        row[key + "_rss_mib"] = round(rss, 1)


def wait_for_port(process, port, protocol, ready=None):
    end = time.monotonic() + 20
    while time.monotonic() < end:
        if process.poll() is not None:
            raise RuntimeError(f"peer exited with {process.returncode}")
        if ready is not None and not ready.is_file():
            time.sleep(0.02)
            continue
        for path in (f"/proc/net/{protocol}", f"/proc/net/{protocol}6"):
            if not Path(path).exists():
                continue
            for row in Path(path).read_text().splitlines()[1:]:
                fields = row.split()
                if int(fields[1].split(":")[-1], 16) == port and fields[3] == ("0A" if protocol == "tcp" else "07"):
                    return
        time.sleep(0.02)
    raise TimeoutError(f"peer did not finish starting its {protocol} listener")


def config(role, port, password):
    obj = json.loads((ROOT / f"examples/profiles/{role}.json").read_text())
    obj["port"] = port
    if role == "client":
        obj["password"] = password
    else:
        obj["users"] = {"local": password}
    return obj


def chimera_inbound(settings):
    return {
        "protocol": settings["type"], "tag": settings["name"],
        "listen": settings["listen"], "port": settings["port"],
        "settings": {k: v for k, v in settings.items()
                     if k not in ("name", "type", "listen", "port")},
    }


def chimera_config(settings, target):
    return {
        "inbounds": [chimera_inbound(settings)],
        "outbounds": [{"protocol": "freedom", "tag": "local-test", "settings": {
            "finalRules": [
                {"action": "allow", "network": ["tcp", "udp"],
                 "ip": ["127.0.0.1/32"], "port": target},
                {"action": "block"},
            ],
        }}],
    }


@contextmanager
def endpoint(kind, role, root, port, target, app, password, options):
    work = root / role
    work.mkdir()
    path = work / "config.json"
    settings = config(role, port, password)
    client = role == "client"
    env = os.environ.copy()
    args = [str(target)] + ([str(app)] if client else [])
    if kind == "Go":
        cmd = [ROOT / "target/go-gateway", role, str(port), *args]
        env["TSUBASA_PASSWORD"] = password
    elif kind == "Rust":
        cmd = [options.rust_gateway.resolve(), role, path, *args]
    elif kind == "Mihomo":
        cmd = [options.mihomo.resolve(), "-d", work, "-f", path]
        if client:
            settings = {"proxies": [settings], "socks-port": app, "rules": ["MATCH,tsubasa-local"]}
        else:
            settings = {"listeners": [settings],
                        "rules": [f"AND,((IP-CIDR,127.0.0.1/32,no-resolve),(DST-PORT,{target})),DIRECT", "MATCH,REJECT"]}
        settings.update({"mode": "rule", "log-level": "error"})
    elif kind == "Chimera" and client:
        cmd = [options.chimera_client.resolve(), "-d", work, "-c", path]
        settings = {
            "socks-port": app, "bind-address": "127.0.0.1", "allow-lan": False,
            "mode": "rule", "log-level": "error", "dns": {"enable": False},
            "proxies": [settings], "rules": ["MATCH,tsubasa-local"],
        }
    elif kind == "Chimera":
        cmd = [options.chimera_server.resolve(), "-c", path]
        settings = chimera_config(settings, target)
        if getattr(options, "chimera_stats", False):
            settings["policy"] = {
                "levels": {"0": {"statsUserUplink": True, "statsUserDownlink": True, "statsUserOnline": True}},
                "system": {"statsInboundUplink": True, "statsInboundDownlink": True,
                           "statsOutboundUplink": True, "statsOutboundDownlink": True},
            }
    else:
        raise ValueError(kind)
    cpus = options.client_cpus if client else options.server_cpus
    if cpus:
        cmd = ["taskset", "-c", cpus, *cmd]
    path.write_text(json.dumps(settings))
    with running(kind, role, work, cmd, app if client else port, password, env) as process:
        yield process


@contextmanager
def running(kind, role, work, cmd, port, password, env=None, protocol=None):
    ready = None
    if kind == "Mihomo":
        # The listener binds before tunnel.OnRunning. The post-up hook
        # runs after hub.Parse and writes only in this endpoint's fresh cwd.
        ready = work / "mihomo.ready"
        cmd = [*cmd, "-post-up", ": > mihomo.ready"]
    with (work / "run.log").open("w+") as log:
        process = subprocess.Popen(cmd, cwd=work, env=env, stdout=log, stderr=log)
        try:
            wait_for_port(process, port, protocol or ("tcp" if role == "client" else "udp"), ready)
            yield process
            if process.poll() is not None:
                raise RuntimeError(f"{kind} {role} exited unexpectedly")
        except BaseException:
            log.seek(0)
            print(kind, role, log.read()[-1500:].replace(password, "(fixture)"), file=sys.stderr)
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


@contextmanager
def processes(client, server, options, target):
    with tempfile.TemporaryDirectory() as name:
        root = Path(name)
        password = secrets.token_hex(24)
        t1, u1 = bind_pair()
        t2, u2 = bind_pair()
        port, app = t1.getsockname()[1], t2.getsockname()[1]
        for s in (t1, u1, t2, u2):
            s.close()
        args = root, port, target, app, password, options
        with endpoint(server, "server", *args) as listener, endpoint(client, "client", *args) as peer:
            yield app, peer, listener


def check_oversize(server, options):
    """One oversized reply may be lost. The same association must still work."""
    with socket.socket(type=socket.SOCK_DGRAM) as dst, socket.socket(type=socket.SOCK_DGRAM) as app:
        for sock in (dst, app):
            sock.bind((HOST, 0))
            sock.settimeout(3)
        with processes("Go", server, options, dst.getsockname()[1]) as (port, _, _):
            app.connect((HOST, port))
            app.send(b"open")
            request, source = dst.recvfrom(65536)
            if request != b"open":
                raise ValueError("unexpected first datagram")
            # Upstream refuses to fragment a packet with the QUIC fixed bit.
            dst.sendto(b"\x40" * 4096, source)
            dst.sendto(b"after", source)
            if app.recv(65536) != b"after":
                raise ValueError("expected just the short reply after the oversize")
            app.send(b"same")
            if dst.recvfrom(65536) != (b"same", source):
                raise ValueError("target socket changed")
            dst.sendto(b"last", source)
            if app.recv(65536) != b"last":
                raise ValueError("follow-up response")
    print(f"Go -> {server} oversize dropped, same socket, two short replies", flush=True)
    return {"client": "Go", "server": server, "oversize_bytes": 4096,
            "oversize_received": 0, "same_socket": True, "short_replies": 2}


def run(client, server, options, target):
    for i in range(options.rounds):
        with processes(client, server, options, target) as (app, peer, listener):
            flow = Traffic(app, target, client not in ("Rust", "Go"), options.latency_samples)
            # All processes complete a checked request before CPU and
            # steady-state samples. Some clients derive keys lazily.
            first = flow.prime()
            row = {"client": client, "server": server, "round": i + 1, "first_ms": first}
            with resources(row, peer, listener):
                row.update(flow.tcp(options.kib * 1024))
                row.update(flow.udp(options.udp_count))
            yield row


def write(path, rows):
    with path.open("x", newline="") as f:
        output = csv.DictWriter(f, fieldnames=rows[0], lineterminator="\n")
        output.writeheader()
        output.writerows(rows)


def sample_count(value):
    count = int(value)
    if not 1 <= count <= 65536:
        raise argparse.ArgumentTypeError("expect 1..65536 messages per round")
    return count


def traffic_options(parser, udp_default):
    parser.add_argument("--udp-count", type=sample_count, default=udp_default,
                        help="checked bulk UDP messages per round (default %(default)s)")
    parser.add_argument("--latency-samples", type=sample_count, default=SAMPLES,
                        help="checked serial requests per protocol and round (default %(default)s)")


def gateway_options(parser):
    parser.add_argument("--rust-gateway", type=Path, default=ROOT / "target/release/examples/gateway")
    parser.add_argument("--client-cpus", help="optional taskset CPU list for the client")
    parser.add_argument("--server-cpus", help="optional taskset CPU list for the server")
    traffic_options(parser, COUNT)
    parser.add_argument("--separate-target", action="store_true",
                        help="run the echo service in a separate Python process")


def main():
    parser = argparse.ArgumentParser()
    gateway_options(parser)
    parser.add_argument("out", type=Path)
    parser.add_argument("--clients", nargs="+", choices=NAMES, default=DEFAULT)
    parser.add_argument("--servers", nargs="+", choices=NAMES, default=DEFAULT)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--kib", type=int, default=2048)
    parser.add_argument("--mihomo", type=Path, default=os.environ.get("MIHOMO_BIN", "target/mihomo"))
    parser.add_argument("--chimera-client", type=Path, default=os.environ.get("CHIMERA_CLIENT_BIN"))
    parser.add_argument("--chimera-server", type=Path, default=os.environ.get("CHIMERA_SERVER_BIN"))
    parser.add_argument("--check-oversize", action="store_true",
                        help="also check UDP flow recovery using a fresh Go client per server")
    args = parser.parse_args()
    if "Chimera" in args.clients and not args.chimera_client:
        parser.error("set --chimera-client or CHIMERA_CLIENT_BIN")
    if "Chimera" in args.servers and not args.chimera_server:
        parser.error("set --chimera-server or CHIMERA_SERVER_BIN")
    if not (1 <= args.rounds <= 100 and 1 <= args.kib <= 65536):
        parser.error("expect 1..100 rounds of 1..65536 KiB per flow")
    args.out.mkdir(parents=True)
    for pin in ("upstream.rev", "mihomo.rev"):
        if pin == "upstream.rev" or "Mihomo" in [*args.clients, *args.servers]:
            (args.out / pin).write_text((ROOT / "interop" / pin).read_text())
    rows = []
    with destination(args.separate_target) as target:
        for client in args.clients:
            for server in args.servers:
                print(f"{client} -> {server}", flush=True)
                pair = []
                for row in run(client, server, args, target):
                    print(*(row[k] for k in ("round", "tcp_mbps", "tcp_p95_ms", "udp_mbps", "udp_p95_ms")), flush=True)
                    pair.append(row)
                write(args.out / f"{client}-{server}.csv", pair)
                rows.extend(pair)
    write(args.out / "summary.csv", list(summary(rows)))
    if args.check_oversize:
        write(args.out / "oversize.csv", [check_oversize(s, args) for s in args.servers])


if __name__ == "__main__":
    main()
