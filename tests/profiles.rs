#![cfg(feature = "profiles")]
use serde_json::{Value, json};
use std::time::Duration;
use tsubasa_wire_research::{profiles::*, transport::Datagrams};

fn client() -> Value {
    serde_json::from_str(include_str!("../examples/profiles/client.json")).unwrap()
}
fn server() -> Value {
    serde_json::from_str(include_str!("../examples/profiles/server.json")).unwrap()
}
fn schema(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}

#[test]
fn sample_objects_round_trip_without_leaking_debug_credentials() {
    let c = client();
    let profile: ClientObject = serde_json::from_value(c.clone()).unwrap();
    assert_eq!(serde_json::to_value(&profile).unwrap(), c);
    assert_eq!(schema(CLIENT_SCHEMA)["examples"][0], c);
    assert!(!format!("{profile:?}").contains(c["password"].as_str().unwrap()));
    let ClientObject::Tsubasa(proxy) = profile;
    let cfg = proxy.validate().unwrap();
    assert_eq!(cfg.paths, 1);
    assert_eq!(cfg.link.datagrams, Datagrams::Packet);
    let s = server();
    let listener: ServerObject = serde_json::from_value(s.clone()).unwrap();
    assert_eq!(serde_json::to_value(&listener).unwrap(), s);
    assert_eq!(schema(SERVER_SCHEMA)["examples"][0], s);
    assert!(!format!("{listener:?}").contains(s["users"]["local"].as_str().unwrap()));
    let ServerObject::Tsubasa(v) = listener;
    assert_eq!(v.validate().unwrap().idle, Duration::from_secs(120));
    assert_eq!(
        schema(SETTINGS_SCHEMA)["examples"][0],
        serde_json::to_value(v.settings).unwrap()
    );
}

#[test]
fn unsupported_mihomo_fields_and_unknown_options_are_errors() {
    for (schema, base, server) in [
        (CLIENT_SCHEMA, client(), false),
        (SERVER_SCHEMA, server(), true),
    ] {
        let contract: Value = serde_json::from_str(schema).unwrap();
        let mut options = contract["properties"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, v)| v.get("not").is_some())
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>();
        assert!(options.len() > 10);
        options.push("arbitrary-future-option");
        for field in options {
            let mut data = base.clone();
            data[field] = json!(false);
            if server {
                assert!(
                    serde_json::from_value::<ServerObject>(data).is_err(),
                    "{field}"
                );
            } else {
                assert!(
                    serde_json::from_value::<ClientObject>(data).is_err(),
                    "{field}"
                );
            }
        }
    }
}
#[test]
fn defaults_units_and_server_validation() {
    let mut p: Proxy =
        serde_json::from_value(json!({"name":"n","server":"::1","port":1,"password":"x"})).unwrap();
    let cfg = p.validate().unwrap();
    assert_eq!(cfg.link.datagrams, Datagrams::Disabled);
    assert_eq!(cfg.keepalive, Duration::from_secs(15));
    p.keepalive = "0".into();
    p.window = "421-564".into();
    p.udp = true;
    p.cc = true;
    let cfg = p.validate().unwrap();
    assert_eq!(cfg.keepalive, Duration::ZERO);
    assert_eq!(cfg.link.datagrams, Datagrams::Inline);
    assert_eq!((cfg.link.sizes.low, cfg.link.sizes.high), (393, 536));
    for invalid in ["-1s", "0.1s", "25h", "1ns", "18446744073709551615m", "10"] {
        p.keepalive = invalid.into();
        assert!(p.validate().is_err());
    }
    p.keepalive = "20ms".into();
    for invalid in ["900-200", "28-1500", "bad", "200-99999"] {
        p.window = invalid.into();
        assert!(p.validate().is_err());
    }
    for invalid in [
        json!({}),
        json!({"password":"a","users":{"b":"a"}}),
        json!({"users":{"":"a"}}),
        json!({"password":"","idle":"1s"}),
        json!({"password":"x","idle":"0s"}),
        json!({"password":"x","mtu":2049}),
    ] {
        let s: ServerSettings = serde_json::from_value(invalid).unwrap();
        assert!(s.validate().is_err());
    }
}
