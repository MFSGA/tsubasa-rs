"""Run isolated native Tsubasa processes against one local TCP/UDP target on Linux."""
import argparse
import csv
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager

from endpoint_traffic import Traffic, bind_pair, destination, summary

ROOT = Path(__file__).resolve().parents[1]
NAMES = ("Go", "Rust", "Mihomo")


def usage(process):
    stat = Path(f"/proc/{process.pid}/stat").read_text().rsplit(")", 1)[1].split()
    cpu = (int(stat[11]) + int(stat[12])) / os.sysconf("SC_CLK_TCK")
    status = Path(f"/proc/{process.pid}/status").read_text()
    peak = int(status.split("VmHWM:")[1].split()[0]) / 1024
    return cpu, peak


def wait_for_port(process, port, protocol):
    end = time.monotonic() + 20
    while time.monotonic() < end:
        if process.poll() is not None:
            raise RuntimeError(f"peer exited with {process.returncode}")
        for path in (f"/proc/net/{protocol}", f"/proc/net/{protocol}6"):
            if not Path(path).exists():
                continue
            for row in Path(path).read_text().splitlines()[1:]:
                fields = row.split()
                if int(fields[1].split(":")[-1], 16) == port and fields[3] == ("0A" if protocol == "tcp" else "07"):
                    return
        time.sleep(0.02)
    raise TimeoutError(f"peer failed to bind {protocol}")


def config(role, port, password):
    obj = json.loads((ROOT / f"examples/profiles/{role}.json").read_text())
    obj["port"] = port
    if role == "client":
        obj["password"] = password
    else:
        obj["users"] = {"local": password}
    return obj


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
        cmd = [ROOT / "target/release/examples/gateway", role, path, *args]
    elif kind == "Mihomo":
        cmd = [options.mihomo.resolve(), "-d", work, "-f", path]
        if client:
            settings = {"proxies": [settings], "socks-port": app, "rules": ["MATCH,tsubasa-local"]}
        else:
            settings = {"listeners": [settings],
                        "rules": [f"AND,((IP-CIDR,127.0.0.1/32,no-resolve),(DST-PORT,{target})),DIRECT", "MATCH,REJECT"]}
        settings.update({"mode": "rule", "log-level": "error"})
    else:
        raise ValueError(kind)
    path.write_text(json.dumps(settings))
    with (work / "run.log").open("w+") as log:
        process = subprocess.Popen(cmd, cwd=work, env=env, stdout=log, stderr=log)
        try:
            wait_for_port(process, app if client else port, "tcp" if client else "udp")
            if kind == "Mihomo":
                # hub/executor binds before loading providers, runtime.GC and
                # tunnel.OnRunning. A bound listener can still drop requests.
                time.sleep(0.15)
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


def run(client, server, options, target):
    for i in range(options.rounds):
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
                flow = Traffic(app, target, client not in ("Rust", "Go"))
                # All processes complete a checked request before CPU and
                # steady-state samples. Some clients derive keys lazily.
                first = flow.prime()
                before = [usage(p)[0] for p in (peer, listener)]
                row = {"client": client, "server": server, "round": i + 1, "first_ms": first,
                       **flow.tcp(options.kib * 1024), **flow.udp()}
                for key, old, proc in zip(("client", "server"), before, (peer, listener)):
                    cpu, peak = usage(proc)
                    row[key + "_cpu_ms"] = round((cpu - old) * 1000)
                    row[key + "_peak_mib"] = round(peak, 1)
                yield row


def write(path, rows):
    with path.open("x", newline="") as f:
        output = csv.DictWriter(f, fieldnames=rows[0], lineterminator="\n")
        output.writeheader()
        output.writerows(rows)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("out", type=Path)
    parser.add_argument("--clients", nargs="+", choices=NAMES, default=NAMES)
    parser.add_argument("--servers", nargs="+", choices=NAMES, default=NAMES)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--kib", type=int, default=2048)
    parser.add_argument("--mihomo", type=Path, default=os.environ.get("MIHOMO_BIN", "target/mihomo"))
    args = parser.parse_args()
    if not (1 <= args.rounds <= 100 and 1 <= args.kib <= 65536):
        parser.error("expect 1..100 rounds of 1..65536 KiB per flow")
    args.out.mkdir(parents=True)
    for pin in ("upstream.rev", "mihomo.rev"):
        if pin == "upstream.rev" or "Mihomo" in [*args.clients, *args.servers]:
            (args.out / pin).write_text((ROOT / "interop" / pin).read_text())
    rows = []
    with destination() as target:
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


if __name__ == "__main__":
    main()
