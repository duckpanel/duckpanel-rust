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
fn writer_lines() {
    let c = client(options());
    let writer = c.log_writer();
    for x in 0..10 {
        writeln!(writer.clone(), "{x}").unwrap();
    }
    assert_eq!(c.shared().logs.lock().unwrap().len(), 10);
    assert_eq!(
        log(&c, &report(&c, false, "lines")),
        "0\n1\n2\n3\n4\n5\n6\n7\n8\n9"
    );
}

#[test]
fn writer_chunks() {
    struct Chunks;
    impl std::fmt::Display for Chunks {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("one")?;
            f.write_str(" two")?;
            f.write_str(" three")
        }
    }
    let c = client(options());
    writeln!(c.log_writer(), "{Chunks}").unwrap();
    assert_eq!(log(&c, &report(&c, false, "chunks")), "one two three");
}

#[test]
fn writer_tails() {
    let c = client(options());
    let mut a = c.log_writer();
    write!(a, "a").unwrap();
    let mut b = a.clone();
    write!(b, "b").unwrap();
    assert!(c.shared().logs.lock().unwrap().is_empty());
    writeln!(a, "1").unwrap();
    write!(b, "2").unwrap();
    drop(b);
    write!(a, "last").unwrap();
    a.flush().unwrap();
    assert_eq!(log(&c, &report(&c, false, "tails")), "a1\nb2\nlast");
}

#[test]
fn writer_limit() {
    let c = client(options());
    let mut w = c.log_writer();
    for _ in 0..100 {
        w.write_all(&[b'x'; 2048]).unwrap();
    }
    assert!(c.shared().logs.lock().unwrap().is_empty());
    assert!(w.tail.len() <= 2048 + 3);
    w.write_all(b"end\nnext\n").unwrap();
    assert_eq!(
        log(&c, &report(&c, false, "limit")),
        format!("{}\nnext", "x".repeat(2048))
    );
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
    let mut probe = report(&c, false, "probe");
    probe.remove("$session_start");
    let fields = probe.len();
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

#[test]
fn empty_join_skips_review_and_storage() {
    let calls = Arc::new(AtomicU32::new(0));
    let count = calls.clone();
    let c = client(Options {
        before_attachment: Some(Arc::new(move |info| {
            count.fetch_add(1, Ordering::Relaxed);
            info.lines = Some(vec![String::new()]);
            true
        })),
        ..options()
    });
    c.record_log("\n");
    assert!(!report(&c, false, "before").contains_key("$attachments"));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    c.record_log("line");
    assert!(!report(&c, false, "after").contains_key("$attachments"));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(c.shared().held.lock().unwrap().is_empty());
}

#[test]
fn review_can_call_client_and_sees_final_type() {
    let target = Arc::new(std::sync::OnceLock::<Weak<Handle>>::new());
    let weak = target.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let c = client(Options {
        before_send: Some(Arc::new(|mut p| {
            p.insert("$error_type".into(), "changed".into());
            Some(p)
        })),
        before_attachment: Some(Arc::new(move |info| {
            let c = Client(weak.get().unwrap().upgrade().unwrap());
            c.screen("x");
            let id = c.distinct_id();
            assert!(c.shared().journal.try_lock().is_ok());
            assert!(c.shared().logs.try_lock().is_ok());
            assert!(c.shared().held.try_lock().is_ok());
            tx.send((id, info.error_type.clone())).unwrap();
            true
        })),
        ..options()
    });
    target.set(Arc::downgrade(&c.0)).unwrap();
    let id = c.distinct_id();
    c.record_log("line");
    let worker = thread::spawn(move || report(&c, false, "original"));
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        (id, "changed".into())
    );
    let p = worker.join().unwrap();
    assert_eq!(p["$error_type"], "changed");
    assert!(p.contains_key("$attachments"));
}

#[test]
fn first_binding_respects_initial_consent() {
    let mut writer = LogWriter::new();
    let first = client(Options {
        opt_out_by_default: true,
        log_writer: Some(writer.clone()),
        ..options()
    });
    let second = client(Options {
        log_writer: Some(writer.clone()),
        ..options()
    });
    writer.write_all(b"private").unwrap();
    first.record_log("private");
    first.opt_in();
    writer.write_all(b"allowed").unwrap();
    writer.flush().unwrap();
    assert_eq!(log(&first, &report(&first, false, "first")), "allowed");
    assert!(!report(&second, false, "second").contains_key("$attachments"));
}

#[test]
fn one_write_keeps_newest_lines_and_complete_scalars() {
    let c = client(options());
    let mut input = (0..600)
        .map(|i| format!("{i}\n"))
        .collect::<String>()
        .into_bytes();
    let prefix = "a".repeat(2047);
    input.extend_from_slice(format!("{prefix}é\n").as_bytes());
    input.extend_from_slice(b"x\xffy");
    assert_eq!(c.log_writer().write(&input).unwrap(), input.len());
    let mut expected = (102..600).map(|i| i.to_string()).collect::<Vec<_>>();
    expected.extend([prefix, "x\u{fffd}y".into()]);
    assert_eq!(log(&c, &report(&c, false, "many")), expected.join("\n"));
}

