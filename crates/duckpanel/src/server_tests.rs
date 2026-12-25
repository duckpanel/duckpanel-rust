use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
#[test]
fn scoped_requests_and_limits() {
    let warnings = Arc::new(AtomicUsize::new(0));
    let w = warnings.clone();
    let client = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            shutdown_timeout_ms: 0,
            default_props: Properties::from_iter([("base".into(), 1.into())]),
            logger: Arc::new(move |_| {
                w.fetch_add(1, Ordering::Relaxed);
            }),
            ..Default::default()
        },
    )
    .unwrap();
    for id in [Value::Null, "".into(), 3.into()] {
        client.track(id, "bad", Properties::new(), Default::default());
    }
    thread::scope(|s| {
        for id in ["a", "b"] {
            let ctx = client.context(id, Properties::from_iter([("request".into(), id.into())]));
            s.spawn(move || {
                ctx.track(
                    "ok",
                    Properties::new(),
                    TrackOptions {
                        time: Some(123),
                        ..Default::default()
                    },
                )
            });
        }
    });
    client.track(
        "a",
        "overflow",
        (0..253).map(|i| (i.to_string(), 1.into())).collect(),
        Default::default(),
    );
    assert_eq!(warnings.load(Ordering::Relaxed), 4);
    client.track("a", "$timing", Properties::new(), Default::default());
    assert_eq!(warnings.load(Ordering::Relaxed), 5);
    let state = client.shared().state.lock().unwrap();
    assert_eq!(state.queue.pending.len(), 2);
    for e in &state.queue.pending {
        assert_eq!(e.props["request"], e.distinct_id);
        assert_eq!(e.time, 123);
        assert!(!e.props.contains_key("$session_id"));
    }
    drop(state);
    client.shutdown();
    client.flush();
    assert!(warnings.load(Ordering::Relaxed) >= 6);
}
#[test]
fn capture_sites() {
    let c = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            shutdown_timeout_ms: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let err = std::io::Error::other("oops");
    #[track_caller]
    fn capture(c: &ServerClient, err: &std::io::Error) -> u32 {
        c.capture_error(Some("a".into()), err, Properties::new());
        std::panic::Location::caller().column()
    }
    let line = line!() + 1;
    let column = capture(&c, &err);
    c.context("b", Properties::new())
        .capture_error(&err, Properties::new());
    let state = c.shared().state.lock().unwrap();
    let p = &state.queue.pending;
    assert_eq!(p[0].props["$frames"][0]["line"], line);
    assert_eq!(p[0].props["$frames"][0]["column"], column - 1);
    assert_eq!(p[0].props["$mechanism"], "exception");
    assert_eq!(p[0].props["$trail"], serde_json::json!([]));
    assert_ne!(
        p[0].props["$frames"][0]["line"],
        p[1].props["$frames"][0]["line"]
    );
}

#[test]
fn shared_init() {
    assert!(ServerClient::current(|_| {}).is_none());
    assert!(
        ServerClient::init(
            "key",
            ServerOptions {
                endpoint: "ftp://x".into(),
                ..Default::default()
            }
        )
        .is_none()
    );
    let options = ServerOptions {
        endpoint: "http://127.0.0.1:0".into(),
        ..Default::default()
    };
    let first = ServerClient::init("key", options.clone()).unwrap();
    let second = ServerClient::init("other", options).unwrap();
    assert!(Arc::ptr_eq(&first.0, &second.0));
}

#[test]
fn capture_error_id_precedence() {
    let warnings = Arc::new(AtomicUsize::new(0));
    let count = warnings.clone();
    let client = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            shutdown_timeout_ms: 0,
            logger: Arc::new(move |_| {
                count.fetch_add(1, Ordering::Relaxed);
            }),
            ..Default::default()
        },
    )
    .unwrap();
    let request = client.context("handle", Properties::new());
    let error = std::io::Error::other("error");
    request
        .with_id("explicit")
        .capture_error(&error, Properties::new());
    request.capture_error(&error, Properties::new());
    client.capture_error(None, &error, Properties::new());
    assert_eq!(warnings.load(Ordering::Relaxed), 0);

    for id in [Value::Null, "".into(), 3.into()] {
        request.with_id(id).capture_error(&error, Properties::new());
    }
    assert_eq!(warnings.load(Ordering::Relaxed), 3);
    let state = client.shared().state.lock().unwrap();
    assert_eq!(state.queue.len(), 3);
    for (i, id) in ["explicit", "handle", "$server"].iter().enumerate() {
        let event = &state.queue.pending[i];
        assert_eq!(event.event, "$error");
        assert_eq!(event.distinct_id, *id);
    }
}

