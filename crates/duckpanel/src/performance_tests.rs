use super::*;
use serde_json::json;

#[derive(Default)]
struct Probe {
    clock: Arc<Mutex<f64>>,
    warnings: Arc<Mutex<Vec<String>>>,
}
impl Probe {
    fn client(&self) -> Client {
        Client::new("k", self.options()).unwrap()
    }
    fn options(&self) -> Options {
        let clock = self.clock.clone();
        let warnings = self.warnings.clone();
        Options {
            endpoint: "http://127.0.0.1:0".into(),
            storage_directory: Some(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target")
                    .join(Uuid::new_v4().to_string()),
            ),
            ttl: Some(json!({"days":7})),
            app_version: Some("4".into()),
            flush_interval: Duration::from_secs(600),
            monotonic_clock: Some(Arc::new(move || *clock.lock().unwrap())),
            logger: Arc::new(move |line| warnings.lock().unwrap().push(line.into())),
            ..Default::default()
        }
    }
    fn advance(&self, ms: f64) {
        *self.clock.lock().unwrap() += ms;
    }
    fn warnings(&self, n: usize) {
        let mut lines = self.warnings.lock().unwrap();
        assert_eq!(lines.len(), n, "{lines:?}");
        assert!(lines.iter().all(|l| l.starts_with("duckpanel: ")));
        lines.clear();
    }
}
fn pending(c: &Client) -> Vec<Event> {
    c.shared()
        .state
        .lock()
        .unwrap()
        .queue
        .pending
        .iter()
        .cloned()
        .collect()
}
#[test]
fn timing_fields_and_trail() {
    let p = Probe::default();
    let c = p.client();
    c.register(serde_json::from_value(json!({"plan":"pro","$platform":"super"})).unwrap());
    c.time("checkout");
    p.advance(1234.);
    let before = now();
    c.time_end(
        "checkout",
        Properties::from_iter([("cart".into(), json!(3))]),
    );
    let events = pending(&c);
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert!((before..=now()).contains(&e.time));
    assert_eq!(e.event, "$timing");
    assert_eq!(e.ttl_days, Some(7));
    let mut expected = json!({"$name":"checkout","$duration_ms":1234,"cart":3,"$app_version":"4","$session_start":true,"$session_id":c.shared().state.lock().unwrap().session.id});
    for key in ["$platform", "$os", "$os_version", "$device_model"] {
        if let Some(v) = c.shared().auto.get(key) {
            expected[key] = v.clone();
        }
    }
    assert_eq!(json!(e.props), expected);
    c.capture_error(&std::io::Error::other("failure"), Properties::new());
    assert_eq!(pending(&c)[1].props["$trail"], json!([]));
    c.track("next", Properties::new(), None);
    assert!(!pending(&c)[2].props.contains_key("$session_start"));
    p.warnings(0);
    assert!(c.flush());
    assert_eq!(c.shared().state.lock().unwrap().queue.outbox.len(), 1);
}
#[test]
fn restart_and_capacity() {
    let p = Probe::default();
    let c = p.client();
    c.time_end("missing", Properties::new());
    p.warnings(1);
    c.time("a");
    p.advance(100.);
    c.time("a");
    p.warnings(1);
    p.advance(50.);
    c.time_end("a", Properties::new());
    assert_eq!(pending(&c)[0].props["$duration_ms"], 50);
    for i in 0..100 {
        c.time(&format!("t{i}"));
    }
    p.warnings(0);
    c.time("t100");
    p.warnings(1);
    c.time_end("t100", Properties::new());
    p.warnings(1);
    c.time_end("t0", Properties::new());
    c.time("new");
    c.time_end("new", Properties::new());
    p.warnings(0);
    assert_eq!(
        pending(&c)
            .iter()
            .map(|e| &e.props["$name"])
            .collect::<Vec<_>>(),
        ["a", "t0", "new"]
    );
}
#[test]
fn rounded_duration_limits() {
    let p = Probe::default();
    let c = p.client();
    for ms in [86400001., 86400000., 0.5, 2.5, 1.4] {
        c.time("a");
        p.advance(ms);
        c.time_end("a", Properties::new());
    }
    p.warnings(1);
    assert_eq!(
        pending(&c)
            .iter()
            .map(|e| e.props["$duration_ms"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [86400000, 1, 3, 1]
    );
}
#[test]
fn invalid_names_and_props() {
    let p = Probe::default();
    let c = p.client();
    for name in ["", &"é".repeat(256)] {
        c.time(name);
        p.warnings(1);
        c.time_end(name, Properties::new());
        p.warnings(1);
    }
    for (key, value) in [("$x", json!(1)), ("x", json!("x".repeat(8193)))] {
        c.time("a");
        c.time_end("a", Properties::from_iter([(key.into(), value)]));
        p.warnings(1);
    }
    assert!(pending(&c).is_empty());
}
#[test]
fn timer_consent_and_reset() {
    let p = Probe::default();
    let c = p.client();
    c.time("a");
    c.opt_out();
    c.time("");
    c.time("b");
    c.time_end("b", Properties::new());
    c.time_end("missing", Properties::new());
    p.warnings(0);
    c.opt_in();
    c.time_end("a", Properties::new());
    assert!(p.warnings.lock().unwrap()[0].contains("not running"));
    p.warnings(1);
    assert!(pending(&c).is_empty());
    c.time("a");
    c.reset();
    c.time_end("a", Properties::new());
    assert_eq!(pending(&c).len(), 1);
    p.warnings(0);
}

fn measurements(c: &Client) -> [bool; 6] {
    use crate::PerformanceKind::*;
    [AppStart, Hangs, WebVitals, ScreenLoad, Frames, Network].map(|kind| c.measures(kind))
}

#[test]
fn switches_and_rates() {
    let p = Probe::default();
    assert_eq!(measurements(&p.client()), [true; 6]);
    let c = Client::new(
        "k",
        Options {
            performance: PerformanceOptions {
                frames: false,
                ..Default::default()
            },
            ..p.options()
        },
    )
    .unwrap();
    assert_eq!(measurements(&c), [true, true, true, true, false, true]);
    c.opt_out();
    assert_eq!(measurements(&c), [false; 6]);
    c.opt_in();
    assert_eq!(measurements(&c), [true, true, true, true, false, true]);
    p.warnings(0);
    for (rate, expected) in [
        (0., 0.),
        (1., 1.),
        (1.5, 1.),
        (-1., 0.),
        (f64::NAN, 1.),
        (f64::INFINITY, 1.),
    ] {
        let c = Client::new(
            "k",
            Options {
                performance_sample_rate: rate,
                ..p.options()
            },
        )
        .unwrap();
        let sampled = expected == 1.;
        assert_eq!(
            measurements(&c),
            [true, true, true, sampled, sampled, sampled]
        );
        if rate != expected {
            assert!(
                p.warnings
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|w| w.contains("performance_sample_rate"))
            );
            p.warnings(1);
        } else {
            p.warnings(0);
        }
    }
}

#[test]
fn stored_sample_survives_consent_and_reset() {
    let p = Probe::default();
    let mut options = p.options();
    let path = options
        .storage_directory
        .as_ref()
        .unwrap()
        .join("a430d84680aabd0b.json");
    let read = || {
        serde_json::from_slice::<Queue>(&std::fs::read(&path).unwrap())
            .unwrap()
            .sample
    };
    let c = Client::new("hello", options.clone()).unwrap();
    let draw = read();
    assert!((0.0..1.0).contains(&draw));
    c.reset();
    assert_eq!(read(), draw);
    drop(c);
    options.performance_sample_rate = draw;
    let c = Client::new("hello", options.clone()).unwrap();
    assert_eq!(read(), draw);
    assert!(!c.measures(PerformanceKind::Network));
    c.opt_out();
    assert_eq!(read(), draw);
    drop(c);
    let c = Client::new("hello", options).unwrap();
    assert_eq!(measurements(&c), [false; 6]);
    assert_eq!(read(), draw);
    p.warnings(0);
}

#[test]
fn missing_or_invalid_sample_preserves_queue() {
    let p = Probe::default();
    let options = p.options();
    let path = options
        .storage_directory
        .as_ref()
        .unwrap()
        .join("a430d84680aabd0b.json");
    let c = Client::new("hello", options.clone()).unwrap();
    c.track("kept", Properties::new(), None);
    let mut state = json!(c.shared().state.lock().unwrap().queue);
    c.opt_out();
    drop(c);
    for value in [
        None,
        Some(json!("x")),
        Some(json!(2)),
        Some(json!(1)),
        Some(json!(-0.1)),
    ] {
        state.as_object_mut().unwrap().remove("sample");
        if let Some(v) = value {
            state["sample"] = v;
        }
        std::fs::write(&path, state.to_string()).unwrap();
        let c = Client::new("hello", options.clone()).unwrap();
        assert_eq!(c.shared().state.lock().unwrap().queue.len(), 1);
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!((0.0..1.0).contains(&saved["sample"].as_f64().unwrap()));
        p.warnings(0);
        c.opt_out();
    }
}

#[test]
fn summary_window() {
    let p = Probe::default();
    let c = p.client();
    c.register(Properties::from_iter([("plan".into(), json!(1))]));
    p.advance(90000.);
    assert!(c.summary_deadline().is_none());
    c.watch_frames();
    c.record_frame(4.);
    wait_for_summary(&c);
    assert!(c.summary_deadline().is_some());
    c.screen("home");
    c.record_frame(17.5);
    for status in [None, Some(404), Some(500), Some(599), Some(600)] {
        c.record_call("api", "get", 5., status);
    }
    let id = {
        let mut s = c.shared().state.lock().unwrap();
        s.session.last = 0;
        s.session.id.clone()
    };
    p.advance(59999.);
    c.run_due();
    assert!(pending(&c).is_empty());
    p.advance(1.);
    c.run_due();
    assert!(c.summary_deadline().is_none());
    let events = pending(&c);
    assert_eq!(events.len(), 3);
    for e in &events {
        assert!(!e.props.contains_key("$screen_name"));
        assert!(!e.props.contains_key("$session_id"));
        assert!(!e.props.contains_key("$session_start"));
        assert!(!e.props.contains_key("plan"));
        assert_eq!(e.ttl_days, Some(7));
    }
    assert_eq!(events[0].event, "$frame_stats");
    assert_eq!(events[0].props["$scene"], "unknown");
    assert_eq!(events[1].props["$scene"], "home");
    assert_eq!(events[1].props["$buckets"][4], 1);
    assert_eq!(events[2].event, "$network_stats");
    let props = &events[2].props;
    assert_eq!(props["$endpoint"], "api");
    assert_eq!(props["$method"], "GET");
    assert_eq!(props["$failed"], 3);
    assert_eq!(props["$buckets"][0], 5);
    let s = c.shared().state.lock().unwrap();
    assert_eq!(s.session.id, id);
    assert_eq!(s.session.last, 0);
}

#[test]
fn summary_caps() {
    let p = Probe::default();
    let mut opts = p.options();
    opts.flush_at = 100;
    let c = Client::new("k", opts).unwrap();
    for i in 0..11 {
        c.screen(&i.to_string());
        c.record_frame(1.);
    }
    for i in 0..51 {
        c.record_call(&i.to_string(), "get", 1., None);
    }
    p.advance(60000.);
    c.run_due();
    let events = pending(&c);
    assert_eq!(events.len(), 62);
    for (i, e) in events[..10].iter().enumerate() {
        assert_eq!(e.props["$scene"], i.to_string());
    }
    assert_eq!(events[10].props["$scene"], "other");
    for (i, e) in events[11..61].iter().enumerate() {
        assert_eq!(e.props["$endpoint"], i.to_string());
    }
    assert_eq!(events[61].props["$endpoint"], "other");
    assert_eq!(events[61].props["$method"], "OTHER");
}

#[test]
fn summary_consent_and_rollover() {
    let p = Probe::default();
    for rate in [0., 1.] {
        let mut opts = p.options();
        opts.performance_sample_rate = rate;
        opts.performance.frames = rate == 0.;
        opts.performance.network = rate == 0.;
        let c = Client::new("k", opts).unwrap();
        c.record_frame(1.);
        c.record_call("api", "get", 1., None);
        assert!(c.summary_deadline().is_none());
    }
    let c = p.client();
    c.record_frame(1.);
    c.opt_out();
    c.record_call("api", "get", 1., None);
    c.opt_in();
    p.advance(60000.);
    c.run_due();
    assert!(pending(&c).is_empty());
    c.record_frame(-1.);
    c.record_frame(-0.4);
    c.record_call("api", "get", f64::NAN, None);
    c.record_frame(f64::INFINITY);
    p.warnings(4);
    assert!(c.summary_deadline().is_none());
    c.record_frame(1.);
    c.reset();
    p.advance(60000.);
    c.run_due();
    c.record_frame(5.);
    assert_eq!(pending(&c).len(), 1);
    p.advance(60000.);
    c.run_due();
    assert_eq!(pending(&c)[1].props["$buckets"][1], 1);
}

#[test]
fn summary_final_batches() {
    for background in [true, false] {
        let c = Probe::default().client();
        let shared = c.0.0.clone();
        c.record_frame(1.);
        if background {
            c.background();
        } else {
            drop(c);
        }
        let s = shared.state.lock().unwrap();
        let bytes = &s.queue.outbox[0].body.bytes;
        let batch: Value =
            serde_json::from_reader(flate2::read::GzDecoder::new(bytes.as_slice())).unwrap();
        assert_eq!(batch["events"][0]["event"], "$frame_stats");
    }
}

#[test]
fn summary_waits_for_due_check() {
    let p = Probe::default();
    let c = p.client();
    c.record_frame(1.);
    p.advance(60001.);
    c.record_frame(5.);
    assert!(pending(&c).is_empty());
    c.run_due();
    let events = pending(&c);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].props["$buckets"][0], 1);
    assert_eq!(events[0].props["$buckets"][1], 1);
}

