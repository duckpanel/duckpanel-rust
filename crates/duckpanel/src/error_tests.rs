use super::*;
#[test]
fn sliding_repeats() {
    let mut l = Limiter::default();
    for t in 0..5 {
        assert_eq!(l.admit("a".into(), t), Some(0));
    }
    for t in [500, 59999] {
        assert_eq!(l.admit("a".into(), t), None);
    }
    assert_eq!(l.admit("a".into(), 60000), Some(2));
    assert_eq!(l.admit("a".into(), 60000), None);
    assert_eq!(l.admit("a".into(), 60001), Some(1));
}
#[test]
fn evicts_stale_then_least_recent() {
    let mut l = Limiter::default();
    for t in 0..1000 {
        l.admit(t.to_string(), t);
    }
    l.admit("0".into(), 1001);
    assert_eq!(l.admit("new".into(), 1002), Some(0));
    assert_eq!(l.keys.len(), 1000);
    assert!(!l.keys.contains_key("1"));
    l.admit("next".into(), 61000);
    assert_eq!(l.keys.len(), 3);
}
#[test]
fn exact_budget() {
    let mut p = Properties::new();
    p.insert("$context".into(), json!({"x":""}));
    let remaining = 65536 - size(&p);
    p.insert(
        "$context".into(),
        json!({"x":"😀".repeat(remaining/4)+&"a".repeat(remaining%4)}),
    );
    trim(&mut p);
    assert_eq!(size(&p), 65536);
    p.insert("extra".into(), json!("界"));
    trim(&mut p);
    assert!(!p.contains_key("$context"));
}

#[cfg(not(duckpanel_native))]
#[test]
fn native_crashes_unavailable_warns() {
    let server = crate::delivery_tests::Server::new();
    let warnings = Arc::new(std::sync::Mutex::new(Vec::new()));
    let w = warnings.clone();
    let _client = Client::new(
        "a&b",
        Options {
            native_crashes: Some(true),
            logger: Arc::new(move |m| w.lock().unwrap().push(m.to_owned())),
            ..server.options.clone()
        },
    )
    .unwrap();
    assert_eq!(
        *warnings.lock().unwrap(),
        ["duckpanel: native crash capture is not available on this platform"]
    );
}