#[test]
fn invalid_error_id() {
    let n = Arc::new(AtomicUsize::new(0));
    let count = n.clone();
    let c = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            logger: Arc::new(move |_| {
                count.fetch_add(1, Ordering::Relaxed);
            }),
            ..Default::default()
        },
    )
    .unwrap();
    for id in [Value::Null, "".into(), 3.into()] {
        c.capture_error(Some(id), &std::io::Error::other("error"), Properties::new());
    }
    assert_eq!(n.load(Ordering::Relaxed), 3);
    assert_eq!(c.shared().state.lock().unwrap().queue.len(), 0);
}

#[test]
fn panic_preserves_unwind() {
    // before_send sees the same $fatal the event sends.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let hook = seen.clone();
    let c = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            capture_errors: true,
            shutdown_timeout_ms: 0,
            before_send: Some(Arc::new(move |r| {
                hook.lock().unwrap().push(r["$fatal"].clone());
                Some(r)
            })),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(std::panic::catch_unwind(|| panic!("test")).is_err());
    assert_server_panic(&c);
    // Release the lock first: a failing assert panics, and the hook would wait on it.
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen, vec![Value::Bool(false)]);
}

#[test]
fn concurrent_panic_hooks() {
    // Both installers use process-wide Once values. Start with neither installed.
    const CHILD: &str = "DUCKPANEL_HOOK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("concurrent_panic_hooks")
                .env(CHILD, "1")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(format!("hooks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let device = Client::new(
        "key",
        Options {
            endpoint: "http://127.0.0.1:0".into(),
            storage_directory: Some(dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let server = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            shutdown_timeout_ms: 0,
            ..Default::default()
        },
    )
    .unwrap();
    // Synchronize at installation so storage setup cannot stagger the calls.
    let barrier = std::sync::Barrier::new(2);
    thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            errors::install(&device.0.0);
        });
        barrier.wait();
        install(&server.0);
    });
    assert!(std::panic::catch_unwind(|| panic!("test")).is_err());
    let queue = device
        .shared()
        .store
        .as_ref()
        .unwrap()
        .load(&|s| panic!("{s}"))
        .unwrap();
    drop(device);
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(queue.pending.len(), 1);
    assert_eq!(queue.pending[0].event, "$error");
    assert_eq!(queue.pending[0].props["$error_message"], "test");
    assert_server_panic(&server);
}

fn assert_server_panic(c: &ServerClient) {
    let state = c.shared().state.lock().unwrap();
    let batches = state
        .queue
        .outbox
        .iter()
        .map(|b| b.body.clone())
        .collect::<Vec<_>>();
    drop(state);
    assert!(batches.iter().any(|b| {
        let body: Value =
            serde_json::from_reader(flate2::read::GzDecoder::new(&b.bytes[..])).unwrap();
        body["events"].as_array().unwrap().iter().any(|e| {
            e["distinct_id"] == "$server"
                && e["props"]["$mechanism"] == "exception"
                && e["props"]["$handled"] == false
                && e["props"]["$fatal"] == false
                && e["props"]["$error_message"] == "test"
        })
    }));
}

#[test]
fn context_overrides_automatic_properties_on_track_and_error() {
    let client = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            shutdown_timeout_ms: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let ctx = client.context(
        "request",
        Properties::from_iter([("$runtime".into(), "custom".into())]),
    );
    ctx.track("event", Properties::new(), Default::default());
    ctx.capture_error(&std::io::Error::other("error"), Properties::new());
    let state = client.shared().state.lock().unwrap();
    let events = &state.queue.pending;
    let track = events[0].props["$runtime"].clone();
    let error = events[1].props["$runtime"].clone();
    drop(state);
    assert_eq!(track, "custom");
    assert_eq!(error, "custom");
}

