use super::*;
use serde_json::json;
use uuid::Uuid;

pub(super) fn options() -> Options {
    Options {
        endpoint: "http://127.0.0.1:0".into(),
        storage_directory: Some(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target")
                .join(Uuid::new_v4().to_string()),
        ),
        ttl: Some(json!({"days":7})),
        flush_interval: Duration::from_secs(600),
        ..Default::default()
    }
}
fn props(v: Value) -> Properties {
    v.as_object().unwrap().clone()
}
#[test]
fn automatic_and_merged_limit() {
    let c = Client::new("k", options()).unwrap();
    c.track("ok", Properties::new(), None);
    c.track(
        "overflow",
        (0..255).map(|i| (i.to_string(), json!(i))).collect(),
        None,
    );
    let s = c.shared().state.lock().unwrap();
    let events = s.queue.pending.clone();
    drop(s);
    assert_eq!(events.len(), 1);
    let p = &events[0].props;
    assert_eq!(p["$platform"], std::env::consts::OS);
    assert_eq!(p["$os"], std::env::consts::OS);
    assert!(!p.contains_key("$app_version"));
    assert!(p["$session_id"].is_string());
}
fn snapshot(c: &Client) -> (Vec<Event>, Vec<Value>) {
    let s = c.shared().state.lock().unwrap();
    (
        s.queue.pending.iter().cloned().collect(),
        s.trail.iter().cloned().collect(),
    )
}
#[test]
fn identity_updates_reset_and_lifetimes() {
    let mut o = options();
    o.app_version = Some("4.2".into());
    let c = Client::new("k", o).unwrap();
    let anon = c.distinct_id();
    assert_eq!(Uuid::parse_str(&anon).unwrap().get_version_num(), 4);
    c.register(props(
        json!({"x":1,"$session_id":"super","$platform":"super"}),
    ));
    c.track("first", Properties::new(), Some(json!({"days":12})));
    c.identify("");
    c.identify("u");
    c.identify("u");
    let p = json!({"points":1});
    c.set_user_properties(props(p.clone()));
    c.set_once(props(p.clone()));
    c.increment("points", None);
    c.track("$custom", Properties::new(), Some(json!({"days":1})));
    c.track(
        "last",
        props(json!({"x":2,"$session_id":"caller"})),
        Some(json!({"days":2})),
    );
    let (e, t) = snapshot(&c);
    assert_eq!(e.len(), 7);
    assert_eq!(e[0].distinct_id, anon);
    assert_eq!(e[0].props["$app_version"], "4.2");
    assert_eq!(e[0].props["$platform"], std::env::consts::OS);
    assert_ne!(e[0].props["$session_id"], "super");
    assert_eq!(e[1].props["$session_id"], e[0].props["$session_id"]);
    assert_eq!(e[1].props["$anon_distinct_id"], anon);
    assert_eq!(e[1].distinct_id, "u");
    assert_eq!(e[1].props["x"], 1);
    for (event, key) in e[2..5].iter().zip(["$set", "$set_once", "$add"]) {
        assert_eq!(event.event, key);
        assert_eq!(event.props[key], p);
    }
    assert!(e[..6].iter().all(|x| x.ttl_days == Some(7)));
    assert_eq!(e[6].ttl_days, Some(2));
    assert_eq!(e[6].props["x"], 2);
    assert_eq!(e[6].props["$session_id"], "caller");
    assert_eq!(t.len(), e.len());
    assert_eq!(t[1]["message"], "$identify");
    for (crumb, event) in t.iter().zip(&e) {
        assert_eq!(crumb["message"], event.event);
    }
    c.reset();
    assert!(snapshot(&c).1.is_empty());
    c.track("fresh", Properties::new(), None);
    let fresh = &snapshot(&c).0[7];
    assert_ne!(fresh.distinct_id, anon);
    assert_ne!(fresh.props["$session_id"], e[0].props["$session_id"]);
    assert!(!fresh.props.contains_key("x"));
}
#[test]
fn consent_and_restart() {
    let mut o = options();
    let c = Client::new("k", o.clone()).unwrap();
    let anon = c.distinct_id();
    c.identify("u");
    c.register(props(json!({"x":1})));
    c.opt_in();
    assert!(snapshot(&c).1.is_empty());
    c.track("old", Properties::new(), None);
    let session = snapshot(&c).0[1].props["$session_id"].clone();
    c.opt_out();
    assert_eq!(snapshot(&c).0.len(), 0);
    assert!(snapshot(&c).1.is_empty());
    drop(c);
    let c = Client::new("k", o.clone()).unwrap();
    assert!(c.has_opted_out());
    c.identify("hidden");
    c.register(props(json!({"x":2})));
    c.track("", Properties::new(), None);
    c.increment("x", None);
    c.opt_in();
    assert_eq!(c.distinct_id(), "u");
    assert!(snapshot(&c).0.is_empty());
    drop(c);
    o.opt_out_by_default = true;
    let c = Client::new("k", o).unwrap();
    assert!(!c.has_opted_out());
    c.identify("v");
    let e = &snapshot(&c).0[0];
    assert_eq!(e.props["$anon_distinct_id"], anon);
    assert_eq!(e.props["x"], 1);
    assert_ne!(e.props["$session_id"], session);
    c.opt_out();
    c.reset();
    assert_ne!(c.distinct_id(), "v");
    assert!(c.has_opted_out());
}
#[test]
fn idle_boundary_and_locale() {
    let mut s = Session::new(0);
    let id = s.id.clone();
    s.touch(1800000);
    assert_eq!(s.id, id);
    s.touch(3600001);
    assert_ne!(s.id, id);
    assert_eq!(super::auto::locale("en_US.UTF-8").as_deref(), Some("en-US"));
    assert!(super::auto::locale("C.UTF-8").is_none());
}

