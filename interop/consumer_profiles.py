"""Check the checked-in Chimera profiles against the same Rust wire revision."""
import argparse
import json
import subprocess
import tomllib
from pathlib import Path

import yaml
from jsonschema import Draft202012Validator, FormatChecker
from referencing import Registry, Resource

from endpoint_matrix import ROOT, chimera_config


def check_schema(path, document, invalid=()):
    schema = json.loads(path.read_text())
    Draft202012Validator.check_schema(schema)
    # Resolve the inbound's sibling schema locally. Never fetch a URL from
    # an integration checkout when checking a config.
    registry = Registry()
    if path.name == "tsubasa-inbound.schema.json":
        url = "tsubasa-settings.schema.json"
        settings = json.loads(path.with_name(url).read_text())
        registry = registry.with_resource(url, Resource.from_contents(settings))
    check = Draft202012Validator(schema, registry=registry, format_checker=FormatChecker())
    if not check.is_valid(document):
        raise ValueError(f"example fails {path.name}")
    for mutation in invalid:
        if check.is_valid(document | mutation):
            raise ValueError(f"{path.name} accepts invalid {', '.join(mutation)}")


def revision(repo, package, kind):
    cargo = tomllib.loads((repo / package / "Cargo.toml").read_text())
    dependency = cargo["dependencies"]["tsubasa-wire"]
    sha = dependency["rev"]
    if not (dependency["optional"] and "profiles" in dependency["features"]
            and dependency["git"] == "https://github.com/MFSGA/tsubasa-rs.git"):
        raise ValueError("expected optional native profiles dependency")
    lock = tomllib.loads((repo / "Cargo.lock").read_text())
    sources = [p.get("source") for p in lock["package"] if p["name"] == dependency["package"]]
    if sources != [f'git+{dependency["git"]}?rev={sha}#{sha}']:
        raise ValueError("Cargo.lock and transport dependency differ")
    name = f"schemas/tsubasa-{kind}.schema.json"
    pinned = subprocess.check_output(["git", "show", f"{sha}:{name}"], cwd=ROOT)
    if (repo / name).read_bytes() != (ROOT / name).read_bytes() or (ROOT / name).read_bytes() != pinned:
        raise ValueError(f"{name} differs across the consumer, local tree and transport pin")
    return sha


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("client", type=Path)
    parser.add_argument("server", type=Path)
    args = parser.parse_args()
    client_pin = revision(args.client, "clash-lib", "client")
    server_pin = revision(args.server, "chimera_server_lib", "settings")
    if client_pin != server_pin:
        raise ValueError("the two consumers pin different revisions")

    client = yaml.safe_load((args.client / "examples/tsubasa.yaml").read_text())
    proxy = json.loads((ROOT / "examples/profiles/client.json").read_text())
    if client["proxies"] != [proxy] or client["rules"] != ["MATCH," + proxy["name"]]:
        raise ValueError("Chimera Client sample proxy or route has drifted")
    check_schema(args.client / "schemas/tsubasa-client.schema.json", proxy,
                 [{"paths": 0}, {"password": ""}, {"dialer-proxy": "DIRECT"}])

    server = json.loads((args.server / "examples/tsubasa.json").read_text())
    listener = json.loads((ROOT / "examples/profiles/server.json").read_text())
    if server != chimera_config(listener, 9000):
        raise ValueError("Chimera Server sample differs from the loopback fixture")
    if (proxy["port"], proxy["server"], proxy["password"]) != (
            listener["port"], listener["listen"], listener["users"]["local"]):
        raise ValueError("sample client and listener do not match")
    inbound = server["inbounds"][0]
    check_schema(args.server / "schemas/tsubasa-settings.schema.json", inbound["settings"],
                 [{"users": {}}, {"policy": "padup"}, {"cc": "false"}])
    check_schema(args.server / "schemas/tsubasa-inbound.schema.json", inbound,
                 [{"settings": {}}, {"listen": "example.test"}, {"port": 0},
                  {"streamSettings": {}}, {"protocol": "unknown"}])
    print(f"Both Chimera locks, schemas and examples match transport {client_pin}")


if __name__ == "__main__":
    main()
