"""Package the two relay commands and check the actual binaries on their target OS."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import secrets
import socket
import subprocess
import tarfile
import time
import tomllib
import zipfile
from contextlib import ExitStack

ROOT = Path(__file__).resolve().parents[1]
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
TARGETS = {
    "x86_64-unknown-linux-musl": "linux-x86_64",
    "aarch64-unknown-linux-musl": "linux-arm64",
    "x86_64-pc-windows-msvc": "windows-x86_64",
    "aarch64-apple-darwin": "macos-arm64",
}
LOCAL = "127.0.0.1"


def output(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True, encoding="utf-8").strip()


def notices(target):
    names = set(line.split(" (")[0] for line in output(
        "cargo", "tree", "--locked", "--target", target, "--edges", "normal",
        "--prefix", "none", "--format", "{p}").splitlines())
    packages = json.loads(output("cargo", "metadata", "--locked", "--filter-platform", target,
                                 "--format-version", "1"))["packages"]
    pulp = next((Path(p["manifest_path"]).parent for p in packages if p["name"] == "pulp"), None)
    texts = []
    for package in sorted(packages, key=lambda p: (p["name"], p["version"])):
        name = package["name"] + " v" + package["version"]
        if name not in names:
            continue
        names.remove(name)
        if package["source"] is None:
            continue
        folder = Path(package["manifest_path"]).parent
        if package["name"] == "pulp-wasm-simd-flag":
            folder = pulp  # This workspace crate shares pulp's MIT license.
        files = [p for p in sorted(folder.iterdir()) if p.is_file() and
                 p.name.lower().startswith(("license", "licence", "notice", "copying", "copyright"))]
        if not files:
            raise ValueError("missing license of " + name)
        texts.append(name + " — " + str(package["license"]))
        for file in files:
            texts.append(file.read_text(encoding="utf-8"))
    if names:
        raise ValueError(f"missing metadata for {names}")
    return "\n\n".join(texts).encode()


def bind():
    sock = socket.socket(type=socket.SOCK_DGRAM)
    sock.bind((LOCAL, 0))
    return sock


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()


def smoke(programs):
    if platform.system() == "Darwin":
        with bind() as source, bind() as dest:
            source.connect(dest.getsockname())
            try:
                source.sendto(b"probe", dest.getsockname())
            except OSError as err:
                print(f"Darwin connected UDP sendto probe: {err}", flush=True)
            source.send(b"connected")
    env = os.environ.copy()
    env.pop("TSUBASA_PASSWORD", None)
    for role, path in programs.items():
        version = subprocess.check_output([path, "--version"], env=env)
        if version.strip() != f"tsubasa-{role} {VERSION}".encode():
            raise ValueError(f"version mismatch in {role}")
        if b"TSUBASA_PASSWORD" not in subprocess.check_output([path, "--help"], env=env):
            raise ValueError(f"missing help for {role}")
    env["TSUBASA_PASSWORD"] = secrets.token_hex(24)
    with ExitStack() as stack:
        target, server, client, app = [stack.enter_context(bind()) for _ in range(4)]
        address = [f"{LOCAL}:{s.getsockname()[1]}" for s in (target, server, client)]
        local = client.getsockname()
        for role, index, flag, sock in [("server", 1, "-upstream", server), ("client", 2, "-server", client)]:
            sock.close()
            proc = subprocess.Popen([programs[role], "-listen", address[index], flag, address[index - 1],
                                     "-hybrid", "-cc", "-fec"], env=env)
            stack.callback(stop, proc)
            end = time.monotonic() + 30
            while True:
                if proc.poll() is not None or time.monotonic() > end:
                    raise RuntimeError(f"{role} failed to bind")
                with socket.socket(type=socket.SOCK_DGRAM) as probe:
                    try:
                        probe.bind((LOCAL, int(address[index].split(":")[-1])))
                    except OSError:
                        break
                time.sleep(0.05)
        target.settimeout(15)
        app.settimeout(15)
        for n in (1, 128, 512, 1200, 1452, 4096, 8192):
            print(f"Checking {n}-byte application payload", flush=True)
            data = secrets.token_bytes(n)
            app.sendto(data, local)
            msg, peer = target.recvfrom(65536)
            if msg != data:
                raise ValueError(f"upload mismatch at {n}")
            target.sendto(data[::-1], peer)
            if app.recvfrom(65536) != (data[::-1], local):
                raise ValueError(f"download mismatch at {n}")
    print("UDP loopback passed 7/7 in both directions with hybrid handshake, CC and FEC")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("target", choices=TARGETS)
    parser.add_argument("--out", type=Path, default=ROOT / "target/dist")
    parser.add_argument("--build", action="store_true")
    args = parser.parse_args()
    label = TARGETS[args.target]
    machine = platform.machine().lower().replace("amd64", "x86_64").replace("aarch64", "arm64")
    system = platform.system().lower().replace("darwin", "macos")
    if label != f"{system}-{machine}":
        raise ValueError(f"native run required for {label}, found {system}-{machine}")
    if args.build:
        flags = [f"--remap-path-prefix={Path.home()}=/build", f"--remap-path-prefix={ROOT}=/source",
                 "-C", "strip=symbols"]
        if system == "linux":
            flags.extend(("-C", "linker=rust-lld"))
        subprocess.run(["cargo", "build", "--locked", "--release", "--bins", "--target", args.target],
                       cwd=ROOT, env={**os.environ, "CARGO_ENCODED_RUSTFLAGS": "\x1f".join(flags)}, check=True)
    windows = system == "windows"
    base = ROOT / "target" / args.target / "release"
    programs = {role: base / ("tsubasa-" + role + (".exe" if windows else "")) for role in ("client", "server")}
    smoke(programs)
    files = {p.name: p.read_bytes() for p in programs.values()}
    for name, data in files.items():
        if any(str(p).encode() in data for p in (Path.home(), ROOT)):
            raise ValueError(f"local path embedded in {name}, remap compiler paths")
    files.update({p.name: p.read_bytes() for p in (ROOT / "LICENSE", ROOT / "NOTICE", ROOT / "docs/QUICKSTART.md")})
    files["THIRD-PARTY.txt"] = notices(args.target)
    files["REVISION.txt"] = (output("git", "rev-parse", "HEAD") + "\n").encode()
    prefix = f"tsubasa-rs-v{VERSION}-{label}"
    args.out.mkdir(parents=True, exist_ok=True)
    archive = args.out / (prefix + (".zip" if windows else ".tar.gz"))
    if windows:
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as z:
            for name, data in files.items():
                z.writestr(prefix + "/" + name, data)
    else:
        with tarfile.open(archive, "w:gz") as tar:
            for name, data in files.items():
                info = tarfile.TarInfo(prefix + "/" + name)
                info.size = len(data)
                info.mode = 0o755 if name.startswith("tsubasa-") else 0o644
                tar.addfile(info, io.BytesIO(data))
    line = hashlib.sha256(archive.read_bytes()).hexdigest() + "  " + archive.name
    (args.out / (archive.name + ".sha256")).write_bytes((line + "\n").encode())
    print(line)


if __name__ == "__main__":
    main()