#[test]
fn summary_rearms_for_remaining_time() {
    let p = Probe::default();
    let c = p.client();
    c.record_frame(1.);
    p.advance(45000.);
    let remaining = Duration::from_secs(15);
    let earliest = Instant::now() + remaining;
    c.run_due();
    let latest = Instant::now() + remaining;
    assert!((earliest..=latest).contains(&c.summary_deadline().unwrap()));
}

#[test]
fn frames_without_client_locks() {
    let c = Probe::default().client();
    std::thread::scope(|scope| {
        let (done, wait) = std::sync::mpsc::channel();
        let state = c.shared().state.lock().unwrap();
        let perf = c.shared().perf.lock().unwrap();
        let journal = c.shared().journal.lock().unwrap();
        let client = &c;
        scope.spawn(move || {
            for _ in 0..100_000 {
                client.record_frame(16.);
                client.record_hang(499.);
            }
            let _ = done.send(());
        });
        let result = wait.recv_timeout(Duration::from_secs(2));
        drop((journal, perf, state));
        result.unwrap();
    });
}

#[test]
fn empty_screen_uses_no_scene_slot() {
    let p = Probe::default();
    let c = p.client();
    c.screen("empty");
    for i in 0..10 {
        c.screen(&i.to_string());
        c.record_frame(4.);
    }
    p.advance(60000.);
    c.run_due();
    let events = pending(&c);
    assert_eq!(events.len(), 10);
    for (i, event) in events.iter().enumerate() {
        assert_eq!(event.props["$scene"], i.to_string());
    }
}

