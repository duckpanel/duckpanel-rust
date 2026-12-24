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
            Err("queue failed")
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

#[test]
fn panic_log_restart() {
    const CHILD: &str = "DUCKPANEL_LOG_CHILD";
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
    for mode in [
        "after_veto",
        "upload",
        "off",
        "busy",
        "panic",
        "veto",
        "disabled",
        "out",
        "old",
        "missing",
        "reset",
        "opt_out",
        "orphan",
        "legacy",
    ] {
        let mut server = Server::new();
        server.listener.set_nonblocking(true).unwrap();
        let dir = server.options.storage_directory.clone().unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .arg("panic_log_restart")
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
        if !matches!(mode, "out" | "orphan") {
            let (socket, bytes) = server.request();
            let body: Value = serde_json::from_reader(GzDecoder::new(bytes.as_slice())).unwrap();
            let event = &body["events"][0];
            assert!(event.get("log_id").is_none());
            if mode == "legacy" {
                assert_eq!(event["event"], "snapshot");
                assert_eq!(body["events"][1]["event"], "journal");
            } else {
                assert_eq!(event["props"]["$fatal"], true);
            }
            let p = event["props"].as_object().unwrap();
            if matches!(mode, "upload" | "reset" | "opt_out" | "after_veto") {
                assert_eq!(log(&c, p), "first\nsecond");
                let id = p["$attachments"][0]["id"].as_str().unwrap();
                if mode == "reset" {
                    c.reset()
                } else if mode == "opt_out" {
                    c.opt_out()
                }
                let response = if mode == "after_veto" {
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
}