#[test]
fn warnings_and_bounded_trail() {
    let mut o = options();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    o.logger = Arc::new(move |s| sink.lock().unwrap().push(s.to_owned()));
    o.flush_at = 500;
    let c = Client::new("k", o).unwrap();
    c.identify("");
    c.increment("x", Some(f64::NAN));
    c.opt_out();
    c.identify("");
    c.track("", Properties::new(), Some(json!(0)));
    c.opt_in();
    let warnings = lines.lock().unwrap().clone();
    assert_eq!(warnings.len(), 2);
    assert!(warnings.iter().all(|w| w.starts_with("duckpanel: ")));
    for i in 0..100 {
        c.track(&i.to_string(), Properties::new(), None);
    }
    c.track("large", props(json!({"text":"a".repeat(2048)})), None);
    let (_, trail) = snapshot(&c);
    assert_eq!(trail.len(), 100);
    assert_eq!(trail[0]["message"], "1");
    assert!(trail[99].get("data").is_none());
    c.opt_out();
}

#[cfg(target_os = "macos")]
#[test]
fn host_bundle_version() {
    let root = options().storage_directory.unwrap();
    let mac = root.join("Example.app/Contents/MacOS");
    std::fs::create_dir_all(&mac).unwrap();
    std::fs::write(mac.parent().unwrap().join("Info.plist"),r#"<plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>5.6.7</string></dict></plist>"#).unwrap();
    assert_eq!(
        auto::version_for_executable(&mac.join("example")).as_deref(),
        Some("5.6.7")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn manual_error_saved_before_return() {
    let c = Client::new("k", options()).unwrap();
    c.track("step", props(json!({"index":2})), None);
    c.identify("user");
    c.capture_error(
        &std::io::Error::other("failure"),
        props(json!({"nested":[[[[1]]]]})),
    );
    let q = c
        .shared()
        .store
        .as_ref()
        .unwrap()
        .load(&|m| panic!("{m}"))
        .unwrap();
    let e = q.pending.back().unwrap();
    assert_eq!(e.event, "$error");
    let p = &e.props;
    assert_eq!(p["$handled"], true);
    assert_eq!(p["$fatal"], false);
    assert_eq!(p["$frames"], json!([]));
    assert_eq!(p["$environment"], "production");
    assert_eq!(p["$error_message"], "failure");
    assert_eq!(p["$context"]["nested"][0][0][0][0], 1);
    assert_eq!(p["$trail"][0]["data"]["index"], 2);
    assert!(p["$trail"][0]["t"].is_i64());
    assert_eq!(p["$trail"][1]["message"], "$identify");
    assert_eq!(snapshot(&c).1.last().unwrap()["message"], "$error");
}

#[test]
fn manual_error_hook_before_limit() {
    let c = Client::new(
        "k",
        Options {
            endpoint: "http://127.0.0.1:0".into(),
            capture_errors: true,
            release: Some("1+2".into()),
            environment: Some("development".into()),
            before_send: Some(Arc::new(|mut r| {
                assert_eq!(r["$mechanism"], "exception");
                assert_eq!(r["$screen_name"], "Cart");
                if r["$context"]["drop"] == true {
                    return None;
                }
                r.insert("$error_message".into(), json!("edited"));
                Some(r)
            })),
            ..options()
        },
    )
    .unwrap();
    c.track("step", Properties::new(), None);
    c.screen("Cart");
    for i in 0..12 {
        c.capture_error(
            &std::io::Error::other(i.to_string()),
            props(json!({"drop":i<6})),
        );
    }
    let events = snapshot(&c).0;
    assert_eq!(events.len(), 6);
    for e in &events[1..] {
        assert_eq!(e.props["$mechanism"], "exception");
        assert_eq!(e.props["$error_message"], "edited");
        assert_eq!(e.props["$environment"], "development");
        assert_eq!(e.props["$release"], "1+2");
    }
}

#[test]
fn manual_error_budget() {
    let c = Client::new("k", options()).unwrap();
    c.register(
        (0..9)
            .map(|i| (format!("large{i}"), json!("x".repeat(8000))))
            .collect(),
    );
    c.capture_error(
        &std::io::Error::other("界".repeat(3000)),
        props(json!({"x":"😀".repeat(16385)})),
    );
    let p = &snapshot(&c).0[0].props;
    assert_eq!(p["$error_message"], "界".repeat(2730));
    assert!(!p.contains_key("large0") && !p.contains_key("$context"));
    assert!(serde_json::to_vec(p).unwrap().len() <= 65536);
}

#[test]
fn manual_error_hook_sees_capped_release_and_respects_consent() {
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let log = warnings.clone();
    let c = Client::new(
        "k",
        Options {
            endpoint: "http://127.0.0.1:0".into(),
            release: Some("界".repeat(500)),
            logger: Arc::new(move |s| log.lock().unwrap().push(s.to_owned())),
            before_send: Some(Arc::new(|r| {
                if r["$release"] != "界".repeat(341) {
                    return None;
                }
                panic!("hook failed")
            })),
            ..options()
        },
    )
    .unwrap();
    c.opt_out();
    c.capture_error(&std::io::Error::other("ignored"), Properties::new());
    assert!(warnings.lock().unwrap().is_empty());
    c.opt_in();
    c.capture_error(&std::io::Error::other("failure"), Properties::new());
    assert_eq!(warnings.lock().unwrap().len(), 1);
    assert!(snapshot(&c).0.is_empty());
}

#[test]
fn named_frames_in_order() {
    let c = Client::new("k", options()).unwrap();
    c.capture_error_with(
        "RangeError",
        "bad",
        vec![
            StackFrame::new(Some("load".into()), None, None, None, true),
            StackFrame::new(None, Some("lib".into()), Some(2), Some(0), false),
        ],
        Properties::new(),
    );
    let p = &snapshot(&c).0[0].props;
    assert_eq!(p["$mechanism"], "exception");
    assert_eq!(p["$error_type"], "RangeError");
    assert_eq!(
        p["$frames"],
        json!([{"function":"load","in_app":true},{"file":"lib","line":2,"column":0,"in_app":false}])
    );
}
#[test]
fn named_frames_limiter() {
    let c = Client::new("k", options()).unwrap();
    for i in 0..7 {
        c.capture_error_with(
            "TypeError",
            "bad",
            vec![
                StackFrame::new(None, Some("lib".into()), Some(i), None, false),
                StackFrame::new(
                    None,
                    Some("app".into()),
                    Some(if i == 6 { 2 } else { 1 }),
                    None,
                    true,
                ),
            ],
            Properties::new(),
        );
    }
    let events = snapshot(&c).0;
    assert_eq!(events.len(), 6);
    assert_eq!(events[5].props["$frames"][1]["line"], 2);
}
#[test]
fn named_frames_budget() {
    let c = Client::new("k", options()).unwrap();
    c.capture_error_with(
        "Error",
        "bad",
        vec![StackFrame::new(None, Some("界".repeat(500)), None, None, true); 110],
        Properties::new(),
    );
    let p = &snapshot(&c).0[0].props;
    assert!(serde_json::to_vec(p).unwrap().len() <= 65536);
    assert!((1..100).contains(&p["$frames"].as_array().unwrap().len()));
    assert_eq!(p["$frames"][0]["file"].as_str().unwrap().len(), 1023);
}

#[test]
fn runtime_frames() {
    for (trace, site_column, expected) in [
        ("at /app/src/main.rs:12:5", 9, Some(4)),
        ("at /app/src/main.rs:12", 9, None),
        ("at /app/src/main.rs:12:0", 9, None),
        ("no symbols", 9, Some(8)),
        ("", 0, None),
    ] {
        let frames = errors::parse_frames(trace, "main.rs", 12, site_column);
        assert_eq!(frames[0]["line"], 12);
        assert_eq!(frames[0].get("column").cloned(), expected.map(Value::from));
    }
}

#[test]
fn runtime_exit_and_panic() {
    use std::fs;
    const CHILD: &str = "DUCKPANEL_RUNTIME_DIR";
    #[rustfmt::skip]
    fn fail() {
        let _ = "界"; panic!("{}", line!());
    }
    if let Some(dir) = std::env::var_os(CHILD) {
        let dir = PathBuf::from(dir);
        let trace = dir.join("trace");
        std::panic::set_hook(Box::new(move |info| {
            let loc = info.location().unwrap();
            let data = (
                loc.file(),
                loc.line(),
                loc.column(),
                std::backtrace::Backtrace::force_capture().to_string(),
            );
            fs::write(&trace, serde_json::to_vec(&data).unwrap()).unwrap();
        }));
        let client = init(
            "key",
            Options {
                storage_directory: Some(dir),
                capture_errors: true,
                ..options()
            },
        )
        .unwrap();
        if std::env::var_os("DUCKPANEL_REQUEST_EXIT").is_some() {
            std::process::exit(0);
        }
        client.screen("Checkout");
        assert!(std::panic::catch_unwind(fail).is_err());
        return;
    }
    for exit in [true, false] {
        let dir = options().storage_directory.unwrap();
        fs::create_dir_all(&dir).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.arg("runtime_exit_and_panic").env(CHILD, &dir);
        child.env_remove("DUCKPANEL_REQUEST_EXIT");
        if exit {
            child.env("DUCKPANEL_REQUEST_EXIT", "1");
        }
        assert!(child.status().unwrap().success());
        let queue = crate::storage::Store::open(Some(dir.clone()), "key")
            .unwrap()
            .load(&|s| panic!("{s}"))
            .unwrap();
        if exit {
            assert!(queue.pending.is_empty());
            assert!(!dir.join("trace").exists());
        } else {
            let (file, line, column, trace): (String, u32, u32, String) =
                serde_json::from_slice(&fs::read(dir.join("trace")).unwrap()).unwrap();
            let p = &queue.pending[0].props;
            assert_eq!(p["$mechanism"], "exception");
            assert_eq!(p["$screen_name"], "Checkout");
            let top = &p["$frames"][0];
            assert_eq!(top, &errors::parse_frames(&trace, &file, line, column)[0]);
            assert_eq!(p["$error_message"], line.to_string());
            let source = include_str!("identity_tests.rs")
                .lines()
                .nth(line as usize - 1)
                .unwrap();
            assert!(source.contains("界"));
            assert_eq!(top["line"], line);
            assert!(top["column"].as_u64().unwrap() < source.len() as u64);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}

fn report(c: &Client) -> Properties {
    c.capture_error(&std::io::Error::other("bad"), Properties::new());
    snapshot(c).0.pop().unwrap().props
}

#[test]
fn screen_reports_and_crumbs() {
    let c = Client::new("k", options()).unwrap();
    assert!(!report(&c).contains_key("$screen_name"));
    c.track("step", Properties::new(), None);
    for name in [
        "Order 8841".to_owned(),
        crate::route_name("/orders/8841?tab=2"),
    ] {
        c.screen(&name);
        let p = report(&c);
        assert_eq!(p["$screen_name"], name);
        let trail = p["$trail"].as_array().unwrap();
        assert_eq!(trail[0]["kind"], "event");
        let crumb = trail.last().unwrap();
        assert!(crumb["t"].is_i64());
        assert_eq!(
            crumb,
            &json!({"t":crumb["t"],"kind":"screen","message":name})
        );
    }
}

#[test]
fn screen_limits() {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let mut o = options();
    o.logger = Arc::new(move |s| sink.lock().unwrap().push(s.to_owned()));
    let c = Client::new("k", o).unwrap();
    c.screen(&"x".repeat(300));
    assert_eq!(report(&c)["$screen_name"], "x".repeat(200));
    assert_eq!(lines.lock().unwrap().len(), 1);
    let ducks = "🦆".repeat(200);
    c.screen(&ducks);
    assert_eq!(report(&c)["$screen_name"], ducks);
    assert_eq!(lines.lock().unwrap().len(), 1);
    c.screen("");
    assert_eq!(report(&c)["$screen_name"], ducks);
    assert_eq!(lines.lock().unwrap().len(), 2);
}

#[test]
fn screen_survives_identity_and_consent_changes() {
    let c = Client::new("k", options()).unwrap();
    c.screen("Cart");
    c.reset();
    assert_eq!(report(&c)["$screen_name"], "Cart");
    c.opt_out();
    c.opt_in();
    assert_eq!(report(&c)["$screen_name"], "Cart");
    c.opt_out();
    c.screen("Orders");
    assert!(snapshot(&c).1.is_empty());
    c.opt_in();
    assert_eq!(report(&c)["$screen_name"], "Orders");
}

#[test]
fn groups_follow_identity_and_consent() {
    let mut o = options();
    o.capture_errors = true;
    let c = Client::new("k", o.clone()).unwrap();
    c.track("before", Properties::new(), None);
    c.group("company", Some("acme"), Some(props(json!({"plan":"pro"}))));
    c.group("team", Some("t1"), None);
    c.track("both", Properties::new(), None);
    let events = snapshot(&c).0;
    assert_eq!(events.len(), 3);
    assert!(!events[0].props.contains_key("$groups"));
    assert_eq!(events[1].event, "$group_set");
    let p = &events[1].props;
    assert_eq!(p["$group_type"], "company");
    assert_eq!(p["$group_id"], "acme");
    assert_eq!(p["$set"], json!({"plan":"pro"}));
    assert_eq!(p["$groups"], json!({"company":"acme"}));
    assert_eq!(
        events[2].props["$groups"],
        json!({"company":"acme","team":"t1"})
    );
    c.group("team", None, None);
    drop(c);
    let c = Client::new("k", o).unwrap();
    c.opt_out();
    c.group("company", Some("other"), Some(Properties::new()));
    c.opt_in();
    c.capture_error(&std::io::Error::other("bad"), Properties::new());
    c.reset();
    c.track("after", Properties::new(), None);
    let events = snapshot(&c).0;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].props["$groups"], json!({"company":"acme"}));
    assert!(!events[1].props.contains_key("$groups"));
}

#[test]
fn groups_validate_before_mutation() {
    let mut o = options();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    o.logger = Arc::new(move |s| sink.lock().unwrap().push(s.to_owned()));
    let c = Client::new("k", o).unwrap();
    for kind in ["a", "b", "c", "d", "e"] {
        c.group(kind, Some("1"), None);
    }
    let long = "界".repeat(255);
    c.group("a", Some(&long), None);
    for kind in ["Company", &"x".repeat(41), "sixth"] {
        c.group(kind, Some("x"), Some(Properties::new()));
    }
    for id in [json!(""), json!("界".repeat(256)), json!(1)] {
        c.group_value("a", &id, Some(&json!({})));
    }
    for p in [
        json!([]),
        json!({"x":"a".repeat(8193)}),
        json!({"x":[[[[1]]]]}),
        json!({"x":"a".repeat(8190)}),
    ] {
        c.group_value("a", &json!("x"), Some(&p));
    }
    assert_eq!(lines.lock().unwrap().len(), 10);
    let saved = serde_json::to_value(&c.shared().state.lock().unwrap().queue).unwrap();
    assert_eq!(saved["dropped"], 0);
    c.track(
        "full",
        (0..255).map(|i| (i.to_string(), json!(i))).collect(),
        None,
    );
    c.track("ok", Properties::new(), None);
    let events = snapshot(&c).0;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].props["$groups"],
        json!({"a":long,"b":"1","c":"1","d":"1","e":"1"})
    );
}

#[test]
fn opted_out_reserved_groups_are_silent() {
    let mut o = options();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    o.logger = Arc::new(move |s| sink.lock().unwrap().push(s.to_owned()));
    let c = Client::new("k", o).unwrap();
    c.opt_out();
    let p = props(json!({"$groups":{"team":"fake"}}));
    c.register(p.clone());
    c.track("ignored", p, None);
    assert!(snapshot(&c).0.is_empty());
    let warnings = lines.lock().unwrap().clone();
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn live_error_groups_ignore_hook_values() {
    let mut o = options();
    o.capture_errors = true;
    o.before_send = Some(Arc::new(|mut report| {
        report.insert("$groups".into(), json!({"team":"fake"}));
        Some(report)
    }));
    let c = Client::new("k", o).unwrap();
    c.capture_error(&std::io::Error::other("first"), Properties::new());
    c.group("company", Some("acme"), None);
    c.capture_error(&std::io::Error::other("second"), Properties::new());
    let events = snapshot(&c).0;
    assert!(!events[0].props.contains_key("$groups"));
    assert_eq!(events[1].props["$groups"], json!({"company":"acme"}));
}