#[test]
fn call_and_later_frame_share_window() {
    let p = Probe::default();
    let c = p.client();
    c.record_call("api", "get", 5., Some(200));
    p.advance(30000.);
    c.record_frame(16.);
    p.advance(30000.);
    c.run_due();
    let events = pending(&c);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].event, "$frame_stats");
    assert_eq!(events[1].event, "$network_stats");
}

fn wait_for_summary(c: &Client) -> Instant {
    let limit = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(deadline) = c.summary_deadline() {
            return deadline;
        }
        assert!(Instant::now() < limit);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn worker_schedules_frame_window() {
    let c = Probe::default().client();
    c.watch_frames();
    let earliest = Instant::now() + Duration::from_secs(60);
    c.record_frame(4.);
    let deadline = wait_for_summary(&c);
    assert!((earliest..=Instant::now() + Duration::from_secs(60)).contains(&deadline));
}

#[test]
fn frames_drain_before_screen_change() {
    let p = Probe::default();
    let c = p.client();
    c.record_frame(4.);
    c.screen("A");
    c.record_frame(5.);
    p.advance(60000.);
    c.run_due();
    let events = pending(&c);
    assert_eq!(events.len(), 2);
    for (i, scene) in ["unknown", "A"].iter().enumerate() {
        assert_eq!(events[i].event, "$frame_stats");
        assert_eq!(events[i].props["$scene"], *scene);
        assert_eq!(events[i].props["$buckets"][i], 1);
    }
}

#[test]
fn call_arms_frame_window_without_watcher() {
    let c = Probe::default().client();
    c.record_frame(16.);
    c.record_call("api", "GET", 10., Some(200));
    assert!(c.summary_deadline().is_some());
}

#[test]
fn app_start_fields_and_limits() {
    let p = Probe::default();
    let c = p.client();
    c.register(Properties::from_iter([("plan".into(), "pro".into())]));
    c.record_app_start(812., false);
    c.record_app_start(60001., true);
    p.warnings(0);
    c.record_app_start(-1., false);
    p.warnings(1);
    let events = pending(&c);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event, "$app_start");
    let mut expected = json!({"$duration_ms":812,"$start_kind":"cold","$app_version":"4","$session_start":true,"$session_id":c.shared().state.lock().unwrap().session.id});
    for key in ["$platform", "$os", "$os_version", "$device_model"] {
        if let Some(v) = c.shared().auto.get(key) {
            expected[key] = v.clone();
        }
    }
    assert_eq!(json!(events[0].props), expected);
}