#[test]
fn held_byte_limit_includes_new_log() {
    let c = client(options());
    c.record_log("line");
    let p = report(&c, false, "first");
    let size = p["$attachments"][0]["bytes"].as_u64().unwrap() as usize;
    let mut held = c.shared().held.lock().unwrap();
    held.values_mut()
        .next()
        .unwrap()
        .bytes
        .resize(5 * 1024 * 1024 - size, 0);
    drop(held);
    assert_eq!(log(&c, &report(&c, false, "exact")), "line");
    assert!(!report(&c, false, "over").contains_key("$attachments"));
    assert_eq!(c.shared().held.lock().unwrap().len(), 2);
}

#[test]
fn full_byte_budget_preserves_fitted_props() {
    let c = client(options());
    let mut expected = report(&c, false, "large");
    expected.remove("$session_start");
    c.shared().state.lock().unwrap().trail.clear();
    expected.insert("pad".into(), "".into());
    let pad = "a".repeat(errors::MAX - errors::size(&expected));
    expected.insert("pad".into(), pad.clone().into());
    c.register(Properties::from_iter([("pad".into(), pad.into())]));
    c.record_log("line");
    let p = report(&c, false, "large");
    assert_eq!(errors::size(&p), errors::MAX);
    assert!(!p.contains_key("$attachments"));
    assert!(c.shared().held.lock().unwrap().is_empty());
}

#[test]
fn failed_queue_releases_log() {
    let c = client(options());
    let result = c
        .shared()
        .queue_with_log(Properties::new(), Some(vec![1]), |p| {
            assert_eq!(p["$attachments"][0]["kind"], "log");
            Err::<(), _>("queue failed")
        });
    assert_eq!(result, Err("queue failed"));
    assert!(c.shared().held.lock().unwrap().is_empty());
}

use crate::delivery_tests::Server;
use std::net::TcpStream;

fn queued(count: usize) -> (Server, Client, String) {
    let mut server = Server::new();
    server.options.attach_logs = true;
    server.options.flush_at = count;
    let c = server.client();
    c.hold_worker(true);
    c.record_log("sample");
    for i in 0..count {
        c.capture_unhandled_with(&format!("error{i}"), "", vec![], Properties::new());
    }
    let held = c.shared().held.lock().unwrap();
    assert_eq!(held.len(), count);
    let id = held.keys().next().unwrap().clone();
    drop(held);
    (server, c, id)
}

