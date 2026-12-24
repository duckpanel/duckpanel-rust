use super::*;
use flate2::read::GzDecoder;
use std::io::{Read, Write};

fn options() -> Options {
    Options {
        attach_logs: true,
        ..identity_tests::options()
    }
}
fn client(o: Options) -> Client {
    Client::new("k", o).unwrap()
}
fn report(c: &Client, handled: bool, name: &str) -> Properties {
    c.hold_worker(true);
    if handled {
        c.capture_error_with(name, "", vec![], Properties::new())
    } else {
        c.capture_unhandled_with(name, "", vec![], Properties::new())
    }
    let p = c
        .shared()
        .state
        .lock()
        .unwrap()
        .queue
        .pending
        .pop_back()
        .unwrap()
        .props;
    c.hold_worker(false);
    p
}
fn log(c: &Client, p: &Properties) -> String {
    let a = &p["$attachments"][0];
    assert_eq!(a["kind"], "log");
    let id = a["id"].as_str().unwrap();
    assert_eq!(Uuid::parse_str(id).unwrap().get_version_num(), 4);
    let held = c.shared().held.lock().unwrap();
    let item = &held[id];
    assert_eq!(a["bytes"], item.bytes.len());
    assert_eq!(item.content_type, "text/plain");
    let _: SystemTime = item.captured;
    let mut text = String::new();
    GzDecoder::new(item.bytes.as_slice())
        .read_to_string(&mut text)
        .unwrap();
    text
}
#[test]
fn eligibility_and_limits() {
    let off = client(identity_tests::options());
    off.record_log("secret");
    assert!(off.shared().logs.lock().unwrap().is_empty());
    assert!(!report(&off, false, "off").contains_key("$attachments"));
    let c = client(options());
    c.record_log("one\ntwo");
    assert!(!report(&c, true, "handled").contains_key("$attachments"));
    for i in 0..10 {
        let p = report(&c, false, &i.to_string());
        assert_eq!(p["$handled"], false);
        assert_eq!(p["$fatal"], false);
        assert_eq!(p["$mechanism"], "exception");
        assert_eq!(log(&c, &p), "one\ntwo");
    }
    assert!(!report(&c, false, "full").contains_key("$attachments"));
}
#[test]
fn writer_and_consent() {
    let mut w = LogWriter::new();
    w.write_all(b"before").unwrap();
    let c = client(Options {
        log_writer: Some(w.clone()),
        ..options()
    });
    let weak = Arc::downgrade(&c.0);
    w.write_all(b"a\r\nb\n").unwrap();
    c.log_writer().write_all(b"\xff").unwrap();
    assert_eq!(log(&c, &report(&c, false, "first")), "a\nb\n�");
    for reset in [true, false] {
        if reset {
            c.reset()
        } else {
            c.opt_out();
            w.write_all(b"secret").unwrap();
            c.opt_in()
        }
        assert!(c.shared().held.lock().unwrap().is_empty());
        assert!(!report(&c, false, "empty").contains_key("$attachments"));
        c.record_log("again");
        assert_eq!(log(&c, &report(&c, false, "again")), "again");
    }
    c.hold_worker(false);
    drop(c);
    assert!(weak.upgrade().is_none());
    w.write_all(b"after").unwrap();
}
#[test]
fn caps() {
    let c = client(options());
    for i in 0..600 {
        c.record_log(&i.to_string());
    }
    c.record_log(&"é".repeat(3000));
    let text = log(&c, &report(&c, false, "long"));
    let mut lines = text.lines();
    for i in 101..600 {
        assert_eq!(lines.next().unwrap(), i.to_string());
    }
    assert_eq!(lines.next().unwrap(), "é".repeat(1024));
    assert!(lines.next().is_none());
    c.record_log(&("x".repeat(2048) + "\n").repeat(130));
    assert_eq!(
        log(&c, &report(&c, false, "total")),
        vec!["x".repeat(2048); 127].join("\n")
    );
}
#[test]
fn veto() {
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let out = warnings.clone();
    let c = client(Options {
        attach_on: AttachOn::All,
        logger: Arc::new(move |m| out.lock().unwrap().push(m.to_owned())),
        before_send: Some(Arc::new(|mut p| {
            p.insert("$error_type".into(), "edited".into());
            Some(p)
        })),
        before_attachment: Some(Arc::new(|info| {
            assert_eq!(info.kind, AttachmentKind::Log);
            assert_eq!(info.screen_name.as_deref(), Some("Home"));
            assert!(info.handled && !info.fatal);
            assert_eq!(info.error_type, "edited");
            match info.lines.as_ref().unwrap().last().unwrap().as_str() {
                "drop" => false,
                "panic" => panic!("veto"),
                _ => {
                    info.lines = Some(vec!["edited".into()]);
                    true
                }
            }
        })),
        ..options()
    });
    c.screen("Home");
    c.record_log("original");
    let p = report(&c, true, "original");
    assert_eq!(p["$error_type"], "edited");
    assert_eq!(log(&c, &p), "edited");
    for line in ["drop", "panic"] {
        c.record_log(line);
        assert!(!report(&c, true, line).contains_key("$attachments"));
    }
    assert_eq!(
        *warnings.lock().unwrap(),
        ["duckpanel: before_attachment failed"]
    );
}

#[test]
fn review_only_after_admission() {
    let calls = Arc::new(AtomicU32::new(0));
    let count = calls.clone();
    let c = client(Options {
        before_send: Some(Arc::new(|p| (p["$error_type"] != "discard").then_some(p))),
        before_attachment: Some(Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..options()
    });
    c.record_log("line");
    for _ in 0..5 {
        report(&c, false, "repeat");
    }
    for name in ["repeat", "discard"] {
        c.capture_unhandled_with(name, "", vec![], Properties::new());
    }
    assert_eq!(calls.load(Ordering::Relaxed), 5);
    assert!(c.shared().state.lock().unwrap().queue.pending.is_empty());
}

#[test]
fn full_props_keep_report_without_holding_log() {
    let c = client(options());
    let fields = report(&c, false, "probe").len();
    c.register(
        (fields..255)
            .map(|i| (i.to_string(), true.into()))
            .collect(),
    );
    c.record_log("line");
    let p = report(&c, false, "full");
    assert_eq!(p.len(), 255);
    assert!(!p.contains_key("$attachments"));
    assert!(c.shared().held.lock().unwrap().is_empty());
}