#[test]
fn screen_load_rolling_limit() {
    let p = Probe::default();
    let mut opts = p.options();
    opts.flush_at = 100;
    let c = Client::new("k", opts).unwrap();
    c.record_screen_load(1.);
    c.screen("Home");
    c.record_screen_load(60001.);
    assert!(pending(&c).is_empty());
    c.record_screen_load(240.);
    for _ in 0..60 {
        c.record_screen_load(10.);
    }
    let events = pending(&c);
    assert_eq!(events.len(), 60);
    assert_eq!(events[0].event, "$screen_load");
    assert_eq!(events[0].props["$screen_name"], "Home");
    assert_eq!(events[0].props["$duration_ms"], 240);
    p.advance(60000.);
    assert_eq!(c.monotonic_ms(), 60000.);
    c.record_screen_load(10.);
    assert_eq!(pending(&c).len(), 61);
    p.warnings(0);
}

#[test]
fn hang_threshold_and_spacing() {
    let p = Probe::default();
    let c = p.client();
    c.screen("Feed");
    for ms in [499., 600., 600.] {
        c.record_hang(ms);
    }
    let events = pending(&c);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event, "$hang");
    assert_eq!(events[0].props["$duration_ms"], 600);
    assert_eq!(events[0].props["$screen_name"], "Feed");
    p.advance(10000.);
    c.record_hang(700.);
    assert_eq!(pending(&c)[1].props["$duration_ms"], 700);
    let mut opts = p.options();
    opts.hang_threshold = Duration::from_millis(100);
    let c = Client::new("k", opts).unwrap();
    assert!(p.warnings.lock().unwrap()[0].contains("hang_threshold"));
    p.warnings(1);
    c.record_hang(260.);
    p.advance(10000.);
    c.record_hang(240.);
    let events = pending(&c);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].props["$duration_ms"], 260);
    assert!(!events[0].props.contains_key("$screen_name"));
}

#[test]
fn recorder_switches_and_sampling() {
    let p = Probe::default();
    for enabled in [false, true] {
        let mut opts = p.options();
        opts.performance.app_start = enabled;
        opts.performance.hangs = enabled;
        opts.performance.screen_load = enabled;
        if enabled {
            opts.performance_sample_rate = 0.;
        }
        let c = Client::new("k", opts).unwrap();
        c.screen("A");
        c.record_app_start(100., true);
        c.record_screen_load(100.);
        c.record_hang(500.);
        let events = pending(&c);
        if enabled {
            assert_eq!(events.len(), 2);
            assert_eq!(events[0].event, "$app_start");
            assert_eq!(events[0].props["$start_kind"], "warm");
            assert_eq!(events[1].event, "$hang");
        } else {
            assert!(events.is_empty());
        }
    }
}

#[test]
fn recorder_validation_and_rounding() {
    let p = Probe::default();
    let c = p.client();
    c.screen("A");
    for ms in [-1., f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        c.record_app_start(ms, false);
        c.record_screen_load(ms);
        c.record_hang(ms);
        p.warnings(3);
    }
    assert!(pending(&c).is_empty());
    for ms in [0.5, 2.5] {
        c.record_app_start(ms, false);
        c.record_screen_load(ms);
        c.record_hang(500. + ms);
        p.advance(10000.);
    }
    let events = pending(&c);
    assert_eq!(events.len(), 6);
    for (event, ms) in events.iter().zip([1, 1, 501, 3, 3, 503]) {
        assert_eq!(event.props["$duration_ms"], ms);
        assert!(event.props.contains_key("$session_id"));
    }
}

