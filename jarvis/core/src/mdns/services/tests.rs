use super::*;
use crate::plugins::Manifest;
const IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 7);
const HOST: &str = "yajarvis.local";
const PANEL: &str = "YaJarvis._http._tcp.local";
const ADD: &str = "mdns.advertise";
const REMOVE: &str = "mdns.withdraw";

fn responder() -> Arc<MdnsResponder> {
    let dir = std::env::temp_dir().join(format!("mdns-svc-{}", crate::settings::rand_hex(6)));
    std::fs::create_dir_all(&dir).unwrap();
    let mdns = MdnsResponder::new(Store::open(dir.join("settings.json")).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
    mdns
}

fn register(mdns: &Arc<MdnsResponder>, id: &str) -> Arc<Registration> {
    mdns.registration(&Manifest {
        id: id.into(),
        kind: "rust".into(),
        api: 2,
        permissions: vec!["system.mdns".into()],
        ..Manifest::default()
    })
    .unwrap()
}

fn request() -> Value {
    json!({"service":"_demo._tcp","instance":"Test Room","port":7000,"txt":{"v":1,"ready":true}})
}

#[test]
fn registration_requires_rust_api2_and_separate_permission() {
    let mdns = responder();
    for (kind, api, perm) in [
        ("lua", 2, "system.mdns"),
        ("rust", 1, "system.mdns"),
        ("rust", 2, "network"),
    ] {
        assert!(
            mdns.registration(&Manifest {
                kind: kind.into(),
                api,
                permissions: vec![perm.into()],
                ..Manifest::default()
            })
            .is_none()
        );
    }
}

#[test]
fn validates_before_updating_and_reserves_panel_names() {
    let mdns = responder();
    let owner = register(&mdns, "one");
    let mut valid = request();
    valid["host"] = json!("YaJarvis.local.");
    let result = owner.call(ADD, &valid).unwrap();
    assert_eq!(
        result,
        json!({"ok":true,"service":"_demo._tcp","instance":"Test Room","port":7000})
    );
    for (key, value) in [
        ("service", json!("_bad")),
        ("service", json!("_bad._sctp")),
        ("service", json!("_Demo._tcp")),
        ("instance", json!("A.B")),
        ("instance", json!("")),
        ("instance", json!("x".repeat(64))),
        ("port", json!(0)),
        ("port", json!(65536)),
        ("port", json!(-1)),
        ("host", json!("other.local")),
        ("host", json!(false)),
        ("txt", json!({"raw":[]})),
        ("txt", json!({"k":null})),
        ("txt", json!({"bad=key":"v"})),
        ("txt", json!({"k":"x".repeat(254)})),
        ("txt", json!({"a":"v","A":"w"})),
        ("txt", json!({"a":"\0"})),
    ] {
        let mut bad = valid.clone();
        bad[key] = value;
        assert!(owner.call(ADD, &bad).is_err(), "{key}");
    }
    for name in ["yajarvis", "YaJarvis-Kitchen"] {
        assert!(
            owner
                .call(ADD, &json!({"instance":name,"service":"_http._tcp","port":8080}))
                .is_err()
        );
    }
    assert_eq!(mdns.service_count(), 1);
    assert_eq!(mdns.snapshot()[0].port, 7000);
    assert_eq!(encode_txt(&json!({"k":"x".repeat(253)})).unwrap().len(), 256);
    assert_eq!(encode_txt(&json!({})).unwrap(), [0]);
    for (count, len) in [(33, 1), (6, 200)] {
        let entries: serde_json::Map<_, _> = (0..count)
            .map(|i| (format!("k{i}"), json!("x".repeat(len))))
            .collect();
        assert!(encode_txt(&Value::Object(entries)).is_err());
    }
}

#[test]
fn ownership_survives_overlapping_processes_and_normalizes_both_methods() {
    let mdns = responder();
    let first = register(&mdns, "one");
    let next = register(&mdns, "one");
    let other = register(&mdns, "two");
    let mut req = request();
    req["instance"] = json!(" Test Room ");
    req["service"] = json!(" _demo._tcp ");
    first.call(ADD, &req).unwrap();
    req["instance"] = json!(" test room ");
    for p in [&other, &next] {
        assert!(p.call(ADD, &req).is_err());
        assert!(p.call(REMOVE, &req).is_err());
    }
    req["port"] = json!(7100);
    first.call(ADD, &req).unwrap();
    assert_eq!(mdns.service_count(), 1);
    assert_eq!(mdns.snapshot()[0].port, 7100);
    assert_eq!(first.call(REMOVE, &req).unwrap()["withdrawn"], true);
    assert_eq!(first.call(REMOVE, &req).unwrap()["withdrawn"], false);
    next.call(ADD, &req).unwrap();
    drop(first);
    assert_eq!(mdns.service_count(), 1);
    drop(next);
    assert_eq!(mdns.service_count(), 0);
}

#[test]
fn quotas_are_shared_by_plugin_id_and_updates_are_allowed_at_capacity() {
    let mdns = responder();
    let owners = [register(&mdns, "one"), register(&mdns, "two")];
    let mut req = request();
    for (i, p) in owners.iter().enumerate() {
        for j in 0..16 {
            req["instance"] = json!(format!("Demo{i}-{j}"));
            p.call(ADD, &req).unwrap();
        }
        assert!(register(&mdns, &p.owner).call(ADD, &request()).is_err());
    }
    req["port"] = json!(7100);
    owners[1].call(ADD, &req).unwrap();
    assert!(register(&mdns, "three").call(ADD, &request()).is_err());
    assert_eq!(mdns.service_count(), 32);
    drop(owners);
    assert_eq!(mdns.service_count(), 0);
}

fn query(mdns: &MdnsResponder, qname: &str, qtype: u16, legacy: bool) -> Vec<u8> {
    let q = DnsQuestion {
        qname: qname.to_ascii_lowercase(),
        qtype,
        qclass: CLASS_IN,
        unicast_requested: false,
    };
    build_response(
        123,
        legacy,
        &[q],
        HOST,
        PANEL,
        IP,
        8080,
        "test",
        "1",
        &mdns.snapshot(),
    )
    .unwrap()
    .packet
}

fn word(pkt: &[u8], pos: usize) -> u16 {
    u16::from_be_bytes([pkt[pos], pkt[pos + 1]])
}
fn check_records(pkt: &[u8], ttl: u32) -> Vec<u16> {
    assert!(pkt.len() <= MAX_MDNS_PACKET);
    let mut off = 12;
    for _ in 0..word(pkt, 4) {
        off = decode_name(pkt, off).unwrap().1 + 4;
    }
    let mut types = vec![];
    for _ in 0..word(pkt, 6) + word(pkt, 10) {
        off = decode_name(pkt, off).unwrap().1;
        types.push(word(pkt, off));
        assert_eq!(&pkt[off + 4..off + 8], &ttl.to_be_bytes());
        off += 10 + word(pkt, off + 8) as usize;
    }
    assert_eq!(off, pkt.len());
    types
}

#[test]
fn goodbye_never_expires_the_shared_host_and_rename_follows_panel() {
    let mdns = responder();
    let owner = register(&mdns, "one");
    owner.call(ADD, &request()).unwrap();
    let s = &mdns.snapshot()[0];
    let ann = s.announcement(HOST, IP, TTL_DEFAULT);
    assert_eq!(
        check_records(&ann, TTL_DEFAULT),
        [TYPE_A, TYPE_PTR, TYPE_SRV, TYPE_TXT]
    );
    let bye = s.announcement(HOST, IP, 0);
    assert_eq!(check_records(&bye, 0), [TYPE_PTR, TYPE_SRV, TYPE_TXT]);
    assert!(parse_a_answers(&bye).is_empty());
    let next = s.announcement("new.local", IP, TTL_DEFAULT);
    assert_eq!(parse_a_answers(&next), [("new.local".into(), IP)]);
}

#[test]
fn discovery_preserves_case_answers_and_legacy_questions() {
    let mdns = responder();
    let owner = register(&mdns, "one");
    let panel = query(&mdns, SERVICE_HTTP, TYPE_PTR, false);
    owner.call(ADD, &request()).unwrap();
    assert_eq!(query(&mdns, SERVICE_HTTP, TYPE_PTR, false), panel);
    let ptr = query(&mdns, "_demo._tcp.local", TYPE_PTR, false);
    assert_eq!((word(&ptr, 6), word(&ptr, 10)), (1, 3));
    assert_eq!(
        check_records(&ptr, TTL_DEFAULT),
        [TYPE_PTR, TYPE_A, TYPE_SRV, TYPE_TXT]
    );
    assert!(ptr.windows(9).any(|s| s == b"Test Room"));
    assert!(ptr.windows(7).any(|s| s == b"ready=1"));
    let srv = query(&mdns, "TEST ROOM._demo._tcp.local", TYPE_SRV, true);
    assert_eq!((word(&srv, 0), word(&srv, 4)), (123, 1));
    assert_eq!(check_records(&srv, TTL_LEGACY), [TYPE_SRV, TYPE_A]);
    assert!(srv.windows(9).any(|s| s == b"Test Room"));
    let txt = query(&mdns, "test room._demo._tcp.local", TYPE_TXT, false);
    assert_eq!(check_records(&txt, TTL_DEFAULT), [TYPE_TXT]);
}

#[test]
fn large_txt_cannot_hide_other_instances_or_duplicate_enumeration() {
    let mdns = responder();
    let owner = register(&mdns, "one");
    let mut req = request();
    let txt: serde_json::Map<_, _> = (0..5)
        .map(|i| (format!("k{i}"), json!("x".repeat(235))))
        .collect();
    req["txt"] = Value::Object(txt);
    for i in 0..8 {
        req["instance"] = json!(format!("Room-{i}"));
        owner.call(ADD, &req).unwrap();
    }
    let ptr = query(&mdns, "_demo._tcp.local", TYPE_PTR, false);
    assert_eq!(word(&ptr, 6), 8);
    assert_ne!(word(&ptr, 2) & 0x0200, 0);
    assert_eq!(
        check_records(&ptr, TTL_DEFAULT)
            .iter()
            .filter(|&&t| t == TYPE_PTR)
            .count(),
        8
    );
    assert_eq!(word(&query(&mdns, SERVICE_ENUM, TYPE_PTR, false), 6), 2);
    let txt = query(&mdns, "room-0._demo._tcp.local", TYPE_TXT, false);
    assert_eq!(check_records(&txt, TTL_DEFAULT), [TYPE_TXT]);
    req["instance"] = json!("I".repeat(63));
    req["service"] = json!(format!("_{}._tcp", "s".repeat(32)));
    owner.call(ADD, &req).unwrap();
    let packet = mdns
        .snapshot()
        .last()
        .unwrap()
        .announcement(HOST, IP, TTL_DEFAULT);
    assert_ne!(word(&packet, 2) & 0x0200, 0);
    assert_eq!(check_records(&packet, TTL_DEFAULT), [TYPE_A, TYPE_PTR, TYPE_SRV]);
}
