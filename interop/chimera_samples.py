"""Exercise the two shipped Chimera examples in an isolated Linux network namespace."""
import argparse
import json
import secrets
import select
import socket
import tempfile
from contextlib import ExitStack
from pathlib import Path

import yaml

from endpoint_matrix import running
from endpoint_traffic import HOST, exact, socks, socks_address


def prepare(repo, role, work, password, ip):
    client = role == "client"
    path = work / ("tsubasa.yaml" if client else "tsubasa.json")
    text = (repo / "examples" / path.name).read_text()
    placeholder = "replace-this-local-example"
    if text.count(placeholder) != 1:
        raise ValueError(f"unexpected credential in {path.name}")
    text = text.replace(placeholder, password)
    # The IPv4 case uses the actual files with only the credential changed.
    if ip != HOST:
        if client:
            doc = yaml.safe_load(text)
            doc["proxies"][0]["server"] = ip
            doc["ipv6"] = True
            text = yaml.safe_dump(doc)
        else:
            doc = json.loads(text)
            doc["inbounds"][0]["listen"] = ip
            doc["outbounds"][0]["settings"]["finalRules"][0]["ip"] = [ip + "/128"]
            text = json.dumps(doc)
    path.write_text(text)
    release = repo / "target/release"
    if client:
        cmd = [release / "clash-rs", "-d", work, "-c", path]
    else:
        cmd = [release / "chimera_server_app", "-c", path]
    return running("Chimera", role, work, cmd, 1080 if client else 15300, password)


def proxy():
    return socket.create_connection((HOST, 1080), timeout=5)


def exchange(ip, tcp, udp, app):
    data = secrets.token_bytes(32)
    with proxy() as conn:
        socks(conn, 1, 9000, ip)
        conn.sendall(data)
        with tcp.accept()[0] as target:
            target.settimeout(5)
            if exact(target, len(data)) != data:
                raise ValueError("incorrect TCP request")
            target.sendall(data[::-1])
            if exact(conn, len(data)) != data[::-1]:
                raise ValueError("incorrect TCP response")
    header = b"\0\0\0" + socks_address(9000, ip)
    app.send(header + data)
    request, source = udp.recvfrom(4096)
    if request != data:
        raise ValueError("incorrect UDP request")
    udp.sendto(data[::-1], source)
    if app.recv(4096) != header + data[::-1]:
        raise ValueError("incorrect UDP response")


def run(client, server, ip):
    password = secrets.token_hex(24)
    with ExitStack() as stack:
        def local(port, kind):
            family = socket.AF_INET if ip == HOST else socket.AF_INET6
            sock = stack.enter_context(socket.socket(family, kind))
            sock.settimeout(5)
            sock.bind((ip, port))
            if kind == socket.SOCK_STREAM:
                sock.listen(4)
            return sock

        tcp, udp = local(9000, socket.SOCK_STREAM), local(9000, socket.SOCK_DGRAM)
        blocked = [local(9001, kind) for kind in (socket.SOCK_STREAM, socket.SOCK_DGRAM)]
        for role, repo in (("server", server), ("client", client)):
            work = Path(stack.enter_context(tempfile.TemporaryDirectory()))
            stack.enter_context(prepare(repo, role, work, password, ip))
        control = stack.enter_context(proxy())
        app = stack.enter_context(socket.socket(type=socket.SOCK_DGRAM))
        app.settimeout(5)
        app.bind((HOST, 0))
        _, port = socks(control, 3, app.getsockname()[1])
        app.connect((HOST, port))
        exchange(ip, tcp, udp, app)
        # CONNECT can succeed before remote policy runs. Observe both actual
        # destinations through an allowed follow-up and one more second.
        conn = stack.enter_context(proxy())
        try:
            socks(conn, 1, 9001, ip)
            conn.sendall(b"denied")
        except ConnectionRefusedError:
            pass
        app.send(b"\0\0\0" + socks_address(9001, ip) + b"denied")
        exchange(ip, tcp, udp, app)
        if select.select(blocked, [], [], 1)[0]:
            raise ValueError("unauthorized egress to port 9001")
    print(f"{ip} TCP and UDP passed before and after denial, no egress to port 9001")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("client", type=Path)
    parser.add_argument("server", type=Path)
    parser.add_argument("ip", choices=(HOST, "::1"))
    args = parser.parse_args()
    run(args.client.resolve(), args.server.resolve(), args.ip)