#[test]
fn request_histogram() {
    let p = Probe::default();
    let c = p.client();
    c.group("company", Some("acme"), None);
    let users = "https://api.example.com/users";
    c.record_request(&format!("{users}/1"), "get", 10., Some(200));
    c.record_request(&format!("{users}/2"), "GET", 11., Some(200));
    c.record_request(&format!("{users}/3"), "GET", 30001., Some(503));
    c.record_request(users, "POST", 5., None);
    p.advance(60000.);
    c.run_due();
    let events = pending(&c);
    assert_eq!(events.len(), 2);
    for e in &events {
        assert_eq!(e.event, "$network_stats");
        assert!(!e.props.contains_key("$groups"));
        assert_eq!(e.props["$failed"], 1);
        assert!(!e.props.contains_key("$session_id"));
        assert!(!e.props.contains_key("$session_start"));
    }
    let get = &events[0].props;
    let post = &events[1].props;
    assert_eq!(get["$method"], "GET");
    assert_eq!(get["$endpoint"], "api.example.com/users/*");
    assert_eq!(
        get["$buckets"],
        json!([1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1])
    );
    assert_eq!(post["$method"], "POST");
    assert_eq!(post["$endpoint"], "api.example.com/users");
    assert_eq!(
        post["$buckets"],
        json!([1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
    );
}

#[test]
fn request_names() {
    let p = Probe::default();
    let mut opts = p.options();
    let own = format!("{}/v1/batch?key=test", opts.endpoint);
    let calls = Arc::new(AtomicU32::new(0));
    let count = calls.clone();
    opts.network_name = Some(Arc::new(move |url, method, name| {
        count.fetch_add(1, Ordering::Relaxed);
        if url.contains("/drop/") {
            None
        } else if url.contains("/rename/") && method == "GET" {
            Some("renamed".into())
        } else if url.contains("/empty/") {
            Some(String::new())
        } else if url.contains("/panic/") {
            panic!("callback")
        } else {
            Some(name.into())
        }
    }));
    let c = Client::new("k", opts).unwrap();
    c.record_request(&own, "GET", 10., Some(200));
    for path in ["drop", "rename", "keep", "empty"] {
        c.record_request(
            &format!("https://api.example.com/{path}/1"),
            "GET",
            10.,
            Some(200),
        );
    }
    assert_eq!(
        *p.warnings.lock().unwrap(),
        ["duckpanel: empty network_name result; using default"]
    );
    p.warnings(1);
    c.record_request("https://api.example.com/panic/1", "GET", 10., Some(200));
    p.warnings(0);
    p.advance(60000.);
    c.run_due();
    assert_eq!(calls.load(Ordering::Relaxed), 5);
    let events = pending(&c);
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].props["$endpoint"], "renamed");
    assert_eq!(events[1].props["$endpoint"], "api.example.com/keep/*");
    assert_eq!(events[2].props["$endpoint"], "api.example.com/empty/*");
}

#[test]
fn disabled_requests_skip_callback() {
    for network in [false, true] {
        let p = Probe::default();
        let mut opts = p.options();
        opts.performance.network = network;
        if network {
            opts.performance_sample_rate = 0.;
        }
        let called = Arc::new(AtomicBool::new(false));
        let flag = called.clone();
        opts.network_name = Some(Arc::new(move |_, _, name| {
            flag.store(true, Ordering::Relaxed);
            Some(name.into())
        }));
        let c = Client::new("k", opts).unwrap();
        c.record_request("https://api.example.com", "GET", 5., None);
        p.advance(60000.);
        c.run_due();
        assert!(!called.load(Ordering::Relaxed));
        assert!(pending(&c).is_empty());
    }
}

