"""Generate and check the native proxy/listener object contracts."""
import argparse
import json
import re
import subprocess
from pathlib import Path

from jsonschema import Draft202012Validator

ROOT = Path(__file__).resolve().parents[1]
REF = (ROOT / "interop/mihomo.rev").read_text().strip()
SCHEMA = "https://json-schema.org/draft/2020-12/schema"
SOURCE = "https://github.com/MetaCubeX/mihomo/blob/" + REF + "/"
PORT = {"type": "integer", "minimum": 1, "maximum": 65535}
NAME = {"type": "string", "pattern": r"\S"}
PASSWORD = {"type": "string", "minLength": 1, "writeOnly": True,
            "description": "Nonempty pre-shared password. Replace the sample on both ends."}
COMMON = {
    "mtu": {"type": "integer", "minimum": 508, "maximum": 2048, "default": 1452,
            "description": "Outer UDP payload bytes. Mihomo accepts up to 65507. Rust caps the native envelope at 2048."},
    "window": {"type": "string", "pattern": r"^(auto|none|0|[0-9]{1,5}-[0-9]{1,5})$", "default": "auto",
               "description": "IPv4 total lengths including 28 header bytes. Rust also checks order, range and the remaining usable MTU."},
    "policy": {"const": "auto", "default": "auto",
               "description": "Only automatic packet sizing is supported. Forced padup and split policies are unavailable."},
    "cc": {"type": "boolean", "default": False,
           "description": "True requests inline datagrams. Otherwise negotiate separate DATA packets when possible. Reliable streams always use pacing."},
}
BASE = {"name": NAME, "type": {"const": "tsubasa"}, "port": PORT}
CLIENT = {
    **BASE,
    "server": {"type": "string", "pattern": r"^[^\s/@\[\]\\]+$",
               "description": "A DNS name or unbracketed IP without a port. Use one server and one port."},
    "password": PASSWORD,
    "udp": {"type": "boolean", "default": False, "description": "Allow UDP flows. TCP is always available."},
    "paths": {"type": "integer", "minimum": 1, "maximum": 16, "default": 1,
              "description": "Concurrent local UDP sockets to the same server. Alternate servers and addresses are unavailable."},
    "keepalive": {"type": "string", "pattern": r"^(0|[0-9]+(ms|s|m|h))$", "default": "15s",
                  "description": "Integer ms, s, m or h up to 24 hours. Zero disables keepalives. Composite and fractional Go durations are unavailable."},
    "calibrate": {"type": "boolean", "default": True,
                  "description": "Use automatic size surveys. Individual sweep parameters are fixed."},
    **COMMON,
}
SETTINGS = {
    "password": PASSWORD,
    "users": {"type": "object", "maxProperties": 64, "propertyNames": NAME,
              "additionalProperties": PASSWORD,
              "description": "Named passwords. At most 64 credentials including a shared password. Runtime rejects duplicate passwords."},
    "idle": {"type": "string", "pattern": r"^0*[1-9][0-9]*(ms|s|m|h)$", "default": "120s",
             "description": "Server inactivity deadline. One positive integer interval of at most seven days."},
    **COMMON,
}
UNSUPPORTED = {
    "conn-window stream-window stream-send-buffer": "Buffers and receive credit use the library defaults.",
    "max-rate": "The controller has no application rate cap.",
    "tail-repair reorder reorder-hold reorder-depth": "Recovery and reordering use the library defaults.",
    "fec-gen fec-min fec-max fec-flush fec-adapt fec-target fec harq": "Streams selects its own coding groups and repairs. Raw UDP FEC flags do not apply to this adapter.",
    "obfs-prefix": "Only the native hybrid wire format is accepted.",
}
OUTBOUND = {
    "ports servers also hop": "Only one fixed server endpoint is supported. Use paths for multiple local sockets.",
    "obfs hello autotune look look-name renew-flows rests": "Only native hybrid framing is implemented.",
    "calibrate-sizes calibrate-min calibrate-max calibrate-repeat calibrate-timeout calibrate-interval pmtu":
        "Only the calibrate switch and MTU ceiling are configurable.",
}
INBOUND = {
    "peers refuse": "Use users with unique passwords. Per-key refusal and credential rotation lists are unavailable.",
    "look-site": "The native listener has no site forwarding.",
}


def contract(kind, example, source=None):
    client = kind == "client"
    path = "adapter/outbound/tsubasa.go" if client else "listener/inbound/tsubasa.go"
    fields = dict(CLIENT if client else SETTINGS)
    if kind == "server":
        fields.update(BASE)
        fields["listen"] = {"type": "string", "anyOf": [{"format": "ipv4"}, {"format": "ipv6"}],
                            "description": "Explicit IP literal. Multi-port listeners are unavailable."}
    unsupported = {**UNSUPPORTED, **(OUTBOUND if client else INBOUND)}
    for group, why in unsupported.items():
        for key in group.split():
            fields[key] = {"description": "Unsupported Mihomo option. " + why, "not": {}}
    if source:
        assert subprocess.check_output(["git", "-C", source, "rev-parse", "HEAD"], text=True).strip() == REF
        block = (source / path).read_text().split("type TsubasaOption struct {")[1].split("\n}")[0]
        names = set(re.findall(r'(?:proxy|inbound):"([a-z0-9-]+)', block))
        extra = {"type"} if client else {"type", "name", "listen", "port"}
        assert names == set(fields) - extra, (kind, names ^ (set(fields) - extra))
    required = {"client": ["name", "type", "server", "port", "password"],
                "server": ["name", "type", "listen", "port"], "settings": []}[kind]
    schema = {
        "$schema": SCHEMA,
        "title": f"Tsubasa native {kind}",
        "description": f"One object for the native Streams adapter. Mihomo reference {SOURCE}{path}. "
                       "Unknown fields are errors. Host-specific dialers and routing options belong to the embedding application.",
        "type": "object",
        "additionalProperties": False,
        "required": required,
        "properties": fields,
        "examples": [example],
    }
    if not client:
        schema["anyOf"] = [{"required": ["password"]}, {"required": ["users"], "properties": {"users": {"minProperties": 1}}}]
        schema["if"] = {"required": ["password"]}
        schema["then"] = {"properties": {"users": {"maxProperties": 63}}}
    return schema


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--write", action="store_true")
    parser.add_argument("--mihomo", type=Path)
    args = parser.parse_args()
    profiles = ROOT / "examples/profiles"
    for name in ("client", "server", "settings"):
        path = ROOT / "schemas" / f"tsubasa-{name}.schema.json"
        obj = json.loads((profiles / ("client.json" if name == "client" else "server.json")).read_text())
        if name == "settings":
            obj = {k: v for k, v in obj.items() if k in SETTINGS}
        data = contract(name, obj, args.mihomo)
        Draft202012Validator.check_schema(data)
        validator = Draft202012Validator(data, format_checker=Draft202012Validator.FORMAT_CHECKER)
        validator.validate(obj)
        for key, prop in data["properties"].items():
            if "not" in prop:
                assert not validator.is_valid({**obj, key: False}), key
        for change in ({"port": 0} if name != "settings" else {"users": {}},
                       {"mtu": 2049}, {"extra": True}, {"password": ""}):
            assert not validator.is_valid({**obj, **change}), change
        text = json.dumps(data, indent=2, ensure_ascii=False) + "\n"
        if args.write:
            path.write_text(text)
        if path.read_text() != text:
            raise SystemExit(f"{path} differs. Run interop/profiles_schema.py --write")
        print(name, "validated", len(data["properties"]), "fields including unsupported options")


if __name__ == "__main__":
    main()
