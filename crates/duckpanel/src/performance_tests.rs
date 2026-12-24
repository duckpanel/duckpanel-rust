use super::*;
use serde_json::json;

#[derive(Default)]
struct Probe {
    clock: Arc<Mutex<f64>>,
    warnings: Arc<Mutex<Vec<String>>>,
}
impl Probe {
    fn client(&self) -> Client {
        let clock = self.clock.clone();
        let warnings = self.warnings.clone();
        Client::new(
            "k",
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
            },
        )
        .unwrap()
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
    let mut expected = json!({"$name":"checkout","$duration_ms":1234,"cart":3,"$app_version":"4","$session_id":c.shared().state.lock().unwrap().session.id});
    for key in ["$platform", "$os", "$os_version", "$device_model"] {
        if let Some(v) = c.shared().auto.get(key) {
            expected[key] = v.clone();
        }
    }
    assert_eq!(json!(e.props), expected);
    c.capture_error(&std::io::Error::other("failure"), Properties::new());
    assert_eq!(pending(&c)[1].props["$trail"], json!([]));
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
