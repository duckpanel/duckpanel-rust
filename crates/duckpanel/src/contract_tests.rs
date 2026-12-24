use crate::{
    ttl::Ttl,
    validation::{validate_event, validate_track},
    wire::{Event, batch},
};
use serde_json::{Map, Value, json};
use std::{fs, process::Command};

fn fixture(name: &str) -> String {
    if let Ok(root) = std::env::var("DUCKPANEL_CONTRACT") {
        return format!("{root}/fixtures/{name}");
    }
    let tag = include_str!("../../../CONTRACT_VERSION").trim();
    format!("../../.cache/sdk-contract-{tag}/fixtures/{name}")
}

#[test]
fn requests() {
    let mut count = 0;
    for file in fs::read_dir(fixture("requests")).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_some_and(|s| s == "json") {
            let mut expected: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            expected
                .as_object_mut()
                .unwrap()
                .retain(|key, _| !key.starts_with('_'));
            expected["sdk"]["name"] = json!("rust");
            expected["sdk"]["version"] = json!(env!("CARGO_PKG_VERSION"));
            let events: Vec<Event> = serde_json::from_value(expected["events"].clone()).unwrap();
            let bytes = batch(
                expected["batch_id"].as_str().unwrap(),
                &events,
                expected["sdk"]["dropped"].as_u64().unwrap_or_default(),
                crate::SDK_NAME,
            )
            .unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
            count += 1;
        }
    }
    assert!(count >= 6);
}

#[test]
fn track_limits() {
    let mut props = Map::new();
    assert_eq!(
        validate_track("$error", &props),
        Err("duckpanel: $error is the SDK's own report name, ignored")
    );
    for name in [
        "$timing",
        "$app_start",
        "$screen_load",
        "$web_vitals",
        "$hang",
        "$frame_stats",
        "$network_stats",
    ] {
        assert_eq!(
            validate_track(name, &props).unwrap_err(),
            format!("duckpanel: {name} is the SDK's own event name, ignored")
        );
    }
    assert!(
        validate_event(
            "$timing",
            &Map::from_iter([
                ("$name".into(), json!("load")),
                ("$duration_ms".into(), json!(1))
            ])
        )
        .is_ok()
    );
    for name in ["".to_string(), "🦆".repeat(256)] {
        assert!(
            validate_track(&name, &props)
                .unwrap_err()
                .starts_with("duckpanel: ")
        );
    }
    for i in 0..255 {
        props.insert(i.to_string(), json!(null));
    }
    assert!(validate_track(&"🦆".repeat(255), &props).is_ok());
    props.insert("$platform".into(), json!("linux"));
    assert!(validate_track("open", &props).is_err());
    props.clear();
    for (v, ok) in [
        (json!("é".repeat(4095)), true),
        (json!("é".repeat(4095) + "x"), false),
        (json!([{"a":[1]}]), true),
        (json!([{"a":[{}]}]), false),
    ] {
        props.insert("p".into(), v);
        assert_eq!(validate_track("open", &props).is_ok(), ok);
    }
}

#[test]
fn nonfinite_values_on_wire() {
    let event = Event {
        log_id: None,
        event: "open".into(),
        time: 0,
        distinct_id: "id".into(),
        props: Map::from_iter([(
            "values".into(),
            json!([f64::NAN, f64::INFINITY, f64::NEG_INFINITY]),
        )]),
        ttl_days: None,
    };
    let bytes = batch(
        "258f21cc-0567-4886-94de-cfd65a750e92",
        &[event],
        0,
        crate::SDK_NAME,
    )
    .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body["events"][0]["props"]["values"],
        json!([null, null, null])
    );
}

#[test]
fn fixed_utc_cases() {
    let cases: Vec<Value> =
        serde_json::from_slice(&fs::read(fixture("ttl-cases.json")).unwrap()).unwrap();
    assert_eq!(cases.len(), 8);
    for c in cases {
        let time = c["time_ms"].as_i64().unwrap();
        let t = Ttl::parse(&c["ttl"]).unwrap();
        assert_eq!(json!(t.days_at(time)), c["days"]);
        assert_eq!(
            Ttl::validate(&c["ttl"], time).is_ok(),
            c["init_valid"].as_bool().unwrap_or(true)
        );
        assert_eq!(
            json!(t.event_days(time)),
            c.get("event_days").unwrap_or(&c["days"]).clone()
        );
    }
    // Jan 28 UTC, already Jan 29 in Auckland.
    assert_eq!(
        Ttl::parse(&json!({"months":1}))
            .unwrap()
            .days_at(1769558400000 + 72000000),
        31
    );
}

#[test]
fn auckland() {
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "contract_tests::fixed_utc_cases"])
        .env("TZ", "Pacific/Auckland")
        .output()
        .unwrap();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{result:?}"
    );
}

#[test]
fn lifetime_validation() {
    for v in [
        json!(null),
        json!(1),
        json!([]),
        json!({}),
        json!({"days":1,"hours":0}),
        json!({"days":-1}),
        json!({"days":1.2}),
        json!({"days":"1"}),
        json!({"days":f64::NAN}),
        json!({"weeks":0}),
        json!({"days":3651}),
        json!({"months":u64::MAX}),
    ] {
        assert_eq!(
            Ttl::validate(&v, 0).unwrap_err(),
            "duckpanel: ttl must be { months, weeks, days } in whole numbers, adding up to 1 to 3650 days; ignored"
        );
    }
    for days in [1.0, 3650.0] {
        assert!(Ttl::validate(&json!({"days":days}), 0).is_ok());
    }
}

#[test]
fn endpoint_naming_cases() {
    let cases: Value =
        serde_json::from_slice(&fs::read(fixture("naming-cases.json")).unwrap()).unwrap();
    for case in cases["endpoints"].as_array().unwrap() {
        let url = case["url"].as_str().unwrap();
        assert_eq!(
            crate::endpoint_name(url).as_deref(),
            case["name"].as_str(),
            "{url}"
        );
    }
}
