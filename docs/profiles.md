# Native Streams profiles

Enable Cargo feature `profiles` for the Tokio adapter and typed Serde
objects. The UDP relay command line has its own flags. The JSON files
below describe individual objects that an application embeds.

| Object | Rust type in `profiles` | Example | JSON Schema 2020-12 |
|---|---|---|---|
| Mihomo proxy | `ClientObject` | [client.json](../examples/profiles/client.json) | [client](../schemas/tsubasa-client.schema.json) |
| Mihomo listener | `ServerObject` | [server.json](../examples/profiles/server.json) | [server](../schemas/tsubasa-server.schema.json) |
| Listener settings without name, type or bind address | `ServerSettings` | See `examples[0]` in the schema | [settings](../schemas/tsubasa-settings.schema.json) |

Replace the example password on both ends. Store configurations privately.
Debug output redacts the password. Serialization writes the real value.

1. Deserialize and call `validate()` before creating sockets. In addition
   to the schema, Rust checks durations, usable packet sizes, endpoint
   syntax and duplicate credentials.
2. Use `Proxy::key` or `ServerSettings::derive_users` once per configuration.
   A shared listener password identifies the empty user. Named passwords
   identify their corresponding users. All passwords must be distinct.
3. Pass the derived credentials and validated options into the
   [Tokio adapter](tokio.md). The host supplies DNS, socket policy,
   destination authorization, routing and idle flow cleanup.

## Compatibility

Field names follow [Mihomo Alpha](https://github.com/MetaCubeX/mihomo/commit/b461ca187cddd6420d7a36da48a974db03155c73).
Use one endpoint with a fixed port, native hybrid framing and automatic
sizing policy. The MTU ceiling is 2048 payload bytes. Durations accept a
single integer and unit. Set `udp` to `true` for datagrams. With `cc: true`,
datagrams share congestion-controlled stream packets. Otherwise the
adapter negotiates separate packets where available.

Each unsupported protocol field in the schema has a reason and an
unsatisfiable `not` constraint. Unknown options are errors. Generic host
options such as a dialer or routing mark are outside the profile.
The library exports the schemas as `CLIENT_SCHEMA`, `SERVER_SCHEMA` and
`SETTINGS_SCHEMA` for consumers to check against their copies.

## Updating the contract

Run in `nix develop .#interop`. Supply a clean Mihomo checkout at the
[reference pin](../interop/mihomo.rev) to check the Go struct tags.
Review changes in both directions before updating the pin.

```sh
python3 -B interop/profiles_schema.py --mihomo ../mihomo
cargo test --locked --features profiles --test profiles
```

After an intentional change to the generator and example objects, use
`--write` to regenerate the schemas. Recheck the typed objects and run
the interoperability suite before publishing consumer updates.

## Chimera consumers

The [Chimera guide](chimera.md) maps the proxy and listener settings into
the host configurations. Validate both checkouts with the
[consumer check](../interop/README.md#chimera-endpoints) when changing
the transport pin, a schema or an example.