#[test]
fn server_timer_handles() {
    let clock = Arc::new(Mutex::new(10.0));
    let now = clock.clone();
    let warnings = Arc::new(AtomicUsize::new(0));
    let w = warnings.clone();
    let client = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            shutdown_timeout_ms: 0,
            default_props: Properties::from_iter([("plan".into(), "pro".into())]),
            ttl: Some(json!({"days": 7})),
            monotonic_clock: Some(Arc::new(move || *now.lock().unwrap())),
            logger: Arc::new(move |message| {
                assert!(message.starts_with("duckpanel: "));
                w.fetch_add(1, Ordering::Relaxed);
            }),
            ..Default::default()
        },
    )
    .unwrap();
    let ctx = client.context("u-9", Properties::from_iter([("ctx".into(), 1.into())]));
    let timer: crate::ServerTimer = ctx.time("job").unwrap();
    *clock.lock().unwrap() = 50.0;
    timer.end(Properties::from_iter([("ok".into(), true.into())]));
    timer.end(Properties::new());
    assert_eq!(warnings.load(Ordering::Relaxed), 1);
    assert!(client.time(Value::Null, "x").is_none());
    assert!(client.time("", "x").is_none());
    assert!(ctx.time("").is_none());
    assert!(ctx.time(&"a".repeat(256)).is_none());
    assert_eq!(warnings.load(Ordering::Relaxed), 5);
    for ms in [86_400_001.0, -1.0, -0.1, f64::NAN, f64::INFINITY, 0.5] {
        *clock.lock().unwrap() = 0.0;
        let timer = client.time("u", "x").unwrap();
        *clock.lock().unwrap() = ms;
        timer.end(Properties::new());
    }
    assert_eq!(warnings.load(Ordering::Relaxed), 10);
    ctx.time("x")
        .unwrap()
        .end(Properties::from_iter([("$custom".into(), true.into())]));
    ctx.time("x")
        .unwrap()
        .end((0..256).map(|i| (i.to_string(), true.into())).collect());
    assert_eq!(warnings.load(Ordering::Relaxed), 12);
    {
        let state = client.shared().state.lock().unwrap();
        let events = &state.queue.pending;
        assert_eq!(events.len(), 2);
        let e = &events[0];
        assert_eq!(e.event, "$timing");
        assert_eq!(e.distinct_id, "u-9");
        assert_eq!(e.ttl_days, Some(7));
        assert_eq!(e.props["$name"], "job");
        assert_eq!(e.props["$duration_ms"], 40);
        assert_eq!(e.props["ok"], true);
        assert_eq!(e.props["$platform"], "server");
        assert_eq!(e.props["$runtime"], "rust");
        for key in ["plan", "ctx", "$session_id"] {
            assert!(!e.props.contains_key(key));
        }
        assert_eq!(events[1].props["$duration_ms"], 1);
    }
    client.shutdown();
    let before = warnings.load(Ordering::Relaxed);
    assert!(client.time("u", "x").is_none());
    assert_eq!(warnings.load(Ordering::Relaxed), before + 1);
}

#[test]
fn release_on_events() {
    for environment in ["staging", "production"] {
        let c = ServerClient::new(
            "key",
            ServerOptions {
                endpoint: "http://127.0.0.1:0".into(),
                shutdown_timeout_ms: 0,
                default_props: Properties::from_iter([("$release".into(), "d".into())]),
                release: Some("r1".into()),
                environment: Some(environment.into()),
                ..Default::default()
            },
        )
        .unwrap();
        c.track("u", "a", Properties::new(), Default::default());
        c.set_user_properties("u", Properties::from_iter([("x".into(), 1.into())]));
        c.time("u", "a").unwrap().end(Properties::new());
        c.track(
            "u",
            "b",
            Properties::from_iter([("$release".into(), "caller".into())]),
            Default::default(),
        );
        c.capture_error(
            Some("u".into()),
            &std::io::Error::other("oops"),
            Properties::new(),
        );
        let pending = c.shared().state.lock().unwrap().queue.pending.clone();
        assert_eq!(pending.len(), 5);
        for e in &pending {
            assert_eq!(
                e.props["$release"],
                if e.event == "b" { "caller" } else { "r1" }
            );
            if environment == "production" && e.event != "$error" {
                assert!(!e.props.contains_key("$environment"));
            } else {
                assert_eq!(e.props["$environment"], environment);
            }
        }
    }
}

#[test]
fn release_counts_toward_track_limit() {
    let warnings = Arc::new(AtomicUsize::new(0));
    let w = warnings.clone();
    let c = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            shutdown_timeout_ms: 0,
            release: Some("r1".into()),
            logger: Arc::new(move |_| {
                w.fetch_add(1, Ordering::Relaxed);
            }),
            ..Default::default()
        },
    )
    .unwrap();
    let mut props = c.shared().auto.clone();
    props.remove("$release");
    for i in props.len()..255 {
        props.insert(i.to_string(), 1.into());
    }
    assert_eq!(props.len(), 255);
    c.track("u", "full", props, Default::default());
    assert_eq!(warnings.load(Ordering::Relaxed), 1);
    assert!(c.shared().state.lock().unwrap().queue.pending.is_empty());
}