#[test]
fn call_timer_counts_only_completed_calls() {
    let p = Probe::default();
    let c = p.client();
    let url = "https://api.example.com/1";
    drop(c.start_call("GET", url));
    let timer = c.start_call("GET", url);
    p.advance(120.);
    timer.end(Some(200));
    p.advance(60000.);
    c.run_due();
    let events = pending(&c);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].props["$failed"], 0);
    assert_eq!(
        events[0].props["$buckets"],
        json!([0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
    );
}

#[test]
fn network_name_panic_is_not_a_crash() {
    // Isolate the process-wide panic hook.
    const CHILD: &str = "DUCKPANEL_NETWORK_PANIC_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("network_name_panic_is_not_a_crash")
                .env(CHILD, "1")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let p = Probe::default();
    let mut opts = p.options();
    opts.capture_errors = true;
    opts.network_name = Some(Arc::new(|_, _, _| panic!("callback")));
    let c = Client::new("k", opts).unwrap();
    c.record_request("https://api.example.com/1", "GET", 10., Some(200));
    p.advance(60000.);
    c.run_due();
    assert!(pending(&c).is_empty());
    let store = c.shared().store.as_ref().unwrap();
    let saved = || store.load(&|s| panic!("{s}")).unwrap().pending;
    assert!(saved().is_empty(), "callback panic saved as a crash");
    assert!(std::panic::catch_unwind(|| panic!("application")).is_err());
    assert_eq!(saved()[0].props["$error_message"], "application");
}

#[test]
fn hang_error_option() {
    let p = Probe::default();
    let mut opts = p.options();
    opts.hang_error = Duration::from_millis(100);
    let c = Client::new("k", opts).unwrap();
    assert_eq!(
        *p.warnings.lock().unwrap(),
        ["duckpanel: hang_error below hang_threshold; using 500 ms"]
    );
    p.warnings(1);
    assert_eq!(c.shared().options.hang_error, Duration::from_millis(500));
    assert_eq!(Options::default().hang_error, Duration::from_secs(2));
    let mut opts = p.options();
    opts.capture_errors = true;
    opts.hang_error = Duration::ZERO;
    assert!(!Client::new("k", opts).unwrap().hang_errors_on());
    p.warnings(0);
}

#[cfg(duckpanel_native)]
mod hang_errors {
    use super::*;
    use crate::native::{self, NativeStack};

    fn stack() -> NativeStack {
        NativeStack::for_test(vec![stack as *const () as u64; 3])
    }
    fn file(c: &Client) -> PathBuf {
        c.shared().store.as_ref().unwrap().sidecar("hang")
    }
    fn client(p: &Probe, change: impl FnOnce(&mut Options)) -> Client {
        let mut opts = p.options();
        opts.capture_errors = true;
        opts.attach_logs = true;
        change(&mut opts);
        let c = Client::new("k", opts).unwrap();
        c.hold_worker(true);
        c
    }
    fn errors(c: &Client) -> Vec<Event> {
        pending(c)
            .into_iter()
            .filter(|e| e.event == "$error")
            .collect()
    }
    fn hangs(c: &Client) -> usize {
        pending(c).iter().filter(|e| e.event == "$hang").count()
    }

    #[test]
    fn long_hang_sends_an_error() {
        let p = Probe::default();
        let c = client(&p, |_| {});
        c.screen("Feed");
        assert!(c.hang_errors_on());
        c.hang_stack(stack(), c.hang_epoch());
        let saved: Value = serde_json::from_slice(&std::fs::read(file(&c)).unwrap()).unwrap();
        assert_eq!(saved["v"], 1);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(file(&c)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(saved["props"]["$fatal"], true);
        assert_eq!(
            saved["props"]["$error_message"],
            "Main thread blocked for at least 2000 ms"
        );
        c.record_hang(2500.);
        assert!(!file(&c).exists());
        assert_eq!(hangs(&c), 1);
        let errors = errors(&c);
        assert_eq!(errors.len(), 1);
        let e = &errors[0].props;
        assert_eq!(e["$error_type"], "Hang");
        assert_eq!(
            e["$error_message"],
            "Main thread blocked for at least 2000 ms"
        );
        assert_eq!(e["$mechanism"], "hang");
        assert_eq!(
            (&e["$handled"], &e["$fatal"]),
            (&json!(false), &json!(false))
        );
        assert_eq!(e["$screen_name"], "Feed");
        assert_eq!(e["$frames"].as_array().unwrap().len(), 3);
        assert_eq!(e["$frames"][0]["kind"], "native");
        assert_eq!(e["$modules"].as_array().unwrap().len(), 1);
        assert!(!e.contains_key("$attachments"));
        p.advance(10000.);
        c.hang_stack(stack(), c.hang_epoch());
        c.record_hang(1999.);
        assert!(!file(&c).exists());
        assert_eq!(hangs(&c), 2);
        assert_eq!(self::errors(&c).len(), 1);
        p.warnings(0);
    }

    #[test]
    fn session_mark_taken_by_live_hang_error() {
        let c = client(&Probe::default(), |_| {});
        // Suppress the separate $hang measurement via its spacing limit.
        c.shared().perf.lock().unwrap().last_hang = Some(0.);
        c.hang_stack(stack(), c.hang_epoch());
        c.record_hang(2500.);
        c.track("next", Properties::new(), None);
        let events = pending(&c);
        assert_eq!(events[0].event, "$error");
        assert_eq!(events[0].props["$session_start"], true);
        assert!(!events[1].props.contains_key("$session_start"));
    }

    #[test]
    fn a_live_hang_keeps_this_runs_identity() {
        let p = Probe::default();
        let c = client(&p, |o| {
            o.release = Some("r1".into());
            o.app_version = Some("1.0".into());
            o.environment = Some("staging".into());
        });
        c.hang_stack(stack(), c.hang_epoch());
        c.record_hang(2500.);
        let e = &errors(&c)[0].props;
        assert_eq!(e["$release"], "r1");
        assert_eq!(e["$environment"], "staging");
        assert_eq!(e["$app_version"], "1.0");
        assert_eq!(
            e["$session_id"],
            json!(c.shared().state.lock().unwrap().session.id)
        );
    }

    #[test]
    fn a_stack_sampled_after_its_hang_ended_is_dropped() {
        let p = Probe::default();
        let c = client(&p, |_| {});
        // The watchdog reads the epoch, then the hang ends before it saves the stack.
        let epoch = c.hang_epoch();
        c.record_hang(2500.);
        c.hang_stack(stack(), epoch);
        assert!(!file(&c).exists());
        assert!(c.shared().state.lock().unwrap().hang.is_none());
        p.advance(10000.);
        c.record_hang(2500.);
        assert_eq!(hangs(&c), 2);
        assert!(errors(&c).is_empty());
        c.hang_stack(stack(), c.hang_epoch());
        assert!(file(&c).exists());
    }

    #[test]
    fn hang_errors_need_hangs_and_capture_errors() {
        let p = Probe::default();
        for change in [
            (|o: &mut Options| o.performance.hangs = false) as fn(&mut Options),
            |o| o.capture_errors = false,
            |o| o.hang_error = Duration::ZERO,
        ] {
            let c = client(&p, change);
            assert!(!c.hang_errors_on());
            c.hang_stack(stack(), c.hang_epoch());
            assert!(!file(&c).exists());
            c.record_hang(2500.);
            assert!(errors(&c).is_empty());
        }
    }

    #[test]
    fn debugger_stops_hang_errors() {
        let p = Probe::default();
        let c = client(&p, |_| {});
        c.hang_stack(stack(), c.hang_epoch());
        assert!(file(&c).exists());
        native::test_switch(native::DEBUGGER, true);
        assert!(!c.hang_errors_on());
        c.record_hang(2500.);
        assert!(!file(&c).exists());
        assert!(
            pending(&c)
                .iter()
                .all(|e| e.event != "$hang" && e.event != "$error")
        );
        c.hang_stack(stack(), c.hang_epoch());
        assert!(!file(&c).exists());
        native::test_switch(native::DEBUGGER, false);
        c.record_hang(2500.);
        assert_eq!(hangs(&c), 1);
        assert!(errors(&c).is_empty());
    }

    #[test]
    fn opt_out_and_reset_delete_the_saved_hang() {
        let p = Probe::default();
        let c = client(&p, |_| {});
        c.hang_stack(stack(), c.hang_epoch());
        c.opt_out();
        assert!(!file(&c).exists());
        c.opt_in();
        c.hang_stack(stack(), c.hang_epoch());
        c.reset();
        assert!(!file(&c).exists());
        c.record_hang(2500.);
        assert!(errors(&c).is_empty());
    }
}

#[test]
fn release_on_events() {
    let p = Probe::default();
    let c = Client::new(
        "k",
        Options {
            release: Some("r1".into()),
            environment: Some("staging".into()),
            ..p.options()
        },
    )
    .unwrap();
    c.track("a", Properties::new(), None);
    c.identify("u");
    c.set_user_properties(Properties::from_iter([("x".into(), 1.into())]));
    c.time("a");
    c.time_end("a", Properties::new());
    c.watch_frames();
    c.record_frame(4.);
    wait_for_summary(&c);
    p.advance(60000.);
    c.run_due();
    let events = pending(&c);
    assert_eq!(
        events.iter().map(|e| e.event.as_str()).collect::<Vec<_>>(),
        ["a", "$identify", "$set", "$timing", "$frame_stats"]
    );
    for e in events {
        assert_eq!(e.props["$release"], "r1");
        assert_eq!(e.props["$environment"], "staging");
    }
    c.track(
        "b",
        Properties::from_iter([("$release".into(), "caller".into())]),
        None,
    );
    assert_eq!(pending(&c).last().unwrap().props["$release"], "caller");
}

#[test]
fn release_on_events_defaults() {
    for (release, environment) in [("r1", None), ("r1", Some("production")), ("", None)] {
        let c = Client::new(
            "k",
            Options {
                release: Some(release.into()),
                environment: environment.map(String::from),
                ..Probe::default().options()
            },
        )
        .unwrap();
        c.track("a", Properties::new(), None);
        let props = &pending(&c)[0].props;
        assert!(!props.contains_key("$environment"));
        assert_eq!(
            props.get("$release"),
            (!release.is_empty()).then_some(&json!(release))
        );
    }
}

#[test]
fn release_counts_toward_track_limit() {
    for release in [None, Some("r1".to_owned())] {
        let p = Probe::default();
        let c = Client::new(
            "k",
            Options {
                release: release.clone(),
                ..p.options()
            },
        )
        .unwrap();
        // Overlap automatic keys so only the release can add a 256th property.
        let mut props = c.shared().auto.clone();
        props.insert("$session_id".into(), "s".into());
        for i in props.len()..255 {
            props.insert(i.to_string(), 1.into());
        }
        assert_eq!(props.len(), 255);
        c.track("full", props, None);
        p.warnings(usize::from(release.is_some()));
        assert_eq!(pending(&c).len(), usize::from(release.is_none()));
    }
}

#[test]
fn session_mark_and_reserved_properties() {
    let p = Probe::default();
    let opts = p.options();
    let c = Client::new("k", opts.clone()).unwrap();
    c.track("", Properties::new(), None);
    c.track("$group_set", Properties::new(), None);
    p.warnings(2);
    let reserved = |v: Value| {
        serde_json::from_value(json!({"$session_start":v,"$groups":{},"$utm_source":"x"})).unwrap()
    };
    c.register(reserved(json!("x")));
    c.track("a", reserved(json!(false)), None);
    c.track("b", reserved(json!(true)), None);
    p.warnings(3);
    c.shared().state.lock().unwrap().session.last -= 31 * 60 * 1000;
    c.track("idle", Properties::new(), None);
    c.reset();
    c.track("c", Properties::new(), None);
    let events = pending(&c);
    assert_eq!(events.len(), 4);
    for (i, e) in events.iter().enumerate() {
        assert_eq!(
            e.props.get("$session_start"),
            (i != 1).then_some(&json!(true))
        );
        assert!(!e.props.contains_key("$groups") && !e.props.contains_key("$utm_source"));
    }
    drop(c);
    let c = Client::new("k", opts).unwrap();
    c.track("d", Properties::new(), None);
    assert_eq!(pending(&c).last().unwrap().props["$session_start"], true);
}

#[test]
fn session_mark_counts_toward_limit() {
    let p = Probe::default();
    let c = p.client();
    let mut props = c.shared().auto.clone();
    props.insert(
        "$session_id".into(),
        json!(c.shared().state.lock().unwrap().session.id),
    );
    for i in props.len()..255 {
        props.insert(i.to_string(), 1.into());
    }
    c.track("full", props, None);
    p.warnings(1);
    assert!(pending(&c).is_empty());
    c.track(
        "other",
        Properties::from_iter([("$session_id".into(), "other".into())]),
        None,
    );
    c.track("next", Properties::new(), None);
    let events = pending(&c);
    assert!(!events[0].props.contains_key("$session_start"));
    assert_eq!(events[1].props["$session_start"], true);
}

#[test]
fn session_mark_counts_toward_error_size() {
    let capture = |padding: usize| {
        let c = Client::new(
            "k",
            Options {
                before_send: Some(Arc::new(move |mut r| {
                    r.insert("$frames".into(), json!([]));
                    r.insert("pad".into(), json!("x".repeat(padding)));
                    Some(r)
                })),
                ..Probe::default().options()
            },
        )
        .unwrap();
        c.capture_error(&std::io::Error::other("failure"), Properties::new());
        c
    };
    let mut base = pending(&capture(0)).remove(0).props;
    assert_eq!(base.remove("$session_start"), Some(json!(true)));
    let c = capture(errors::MAX - errors::size(&base));
    assert!(pending(&c).is_empty());
    c.track("next", Properties::new(), None);
    assert_eq!(pending(&c)[0].props["$session_start"], true);
}

#[test]
fn session_mark_after_refused_track_or_timing() {
    for timing in [false, true] {
        let p = Probe::default();
        let c = p.client();
        c.track("first", Properties::new(), None);
        let (id, last) = {
            let mut s = c.shared().state.lock().unwrap();
            s.session.last -= 31 * 60 * 1000;
            (s.session.id.clone(), s.session.last)
        };
        let full = (0..255).map(|i| (i.to_string(), 1.into())).collect();
        if timing {
            c.time("full");
            c.time_end("full", full);
        } else {
            c.track("full", full, None);
        }
        p.warnings(1);
        let session = c.shared().state.lock().unwrap().session.clone();
        assert_eq!(session.id, id);
        assert_eq!(session.last, last);
        c.track("next", Properties::new(), None);
        let events = pending(&c);
        assert_eq!(events.len(), 2);
        assert_ne!(events[1].props["$session_id"], id);
        assert_eq!(events[1].props["$session_start"], true);
    }
}

#[test]
fn session_mark_taken_by_first_timing() {
    let c = Probe::default().client();
    c.time("first");
    c.time_end("first", Properties::new());
    c.track("next", Properties::new(), None);
    let events = pending(&c);
    assert_eq!(events[0].event, "$timing");
    assert_eq!(events[0].props["$session_start"], true);
    assert!(!events[1].props.contains_key("$session_start"));
}

#[test]
fn screen_on_ordinary_events() {
    let c = Probe::default().client();
    c.track("a", Properties::new(), None);
    c.screen("Shop");
    c.track("b", Properties::new(), None);
    c.screen("Cart");
    c.group("company", Some("acme"), None);
    c.track("c", Properties::new(), None);
    c.identify("user");
    c.set_user_properties(Properties::new());
    c.set_once(Properties::new());
    c.increment("items", None);
    c.screen("X");
    c.track(
        "override",
        Properties::from_iter([("$screen_name".into(), "caller".into())]),
        None,
    );
    c.time("checkout");
    c.time_end("checkout", Properties::new());

    let events = pending(&c);
    assert!(!events[0].props.contains_key("$screen_name"));
    assert_eq!(events[1].props["$screen_name"], "Shop");
    for e in &events[2..7] {
        assert_eq!(e.props["$screen_name"], "Cart");
        assert_eq!(e.props["$groups"], json!({"company":"acme"}));
    }
    assert_eq!(events[7].props["$screen_name"], "caller");
    assert_eq!(events[8].event, "$timing");
    assert!(!events[8].props.contains_key("$groups"));
    assert!(!events[8].props.contains_key("$screen_name"));
}

#[test]
fn screen_set_while_opted_out_applies_after_opt_in() {
    let c = Probe::default().client();
    c.opt_out();
    c.screen("Cart");
    c.opt_in();
    c.track("back", Properties::new(), None);
    assert_eq!(pending(&c)[0].props["$screen_name"], "Cart");
}

#[test]
fn screen_counts_toward_track_limit() {
    let p = Probe::default();
    let c = p.client();
    c.screen("Cart");
    // Overlap automatic keys and bypass the session mark to isolate the screen.
    let mut props = c.shared().auto.clone();
    props.insert("$session_id".into(), "other".into());
    for i in props.len()..255 {
        props.insert(i.to_string(), 1.into());
    }
    c.track("full", props, None);
    assert!(pending(&c).is_empty());
    p.warnings(1);
}