fn answer(mut socket: TcpStream, status: u16, body: &str) {
    write!(
        socket,
        "HTTP/1.1 {status} test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}
fn wanted(id: &str) -> String {
    serde_json::json!({"attachments":[{"id":id,"token":format!("t-{id}")}]}).to_string()
}
fn put(server: &Server, c: &Client, id: &str) -> TcpStream {
    let (socket, bytes) = server.receive(
        &format!("PUT /v1/attachments/{id}?key=a%26b "),
        Some(&format!("t-{id}")),
    );
    let held = c.shared().held.lock().unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(bytes, held[id].bytes);
    socket
}
fn finished(server: &Server, c: &Client) {
    let shared = c.shared();
    let (state, timeout) = shared
        .changed
        .wait_timeout_while(shared.state.lock().unwrap(), Duration::from_secs(3), |s| {
            !s.queue.outbox.is_empty() || !shared.held.lock().unwrap().is_empty()
        })
        .unwrap();
    drop(state);
    assert!(
        !timeout.timed_out(),
        "delivery did not clear held attachments"
    );
    assert_eq!(
        server.listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
#[test]
fn upload_wanted_only() {
    for (count, status) in [(1, 200), (2, 409), (1, 400)] {
        let (server, c, id) = queued(count);
        c.hold_worker(false);
        answer(server.request().0, 200, &wanted(&id));
        answer(put(&server, &c, &id), status, "");
        finished(&server, &c);
    }
}
#[test]
fn discard_unwanted() {
    for (status, body) in [
        (200, "{}"),
        (200, "bad"),
        (200, r#"{"attachments":{}}"#),
        (200, r#"{"attachments":[{"id":"ID","token":""}]}"#),
        (200, r#"{"attachments":[{"id":"ID","token":"a\nb"}]}"#),
        (200, &wanted("unknown")),
        (400, &wanted("ID")),
        (200, &format!("{}{}", wanted("ID"), " ".repeat(65536))),
    ] {
        let (server, c, id) = queued(1);
        c.hold_worker(false);
        answer(server.request().0, status, &body.replace("ID", &id));
        finished(&server, &c);
    }
}

#[test]
fn upload_retries_after_backoff() {
    let (server, c, id) = queued(1);
    c.hold_worker(false);
    answer(server.request().0, 200, &wanted(&id));
    let first = put(&server, &c, &id);
    let start = Instant::now();
    answer(first, 503, "");
    let second = put(&server, &c, &id);
    assert!(start.elapsed() >= Duration::from_millis(790));
    answer(second, 200, "");
    finished(&server, &c);
}

#[test]
fn upload_stops_after_five_failures() {
    let (server, c, id) = queued(1);
    c.hold_worker(false);
    answer(server.request().0, 200, &wanted(&id));
    for (i, status) in [429, 503, 503, 503].into_iter().enumerate() {
        let socket = put(&server, &c, &id);
        c.hold_worker(true);
        let before = Instant::now();
        answer(socket, status, "");
        let due = c.shared().advance_upload(&id, i as u32 + 1);
        // The worker scheduled the retry between the response and observation.
        assert!(due >= before + Duration::from_millis(800 << i));
        assert!(due <= Instant::now() + Duration::from_millis(1200 << i));
        c.hold_worker(false);
    }
    answer(put(&server, &c, &id), 503, "");
    finished(&server, &c);
}

#[test]
fn retried_batch_keeps_log() {
    let (server, c, id) = queued(1);
    c.hold_worker(false);
    let (socket, body) = server.request();
    c.hold_worker(true);
    answer(socket, 503, "");
    let shared = c.shared();
    let (mut state, timeout) = shared
        .changed
        .wait_timeout_while(shared.state.lock().unwrap(), Duration::from_secs(3), |s| {
            s.queue.outbox.front().is_some_and(|b| b.attempts == 0)
        })
        .unwrap();
    assert!(!timeout.timed_out());
    state.queue.outbox.front_mut().unwrap().due = Instant::now();
    drop(state);
    c.hold_worker(false);
    let (socket, retried) = server.request();
    assert_eq!(retried, body);
    answer(socket, 200, &wanted(&id));
    answer(put(&server, &c, &id), 200, "");
    finished(&server, &c);
}

#[test]
fn expiry_during_failed_upload_discards_log() {
    let (server, c, id) = queued(1);
    c.hold_worker(false);
    answer(server.request().0, 200, &wanted(&id));
    let socket = put(&server, &c, &id);
    // Prevent the next worker iteration from cleaning up an expired retry.
    c.hold_worker(true);
    c.shared()
        .held
        .lock()
        .unwrap()
        .get_mut(&id)
        .unwrap()
        .captured -= Duration::from_secs(86400);
    answer(socket, 503, "");
    finished(&server, &c);
    c.hold_worker(false);
}

#[test]
fn clear_during_upload() {
    for clear in [Client::reset, Client::opt_out] {
        let (server, c, id) = queued(1);
        c.hold_worker(false);
        answer(server.request().0, 200, &wanted(&id));
        let socket = put(&server, &c, &id);
        clear(&c);
        answer(socket, 503, "");
        c.opt_in();
        c.track("marker", Properties::new(), None);
        answer(server.request().0, 200, "{}");
        finished(&server, &c);
    }
}
#[test]
fn expired_log_is_never_uploaded() {
    let (server, c, id) = queued(1);
    c.shared()
        .held
        .lock()
        .unwrap()
        .get_mut(&id)
        .unwrap()
        .captured -= Duration::from_secs(86400);
    c.hold_worker(false);
    answer(server.request().0, 200, &wanted(&id));
    finished(&server, &c);
}
#[test]
fn eviction_discards_log() {
    for flush_at in [1, 500] {
        let mut server = Server::new();
        server.options.attach_logs = true;
        server.options.max_queued_events = 100;
        server.options.flush_at = flush_at;
        let c = server.client();
        c.hold_worker(true);
        c.record_log("sample");
        c.capture_unhandled_with("error", "", vec![], Properties::new());
        assert_eq!(c.shared().held.lock().unwrap().len(), 1);
        {
            let state = c.shared().state.lock().unwrap();
            let q = &state.queue;
            if flush_at == 1 {
                assert_eq!(q.outbox.front().unwrap().attachment_ids.len(), 1);
                assert!(q.pending.is_empty());
            } else {
                assert!(q.outbox.is_empty());
                assert_eq!(q.pending.len(), 1);
            }
        }
        for _ in 0..100 {
            c.track("marker", Properties::new(), None);
        }
        assert!(c.shared().held.lock().unwrap().is_empty());
        c.opt_out(); // Clear marker events before shutdown with the worker held.
    }
}

use std::{fs, process::Command};
const CHILD: &str = "DUCKPANEL_LOG_CHILD";

#[test]
fn panic_log_child() {
    if let Ok(mode) = std::env::var(CHILD) {
        let review = mode.clone();
        let calls = AtomicU32::new(0);
        let c = Client::new(
            "a&b",
            Options {
                endpoint: "http://127.0.0.1:0".into(),
                storage_directory: Some(std::env::var_os("LOG_DIR").unwrap().into()),
                capture_errors: true,
                attach_logs: mode != "off",
                attach_screenshot: mode == "fatal",
                before_attachment: Some(Arc::new(move |_| match review.as_str() {
                    "after_veto" => calls.fetch_add(1, Ordering::Relaxed) >= 10,
                    "panic" => panic!("review"),
                    "veto" => false,
                    _ => true,
                })),
                ..Default::default()
            },
        )
        .unwrap();
        if mode == "fatal" {
            c.set_screenshot_source(Some(Arc::new(|_| std::process::exit(43))));
        }
        c.record_log("first\nsecond");
        if mode == "after_veto" {
            for i in 0..10 {
                assert!(
                    thread::spawn(move || panic!("rejected {i}"))
                        .join()
                        .is_err()
                );
            }
        }
        let _lock = (mode == "busy").then(|| c.shared().logs.lock().unwrap());
        assert!(thread::spawn(|| panic!("failure")).join().is_err());
        std::process::exit(42);
    }
}

fn restart(mode: &str) {
    let mut server = Server::new();
    server.listener.set_nonblocking(true).unwrap();
    let dir = server.options.storage_directory.clone().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .arg("panic_log_child")
        .env(CHILD, mode)
        .env("LOG_DIR", &dir)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(42));
    let journal = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().unwrap() == "journal")
        .unwrap();
    let journal_text = fs::read_to_string(&journal).unwrap();
    let mut entry: Value = serde_json::from_str(journal_text.lines().last().unwrap()).unwrap();
    if mode == "after_veto" {
        assert!(entry["event"].get("log_id").is_some());
        fs::write(&journal, format!("{entry}\n")).unwrap();
    }
    assert_eq!(entry["event"]["props"]["$fatal"], true);
    let file = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().unwrap() == "gz");
    assert_eq!(
        file.is_some(),
        !matches!(mode, "off" | "busy" | "panic" | "veto"),
        "{mode}"
    );
    server.options.attach_logs = mode != "disabled";
    server.options.opt_out_by_default = mode == "out";
    if matches!(mode, "disabled" | "out") {
        entry["event"]["props"]["$attachments"] = serde_json::json!([{"id":"stale"}]);
        fs::write(&journal, format!("{entry}\n")).unwrap();
    }
    match mode {
        "missing" => fs::remove_file(file.as_ref().unwrap()).unwrap(),
        "old" => {
            entry["event"]["time"] = 1.into();
            entry["event"]["props"]["$attachments"] = serde_json::json!([{}]);
            fs::write(&journal, format!("{entry}\n")).unwrap()
        }
        "orphan" => fs::write(&journal, []).unwrap(),
        "legacy" => {
            fs::write(journal.with_extension("json"),r#"{"distinct_id":"id","pending":[{"event":"snapshot","time":1,"distinct_id":"id","props":{}}],"outbox":[],"dropped":0}"#).unwrap();
            fs::write(&journal,concat!(r#"{"seq":1,"event":{"event":"journal","time":2,"distinct_id":"id","props":{}}}"#,"\n")).unwrap();
        }
        _ => {}
    }
    let c = server.client();
    if mode == "out" {
        assert_eq!(c.shared().state.lock().unwrap().queue.len(), 0);
        let saved: Value =
            serde_json::from_slice(&fs::read(journal.with_extension("json")).unwrap()).unwrap();
        assert_eq!(saved["pending"], serde_json::json!([]));
    }
    if !matches!(mode, "out" | "orphan") {
        let (socket, bytes) = server.request();
        let body: Value = serde_json::from_reader(GzDecoder::new(bytes.as_slice())).unwrap();
        let event = &body["events"][0];
        assert!(
            body["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e.get("log_id").is_none())
        );
        if mode == "legacy" {
            assert_eq!(event["event"], "snapshot");
            assert_eq!(body["events"][1]["event"], "journal");
        } else {
            assert_eq!(event["props"]["$fatal"], true);
        }
        let p = event["props"].as_object().unwrap();
        if matches!(
            mode,
            "fatal" | "upload" | "reset" | "opt_out" | "after_veto"
        ) {
            assert_eq!(log(&c, p), "first\nsecond");
            let id = p["$attachments"][0]["id"].as_str().unwrap();
            if mode == "reset" {
                c.reset()
            } else if mode == "opt_out" {
                c.opt_out()
            }
            let response = if matches!(mode, "after_veto" | "fatal") {
                "{}".to_owned()
            } else {
                wanted(id)
            };
            answer(socket, 200, &response);
            if mode == "upload" {
                answer(put(&server, &c, id), 200, "");
            }
        } else {
            assert!(!p.contains_key("$attachments"));
            answer(socket, 200, "{}");
        }
    }
    finished(&server, &c);
    assert!(!file.is_some_and(|p| p.exists()), "{mode}");
}

#[test]
fn panic_log_after_veto() {
    restart("after_veto");
}

#[test]
fn panic_log_upload() {
    restart("upload");
}

#[test]
fn panic_log_off() {
    restart("off");
}

#[test]
fn panic_log_busy() {
    restart("busy");
}

#[test]
fn panic_log_panic() {
    restart("panic");
}

#[test]
fn panic_log_veto() {
    restart("veto");
}

#[test]
fn panic_log_disabled() {
    restart("disabled");
}

#[test]
fn panic_log_out() {
    restart("out");
}

#[test]
fn panic_log_old() {
    restart("old");
}

#[test]
fn panic_log_missing() {
    restart("missing");
}

#[test]
fn panic_log_reset() {
    restart("reset");
}

#[test]
fn panic_log_opt_out() {
    restart("opt_out");
}

#[test]
fn panic_log_orphan() {
    restart("orphan");
}

#[test]
fn panic_log_legacy() {
    restart("legacy");
}

fn linked(count: usize) -> (Server, Vec<PathBuf>) {
    let mut server = Server::new();
    server.options.attach_logs = true;
    let store = Store::open(server.options.storage_directory.clone(), "a&b").unwrap();
    let mut paths = Vec::new();
    for i in 1..=count {
        let id = Uuid::new_v4();
        let path = store.log_path(id);
        fs::write(&path, crate::queue::gzip(b"saved").unwrap()).unwrap();
        paths.push(path);
        store
            .append(
                i as u64,
                &Event {
                    event: "$error".into(),
                    time: now(),
                    distinct_id: "id".into(),
                    props: Properties::from_iter([("$fatal".into(), true.into())]),
                    ttl_days: None,
                    log_id: Some(id.to_string()),
                },
            )
            .unwrap();
    }
    (server, paths)
}
fn restored(server: &Server) -> (Client, TcpStream, String, Vec<u8>) {
    let c = server.client();
    let (socket, bytes) = server.request();
    let body: Value = serde_json::from_reader(GzDecoder::new(bytes.as_slice())).unwrap();
    let event = &body["events"][0];
    assert!(event.get("log_id").is_none());
    let props = event["props"].as_object().unwrap();
    assert_eq!(log(&c, props), "saved");
    (
        c,
        socket,
        props["$attachments"][0]["id"].as_str().unwrap().into(),
        bytes,
    )
}

#[test]
fn restored_log_survives_shutdown_before_upload() {
    let (server, paths) = linked(1);
    let (c, socket, id, body) = restored(&server);
    c.hold_worker(true);
    answer(socket, 503, "");
    let shared = c.shared();
    let (mut state, timeout) = shared
        .changed
        .wait_timeout_while(shared.state.lock().unwrap(), Duration::from_secs(3), |s| {
            s.queue.outbox[0].attempts == 0
        })
        .unwrap();
    assert!(!timeout.timed_out());
    state.queue.outbox[0].due = Instant::now() + Duration::from_secs(3600);
    drop(state);
    let worker = c.0.0.clone();
    drop(c);
    let start = Instant::now();
    while Arc::strong_count(&worker) > 1 {
        assert!(start.elapsed() < Duration::from_secs(3));
        thread::yield_now();
    }
    drop(worker);
    assert!(paths[0].exists());
    let (c, socket, relisted, retry) = restored(&server);
    assert_eq!(body, retry);
    assert_eq!(id, relisted);
    answer(socket, 200, &wanted(&id));
    answer(put(&server, &c, &id), 200, "");
    finished(&server, &c);
    assert!(!paths[0].exists());
}

#[test]
fn restore_caps_count_and_keeps_links_private() {
    let (server, paths) = linked(12);
    let c = server.client();
    let (socket, bytes) = server.request();
    let body: Value = serde_json::from_reader(GzDecoder::new(bytes.as_slice())).unwrap();
    let events = body["events"].as_array().unwrap();
    assert_eq!(events.len(), 12);
    for (i, event) in events.iter().enumerate() {
        assert!(event.get("log_id").is_none());
        assert_eq!(event["props"].get("$attachments").is_some(), i < 10);
        assert_eq!(paths[i].exists(), i < 10);
    }
    answer(socket, 200, "{}");
    finished(&server, &c);
    assert!(paths.iter().all(|p| !p.exists()));
}

#[test]
fn restore_rejects_full_props_invalid_ids_and_oversize() {
    let (server, mut paths) = linked(4);
    let store = Store::open(server.options.storage_directory.clone(), "a&b").unwrap();
    let mut q = store.load(&|m| panic!("{m}")).unwrap();
    q.pending[0]
        .props
        .extend((0..254).map(|i| (i.to_string(), true.into())));
    let nil = store.log_path(Uuid::nil());
    fs::rename(&paths[1], &nil).unwrap();
    paths[1] = nil;
    q.pending[1].log_id = Some(Uuid::nil().to_string());
    for (path, size) in paths[2..].iter().zip([262145, 5242881]) {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(size)
            .unwrap();
    }
    let held = attachments::restore(Some(&store), &mut q, true);
    for (event, path) in q.pending.iter().zip(paths) {
        assert!(!event.props.contains_key("$attachments"), "{path:?}");
        assert!(!path.exists());
    }
    assert!(held.is_empty());
}

#[test]
fn restored_log_deleted_on_batch_rejection_or_unnamed_answer() {
    for status in [400, 200] {
        let (server, paths) = linked(1);
        let (c, socket, _, _) = restored(&server);
        answer(socket, status, &wanted("other"));
        finished(&server, &c);
        assert!(!paths[0].exists());
    }
}

#[test]
fn restored_log_deleted_on_conflict_or_retry_limit() {
    for status in [409, 503] {
        let (server, paths) = linked(1);
        let (c, socket, id, _) = restored(&server);
        answer(socket, 200, &wanted(&id));
        if status == 503 {
            for i in 1..5 {
                let socket = put(&server, &c, &id);
                c.hold_worker(true);
                answer(socket, status, "");
                c.shared().advance_upload(&id, i);
                assert!(paths[0].exists());
                c.hold_worker(false);
            }
        }
        answer(put(&server, &c, &id), status, "");
        finished(&server, &c);
        assert!(!paths[0].exists());
    }
}

#[test]
fn restored_log_deleted_on_expiry() {
    let (server, paths) = linked(1);
    let (c, socket, id, _) = restored(&server);
    c.shared()
        .held
        .lock()
        .unwrap()
        .get_mut(&id)
        .unwrap()
        .captured -= Duration::from_secs(86400);
    answer(socket, 200, &wanted(&id));
    finished(&server, &c);
    assert!(!paths[0].exists());
}

fn shots() -> Options {
    Options {
        attach_screenshot: true,
        ..identity_tests::options()
    }
}
fn source(c: &Client, format: &'static str, size: usize, retry: Option<usize>, masking: bool) {
    c.set_screenshot_source(Some(Arc::new(move |request| {
        let image = if request.mask() && !masking {
            None
        } else {
            fit_screenshot(|step| Some(vec![1; if step == 0 { size } else { retry? }])).map(
                |bytes| Screenshot {
                    bytes,
                    content_type: format,
                },
            )
        };
        request.complete(image)
    })));
}
fn camera(o: Options) -> Client {
    let c = client(o);
    source(&c, "image/png", 1000, None, true);
    c
}
fn listed(p: &Properties, size: usize) -> String {
    let list = &p["$attachments"];
    let id = list[0]["id"].as_str().unwrap();
    assert_eq!(Uuid::parse_str(id).unwrap().get_version_num(), 4);
    assert_eq!(
        list[0],
        serde_json::json!({"id":id,"kind":"screenshot","bytes":size})
    );
    id.into()
}
fn absent(p: &Properties) {
    assert!(!p.contains_key("$attachments"))
}
#[test]
fn screenshot_default_off() {
    absent(&report(&camera(identity_tests::options()), false, "off"))
}
#[test]
fn screenshot_listed_synchronously() {
    let c = camera(shots());
    c.screen("Home");
    let p = report(&c, false, "listed");
    listed(&p, 1000);
    assert_eq!(p["$attachments"].as_array().unwrap().len(), 1);
}
#[test]
fn screenshot_eligibility() {
    let clock = Arc::new(AtomicU32::new(0));
    let t = clock.clone();
    let c = camera(Options {
        monotonic_clock: Some(Arc::new(move || t.load(Ordering::Relaxed) as f64)),
        ..shots()
    });
    absent(&report(&c, true, "handled"));
    listed(&report(&c, false, "first"), 1000);
    absent(&report(&c, false, "second"));
    clock.store(1999, Ordering::Relaxed);
    absent(&report(&c, false, "third"));
    clock.store(2000, Ordering::Relaxed);
    listed(&report(&c, false, "fourth"), 1000);
}
#[test]
fn screenshot_handled_all() {
    listed(
        &report(
            &camera(Options {
                attach_on: AttachOn::All,
                ..shots()
            }),
            true,
            "all",
        ),
        1000,
    );
}
#[test]
fn screenshot_pages() {
    for (screen, allowed) in [
        (None, false),
        (Some("Checkout"), false),
        (Some("checkout"), true),
        (Some("Checkout2"), true),
        (Some("/settings/profile"), false),
        (Some("/settings/a/b"), false),
        (Some("/settings/"), false),
        (Some("/settings"), true),
        (Some("Home"), true),
    ] {
        let c = camera(Options {
            no_screenshot_on: vec!["Checkout".into(), "/settings/*".into()],
            ..shots()
        });
        if let Some(name) = screen {
            c.screen(name)
        }
        assert_eq!(
            report(&c, false, "page").contains_key("$attachments"),
            allowed,
            "{screen:?}"
        );
    }
}
#[test]
fn screenshot_marker() {
    let c = camera(shots());
    c.set_no_capture(true);
    absent(&report(&c, false, "hidden"));
    c.set_no_capture(false);
    listed(&report(&c, false, "visible"), 1000);
}
#[test]
fn screenshot_mask_unavailable() {
    let c = client(shots());
    source(&c, "image/png", 1000, None, false);
    absent(&report(&c, false, "mask"));
}
#[test]
fn screenshot_mask_disabled() {
    let c = client(Options {
        mask: false,
        ..shots()
    });
    source(&c, "image/png", 1000, None, false);
    listed(&report(&c, false, "mask"), 1000);
}
#[test]
fn screenshot_mask_failure_keeps_log() {
    let c = client(Options {
        attach_logs: true,
        ..shots()
    });
    source(&c, "image/png", 1000, None, false);
    c.record_log("sample");
    assert_eq!(log(&c, &report(&c, false, "mask")), "sample");
}
#[test]
fn screenshot_veto() {
    let (tx, rx) = std::sync::mpsc::channel();
    let c = camera(Options {
        before_attachment: Some(Arc::new(move |i| {
            tx.send((
                i.kind,
                i.screen_name.clone(),
                i.error_type.clone(),
                i.handled,
                i.fatal,
                i.lines.clone(),
            ))
            .unwrap();
            false
        })),
        ..shots()
    });
    c.screen("Home");
    absent(&report(&c, false, "veto"));
    assert_eq!(
        rx.try_recv().unwrap(),
        (
            AttachmentKind::Screenshot,
            Some("Home".into()),
            "veto".into(),
            false,
            false,
            None
        )
    );
}
#[test]
fn screenshot_invalid_format() {
    let c = client(shots());
    source(&c, "image/gif", 1000, None, true);
    absent(&report(&c, false, "bad"));
}
#[test]
fn screenshot_too_large() {
    let c = client(shots());
    source(&c, "image/png", 409600, Some(358400), true);
    absent(&report(&c, false, "large"));
}
fn capture(c: &Client) {
    c.capture_unhandled_with("picture", "", vec![], Properties::new());
}
fn waiting(c: &Client) -> ScreenshotRequest {
    let (tx, rx) = std::sync::mpsc::channel();
    c.set_screenshot_source(Some(Arc::new(move |r| tx.send(r).unwrap())));
    capture(c);
    rx.try_recv().unwrap()
}
fn image() -> Option<Screenshot> {
    Some(Screenshot {
        content_type: "image/webp",
        bytes: vec![1],
    })
}
#[test]
fn screenshot_cross_thread() {
    let c = client(shots());
    c.hold_worker(true);
    let r = waiting(&c);
    assert_eq!(c.shared().state.lock().unwrap().queue.len(), 0);
    thread::spawn(move || r.complete(image())).join().unwrap();
    listed(
        &c.shared()
            .state
            .lock()
            .unwrap()
            .queue
            .pending
            .pop_back()
            .unwrap()
            .props,
        1,
    );
    c.hold_worker(false);
}
#[test]
fn screenshot_reset_waiting() {
    let c = client(shots());
    c.hold_worker(true);
    let id = c.distinct_id();
    let r = waiting(&c);
    c.reset();
    r.complete(image());
    let e = c
        .shared()
        .state
        .lock()
        .unwrap()
        .queue
        .pending
        .pop_back()
        .unwrap();
    assert_eq!(e.distinct_id, id);
    absent(&e.props);
    assert!(c.shared().held.lock().unwrap().is_empty());
    c.hold_worker(false);
}
#[test]
fn screenshot_opt_out_waiting() {
    let c = client(Options {
        attach_logs: true,
        ..shots()
    });
    c.record_log("private");
    let r = waiting(&c);
    assert_eq!(c.shared().held.lock().unwrap().len(), 1);
    c.opt_out();
    r.complete(image());
    assert_eq!(c.shared().state.lock().unwrap().queue.len(), 0);
    assert!(c.shared().held.lock().unwrap().is_empty());
    c.opt_in();
    c.track("after", Properties::new(), None);
    let events = c.shared().state.lock().unwrap().queue.pending.clone();
    assert_eq!(events[0].props["$session_start"], true);
}
#[test]
fn screenshot_panicking_source() {
    let c = client(shots());
    c.set_screenshot_source(Some(Arc::new(|_| panic!("source"))));
    absent(&report(&c, false, "panic"));
}
#[test]
fn screenshot_fatal_never_calls_source() {
    restart("fatal")
}
#[test]
fn screenshot_hang() {
    let c = camera(shots());
    c.hold_worker(true);
    c.record_hang(2500.);
    let e = c
        .shared()
        .state
        .lock()
        .unwrap()
        .queue
        .pending
        .pop_back()
        .unwrap();
    assert_eq!(e.event, "$hang");
    absent(&e.props);
    assert!(c.shared().held.lock().unwrap().is_empty());
    c.hold_worker(false);
}
fn batch(server: &Server) -> (TcpStream, Properties) {
    let (socket, bytes) = server.request();
    let body: Value = serde_json::from_reader(GzDecoder::new(bytes.as_slice())).unwrap();
    assert_eq!(body["events"][0]["event"], "$error");
    (
        socket,
        body["events"][0]["props"].as_object().unwrap().clone(),
    )
}
#[test]
fn screenshot_deadline() {
    let mut server = Server::new();
    server.options.attach_screenshot = true;
    server.options.flush_at = 1;
    let c = server.client();
    let start = Instant::now();
    let r = waiting(&c);
    let (socket, p) = batch(&server);
    assert!(start.elapsed() >= Duration::from_secs(1));
    absent(&p);
    r.complete(image());
    answer(socket, 200, "{}");
    finished(&server, &c);
}
fn interrupt_wait(action: fn(&Client)) {
    let mut server = Server::new();
    server.options.attach_screenshot = true;
    let c = server.client();
    let r = waiting(&c);
    let other = c.clone();
    let task = thread::spawn(move || action(&other));
    let (socket, p) = batch(&server);
    absent(&p);
    r.complete(image());
    answer(socket, 200, "{}");
    task.join().unwrap();
    finished(&server, &c);
}
#[test]
fn screenshot_flush_waiting() {
    interrupt_wait(|c| assert!(c.flush()))
}
#[test]
fn screenshot_background_waiting() {
    interrupt_wait(Client::background)
}
fn picture_batch(logs: bool, retry: Option<usize>, want: bool) -> (Server, Client, String) {
    let mut server = Server::new();
    server.options.attach_screenshot = true;
    server.options.attach_logs = logs;
    server.options.flush_at = 1;
    let c = server.client();
    c.record_log("sample");
    source(
        &c,
        "image/png",
        if retry.is_some() { 409600 } else { 1000 },
        retry,
        true,
    );
    capture(&c);
    let (socket, p) = batch(&server);
    let id = listed(&p, retry.unwrap_or(1000));
    if logs {
        assert_eq!(p["$attachments"][1]["kind"], "log");
    }
    answer(socket, 200, &if want { wanted(&id) } else { "{}".into() });
    (server, c, id)
}
fn png(server: &Server, id: &str, len: usize) -> TcpStream {
    let (socket, bytes) = server.receive_type(
        &format!("PUT /v1/attachments/{id}?key=a%26b "),
        Some(&format!("t-{id}")),
        "image/png",
    );
    assert_eq!(bytes, vec![1; len]);
    socket
}
#[test]
fn screenshot_unwanted() {
    let (s, c, _) = picture_batch(false, None, false);
    finished(&s, &c)
}
#[test]
fn screenshot_wanted_only() {
    let (s, c, id) = picture_batch(true, None, true);
    answer(png(&s, &id, 1000), 200, "");
    finished(&s, &c)
}
#[test]
fn screenshot_reencoded() {
    let (s, c, id) = picture_batch(false, Some(204800), true);
    answer(png(&s, &id, 204800), 200, "");
    finished(&s, &c)
}
#[test]
fn screenshot_conflict() {
    let (s, c, id) = picture_batch(false, None, true);
    answer(png(&s, &id, 1000), 409, "");
    finished(&s, &c)
}
#[test]
fn screenshot_retry() {
    let (s, c, id) = picture_batch(false, None, true);
    let socket = png(&s, &id, 1000);
    c.hold_worker(true);
    let start = Instant::now();
    answer(socket, 503, "");
    assert!(c.shared().advance_upload(&id, 1) >= start + Duration::from_millis(800));
    c.hold_worker(false);
    answer(png(&s, &id, 1000), 200, "");
    finished(&s, &c)
}
fn delete_picture(clear: fn(&Client)) {
    let (s, c, id) = picture_batch(false, None, true);
    let socket = png(&s, &id, 1000);
    c.hold_worker(true);
    drop(socket);
    c.shared().advance_upload(&id, 1);
    clear(&c);
    c.hold_worker(false);
    finished(&s, &c)
}
#[test]
fn screenshot_reset_deletes() {
    delete_picture(Client::reset)
}
#[test]
fn screenshot_opt_out_deletes() {
    delete_picture(Client::opt_out)
}

#[test]
fn screenshot_close_waiting() {
    let mut server = Server::new();
    server.options.attach_screenshot = true;
    let c = server.client();
    let r = waiting(&c);
    let task = thread::spawn(move || drop(c));
    let (socket, p) = batch(&server);
    absent(&p);
    answer(socket, 200, "{}");
    task.join().unwrap();
    r.complete(image());
}
#[test]
fn screenshot_missing_source_warns_once() {
    let (tx, rx) = std::sync::mpsc::channel();
    let c = client(Options {
        logger: Arc::new(move |m| tx.send(m.to_owned()).unwrap()),
        ..shots()
    });
    for _ in 0..2 {
        absent(&report(&c, false, "missing"))
    }
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        ["duckpanel: screenshots are not available here"]
    );
}
#[test]
fn screenshot_veto_panic_warns_once() {
    let (tx, rx) = std::sync::mpsc::channel();
    let c = camera(Options {
        before_attachment: Some(Arc::new(|_| panic!("review"))),
        logger: Arc::new(move |m| tx.send(m.to_owned()).unwrap()),
        ..shots()
    });
    for _ in 0..2 {
        absent(&report(&c, false, "panic"))
    }
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        ["duckpanel: before_attachment failed"]
    );
}
#[test]
fn screenshot_declined_attempt_consumes_window() {
    let c = client(Options {
        monotonic_clock: Some(Arc::new(|| 0.)),
        ..shots()
    });
    c.set_screenshot_source(Some(Arc::new(|r| r.complete(None))));
    absent(&report(&c, false, "none"));
    source(&c, "image/jpeg", 1, None, true);
    absent(&report(&c, false, "next"));
}
#[test]
fn screenshot_full_props_keep_log() {
    let c = client(Options {
        attach_logs: true,
        ..shots()
    });
    c.record_log("line");
    let mut p = report(&c, false, "full");
    c.shared().state.lock().unwrap().trail.clear();
    p.insert("pad".into(), "".into());
    c.register(Properties::from_iter([(
        "pad".into(),
        "x".repeat(errors::MAX - errors::size(&p)).into(),
    )]));
    source(&c, "image/jpeg", 1, None, true);
    let p = report(&c, false, "full");
    assert_eq!(log(&c, &p), "line");
    assert_eq!(c.shared().held.lock().unwrap().len(), 2);
}
#[test]
fn screenshot_veto_switches_to_private_screen() {
    let target = Arc::new(std::sync::OnceLock::<Weak<Handle>>::new());
    let weak = target.clone();
    let c = camera(Options {
        no_screenshot_on: vec!["private".into()],
        before_attachment: Some(Arc::new(move |_| {
            Client(weak.get().unwrap().upgrade().unwrap()).screen("private");
            true
        })),
        ..shots()
    });
    target.set(Arc::downgrade(&c.0)).unwrap();
    c.screen("Home");
    absent(&report(&c, false, "changed"));
}

#[test]
fn screenshot_log_takes_last_slot() {
    let c = client(Options {
        attach_logs: true,
        ..shots()
    });
    c.record_log("sample");
    for i in 0..9 {
        report(&c, false, &i.to_string());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    c.set_screenshot_source(Some(Arc::new(move |r| {
        tx.send(()).unwrap();
        r.complete(image())
    })));
    assert_eq!(log(&c, &report(&c, false, "last")), "sample");
    assert!(rx.try_recv().is_err());
    assert_eq!(c.shared().held.lock().unwrap().len(), 10);
}
#[test]
fn screenshot_non_finite_clock() {
    let c = camera(Options {
        monotonic_clock: Some(Arc::new(|| f64::NAN)),
        ..shots()
    });
    absent(&report(&c, false, "clock"));
}
#[test]
fn screenshot_rejects_direct_oversize_or_empty() {
    for size in [0, 307201] {
        let c = client(shots());
        c.set_screenshot_source(Some(Arc::new(move |r| {
            r.complete(Some(Screenshot {
                content_type: "image/jpeg",
                bytes: vec![1; size],
            }))
        })));
        absent(&report(&c, false, "size"));
        assert!(c.shared().held.lock().unwrap().is_empty());
    }
}

#[test]
fn session_mark_reserved_while_waiting_for_screenshot() {
    let target = Arc::new(std::sync::OnceLock::<Weak<Handle>>::new());
    let weak = target.clone();
    let c = client(Options {
        before_attachment: Some(Arc::new(move |_| {
            Client(weak.get().unwrap().upgrade().unwrap()).track("review", Properties::new(), None);
            true
        })),
        ..shots()
    });
    target.set(Arc::downgrade(&c.0)).unwrap();
    c.hold_worker(true);
    let request = waiting(&c);
    c.track("during", Properties::new(), None);
    request.complete(image());
    let events = c.shared().state.lock().unwrap().queue.pending.clone();
    c.hold_worker(false);
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].event, "review");
    assert_eq!(events[1].event, "during");
    assert!(!events[0].props.contains_key("$session_start"));
    assert!(!events[1].props.contains_key("$session_start"));
    assert_eq!(events[2].event, "$error");
    assert_eq!(events[2].props["$session_start"], true);
}