#[test]
fn session_mark_reserved_on_server() {
    let warnings = Arc::new(AtomicUsize::new(0));
    let w = warnings.clone();
    let c = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            shutdown_timeout_ms: 0,
            default_props: Properties::from_iter([("$session_start".into(), true.into())]),
            logger: Arc::new(move |_| {
                w.fetch_add(1, Ordering::Relaxed);
            }),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(warnings.load(Ordering::Relaxed), 1);
    let ctx = c.context(
        "a",
        Properties::from_iter([("$referrer_host".into(), "x".into())]),
    );
    assert_eq!(warnings.load(Ordering::Relaxed), 2);
    ctx.track("$group_set", Properties::new(), Default::default());
    ctx.track(
        "ok",
        Properties::from_iter([
            ("$groups".into(), 1.into()),
            ("$utm_source".into(), 1.into()),
        ]),
        Default::default(),
    );
    assert_eq!(warnings.load(Ordering::Relaxed), 4);
    let events = c.shared().state.lock().unwrap().queue.pending.clone();
    assert_eq!(events.len(), 1);
    for k in ["$session_start", "$groups", "$utm_source", "$referrer_host"] {
        assert!(!events[0].props.contains_key(k));
    }
}

#[test]
fn server_groups() {
    let warnings = Arc::new(AtomicUsize::new(0));
    let w = warnings.clone();
    let c = ServerClient::new(
        "key",
        ServerOptions {
            endpoint: "http://127.0.0.1:0".into(),
            shutdown_timeout_ms: 0,
            release: Some("v1".into()),
            default_props: Properties::from_iter([("base".into(), 1.into())]),
            logger: Arc::new(move |_| {
                w.fetch_add(1, Ordering::Relaxed);
            }),
            ..Default::default()
        },
    )
    .unwrap();
    let ctx = c.context("u", Properties::from_iter([("request".into(), 2.into())]));
    let options = |groups| TrackOptions {
        groups: Some(groups),
        ..Default::default()
    };
    let company = std::collections::BTreeMap::from([("company".to_owned(), "acme".to_owned())]);
    ctx.track("with", Properties::new(), options(company.clone()));
    ctx.track(
        "overflow",
        (0..255).map(|i| (i.to_string(), 1.into())).collect(),
        options(company),
    );
    assert_eq!(warnings.load(Ordering::Relaxed), 1);
    for groups in [
        [("Company".into(), "a".into())].into(),
        [("company".into(), String::new())].into(),
        [("company".into(), "界".repeat(256))].into(),
        (0..6).map(|i| (i.to_string(), "a".into())).collect(),
    ] {
        ctx.track("invalid", Properties::new(), options(groups));
    }
    c.group("u", "company", "acme", None);
    assert_eq!(warnings.load(Ordering::Relaxed), 5);
    let props = || Some(Properties::from_iter([("plan".into(), "pro".into())]));
    c.group(3, "company", "acme", props());
    ctx.group("Company", "acme", props());
    ctx.group("company", "", None);
    ctx.group(
        "company",
        "acme",
        Some((0..256).map(|i| (i.to_string(), 1.into())).collect()),
    );
    assert_eq!(warnings.load(Ordering::Relaxed), 9);
    ctx.with_id("user-2").group("company", "acme", props());
    ctx.group("company", &"界".repeat(255), props());
    ctx.track("without", Properties::new(), Default::default());
    let state = c.shared().state.lock().unwrap();
    let events = &state.queue.pending;
    assert_eq!(events.len(), 8);
    assert_eq!(events[0].props["$groups"], json!({"company":"acme"}));
    assert!(
        events
            .iter()
            .skip(1)
            .all(|e| !e.props.contains_key("$groups"))
    );
    let e = &events[5];
    assert_eq!(e.event, "$group_set");
    assert_eq!(e.distinct_id, "user-2");
    assert_eq!(e.props["$group_type"], "company");
    assert_eq!(e.props["$group_id"], "acme");
    assert_eq!(e.props["$set"], json!({"plan":"pro"}));
    assert_eq!(e.props["base"], 1);
    assert_eq!(e.props["request"], 2);
    assert_eq!(e.props["$release"], "v1");
    assert_eq!(events[6].distinct_id, "u");
}
