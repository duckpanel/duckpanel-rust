use super::*;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

pub(crate) struct Server {
    pub(crate) listener: TcpListener,
    pub(crate) options: Options,
}
impl Server {
    pub(crate) fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("test-{}", listener.local_addr().unwrap().port()));
        fs::create_dir_all(&directory).unwrap();
        Self {
            options: Options {
                endpoint: format!("http://{}/", listener.local_addr().unwrap()),
                storage_directory: Some(directory),
                ..Default::default()
            },
            listener,
        }
    }
    pub(crate) fn client(&self) -> Client {
        Client::new("a&b", self.options.clone()).unwrap()
    }
    pub(crate) fn request(&self) -> (TcpStream, Vec<u8>) {
        self.request_at("/v1/batch")
    }
    fn request_at(&self, path: &str) -> (TcpStream, Vec<u8>) {
        self.receive(&format!("POST {path}?key=a%26b "), None)
    }
    pub(crate) fn receive(&self, line: &str, token: Option<&str>) -> (TcpStream, Vec<u8>) {
        self.receive_type(line, token, "text/plain")
    }
    pub(crate) fn receive_type(
        &self,
        line: &str,
        token: Option<&str>,
        mime: &str,
    ) -> (TcpStream, Vec<u8>) {
        let start = Instant::now();
        self.listener.set_nonblocking(true).unwrap();
        let mut socket = loop {
            match self.listener.accept() {
                Ok((s, _)) => break s,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && start.elapsed() < Duration::from_secs(5) =>
                {
                    thread::park_timeout(Duration::from_millis(2))
                }
                Err(e) => panic!("{e}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut lines = reader.by_ref().lines().map(Result::unwrap);
        assert!(lines.next().unwrap().starts_with(line));
        let headers: Vec<_> = lines
            .take_while(|l| !l.is_empty())
            .map(|l| {
                if l.to_ascii_lowercase().starts_with("authorization:") {
                    assert_eq!(
                        l.split_once(": ").unwrap().1,
                        format!("Bearer {}", token.unwrap())
                    );
                }
                l.to_ascii_lowercase()
            })
            .collect();
        if token.is_some() {
            assert!(headers.iter().any(|h| h.starts_with("authorization:")));
        }
        assert!(
            headers
                .iter()
                .any(|h| h == &format!("content-type: {mime}"))
        );
        assert!(!headers.iter().any(|h| h.starts_with("content-encoding:")));
        let size = headers
            .iter()
            .find_map(|h| h.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut body = vec![0; size];
        reader.read_exact(&mut body).unwrap();
        (socket, body)
    }
    fn answer(&self, status: u16) -> Vec<u8> {
        let (mut socket, bytes) = self.request();
        write!(
            socket,
            "HTTP/1.1 {status} test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        bytes
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        fs::remove_dir_all(self.options.storage_directory.as_ref().unwrap()).unwrap()
    }
}
fn body(b: &[u8]) -> Value {
    serde_json::from_reader(flate2::read::GzDecoder::new(b)).unwrap()
}
#[test]
fn concurrent_delivery_once() {
    let server = Server::new();
    let client = server.client();
    thread::scope(|s| {
        for i in 0..8 {
            let c = client.clone();
            s.spawn(move || {
                for j in 0..500 {
                    c.track(&format!("{}", 500 * i + j), Default::default(), None)
                }
            });
        }
        let mut ids = vec![];
        for _ in 0..80 {
            let b = body(&server.answer(200));
            let events = b["events"].as_array().unwrap();
            assert_eq!(events.len(), 50);
            for e in events {
                ids.push(e["event"].as_str().unwrap().parse::<usize>().unwrap())
            }
        }
        ids.sort();
        assert_eq!(ids, (0..4000).collect::<Vec<_>>());
    });
    assert!(client.flush());
}
#[test]
fn retry_timeout_and_restart() {
    let mut s = Server::new();
    s.options.flush_at = 1;
    s.options.request_timeout = Duration::from_millis(150);
    let c = s.client();
    c.track("test", Default::default(), None);
    let (_hung, first) = s.request();
    let start = Instant::now();
    assert_eq!(s.answer(429), first);
    assert!(start.elapsed() >= Duration::from_millis(800));
    assert!(c.flush());
    drop(c);
    let c = s.client();
    assert_eq!(s.answer(503), first);
    assert!(c.flush());
    drop(c);
    let c = s.client();
    assert_eq!(s.answer(400), first);
    assert!(c.flush());
    drop(c);
    let _c = s.client();
    assert!(s.listener.accept().is_err());
}
#[test]
fn stalled_request_does_not_block_tracking_or_allow_parallel_posts() {
    let mut s = Server::new();
    s.options.flush_at = 1;
    let c = s.client();
    c.track("first", Default::default(), None);
    let (mut held, _) = s.request();
    let (tx, rx) = mpsc::channel();
    let other = c.clone();
    thread::spawn(move || {
        other.track("second", Default::default(), None);
        tx.send(()).unwrap()
    });
    rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(s.listener.accept().is_err());
    write!(
        held,
        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    assert_eq!(body(&s.answer(200))["events"][0]["event"], "second");
}
#[test]
fn corrupt_state_clamps_ttl_timer_and_close() {
    let mut s = Server::new();
    let logs = Arc::new(Mutex::new(vec![]));
    let out = logs.clone();
    s.options.logger = Arc::new(move |l| out.lock().unwrap().push(l.to_owned()));
    s.options.flush_at = 501;
    s.options.max_queued_events = 0;
    s.options.flush_interval = Duration::ZERO;
    s.options.ttl = Some(json!({"days":4}));
    let c = s.client();
    drop(c);
    let file = fs::read_dir(s.options.storage_directory.as_ref().unwrap())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    for bad in ["{", "garbage"] {
        fs::write(&file, bad).unwrap();
        logs.lock().unwrap().clear();
        drop(s.client());
        assert_eq!(logs.lock().unwrap().len(), 4)
    }
    let c = s.client();
    c.hold_worker(true);
    logs.lock().unwrap().clear();
    for _ in 0..101 {
        c.track("test", Default::default(), None)
    }
    c.track("last", Default::default(), Some(json!(-1)));
    c.hold_worker(false);
    let b = body(&s.answer(200));
    assert_eq!(b["sdk"]["dropped"], 2);
    assert_eq!(b["events"][99]["ttl_days"], 4);
    assert_eq!(logs.lock().unwrap().len(), 1);
    c.wait_for_empty_outbox();
    c.track("close", Default::default(), None);
    let join = thread::spawn(move || drop(c));
    let b = body(&s.answer(200));
    assert!(b["sdk"].get("dropped").is_none());
    assert_eq!(b["events"][0]["event"], "close");
    join.join().unwrap();
}

#[test]
fn evict_whole_batches_even_during_send() {
    let mut s = Server::new();
    s.options.max_queued_events = 100;
    let c = s.client();
    for i in 0..50 {
        c.track(&i.to_string(), Default::default(), None);
    }
    let (mut held, _) = s.request();
    for i in 50..200 {
        c.track(&i.to_string(), Default::default(), None);
    }
    write!(
        held,
        "HTTP/1.1 503 retry\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    for start in [100, 150] {
        let b = body(&s.answer(204));
        assert_eq!(b["sdk"]["dropped"], 50);
        assert_eq!(b["events"][0]["event"], start.to_string());
    }
    assert!(c.flush());
}
#[test]
fn bounded_shutdown_preserves_stalled_work() {
    let mut s = Server::new();
    s.options.flush_at = 1;
    let c = s.client();
    c.track("saved", Default::default(), None);
    let (_held, first) = s.request();
    let start = Instant::now();
    drop(c);
    assert!(start.elapsed() < Duration::from_secs(6));
    let c = s.client();
    assert_eq!(s.answer(200), first);
    assert!(c.flush());
}
#[test]
fn retry_delays_are_capped_and_jittered() {
    for (attempt, base) in [(0, 1.), (1, 2.), (8, 256.), (9, 300.), (u32::MAX, 300.)] {
        let delay = crate::transport::backoff(attempt).as_secs_f64();
        assert!((base * 0.8..=base * 1.2).contains(&delay));
    }
}

#[test]
fn consent_cancels_in_flight_and_waiting_batches() {
    let mut server = Server::new();
    server.options.flush_at = 1;
    let c = server.client();
    c.track("old", Properties::new(), None);
    let (mut sock, _) = server.request();
    c.track("waiting", Properties::new(), None);
    c.opt_out();
    c.opt_in();
    c.track("fresh", Properties::new(), None);
    write!(
        sock,
        "HTTP/1.1 500 test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    assert_eq!(body(&server.answer(200))["events"][0]["event"], "fresh");
    assert!(c.flush());
    drop(c);
    let file = fs::read_dir(server.options.storage_directory.as_ref().unwrap())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(file).unwrap()).unwrap()["outbox"],
        json!([])
    );
}

#[test]
fn saved_ttl_and_startup_wipe() {
    let mut server = Server::new();
    server.options.flush_at = 1;
    let c = server.client();
    c.track("saved", Properties::new(), Some(json!({"weeks":1})));
    server.answer(500);
    assert!(c.flush());
    drop(c);
    server.options.ttl = Some(json!({"days":2}));
    let c = server.client();
    assert_eq!(body(&server.answer(500))["events"][0]["ttl_days"], 7);
    assert!(c.flush());
    drop(c);
    server.options.opt_out_by_default = true;
    let c = server.client();
    assert!(c.has_opted_out());
    c.opt_in();
    c.track("fresh", Properties::new(), None);
    assert_eq!(body(&server.answer(200))["events"][0]["event"], "fresh");
}

#[test]
fn gzip_small_batch_replays_identical_bytes() {
    let mut server = Server::new();
    server.options.flush_at = 1;
    let client = server.client();
    let props = json!({"message":"hello"});
    client.track("gzip", props.as_object().unwrap().clone(), None);
    let first = server.answer(503);
    assert!(first.starts_with(&[0x1f, 0x8b]));
    let decoded = body(&first);
    assert_eq!(decoded["events"][0]["event"], "gzip");
    assert_eq!(decoded["events"][0]["props"]["message"], "hello");
    assert_eq!(server.answer(200), first);
    assert!(client.flush());
}

#[test]
fn snapshot_removes_delivery_before_next_attempt() {
    let mut server = Server::new();
    server.options.flush_at = 1;
    let c = server.client();
    c.track("first", Properties::new(), None);
    c.track("second", Properties::new(), None);
    server.answer(200);
    let (mut socket, _) = server.request();
    let path = fs::read_dir(server.options.storage_directory.as_ref().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().unwrap() == "json")
        .unwrap();
    let q: crate::queue::Queue = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(q.outbox.len(), 1);
    assert_eq!(
        body(&q.outbox[0].body.bytes)["events"][0]["event"],
        "second"
    );
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
}

#[test]
fn panic_recovery() {
    const CHILD: &str = "DUCKPANEL_PANIC_DIR";
    if let Some(dir) = std::env::var_os(CHILD) {
        let mode = std::env::var("PANIC_CASE").unwrap();
        let dir = std::path::PathBuf::from(dir);
        let marker = dir.join("hook");
        let locked = mode == "locked";
        std::panic::set_hook(Box::new(move |info| {
            if info.payload().downcast_ref::<&str>() == Some(&"failure")
                || info.payload().is::<String>()
            {
                let _ = fs::write(&marker, "ran");
                if locked {
                    std::process::exit(42);
                }
            }
        }));
        let before_send: Option<Arc<dyn Fn(Properties) -> Option<Properties> + Send + Sync>> =
            match mode.as_str() {
                "edit" => Some(Arc::new(|mut p| {
                    p.insert("$error_message".into(), json!("edited"));
                    Some(p)
                })),
                "discard" => Some(Arc::new(|_| None)),
                "callback" => Some(Arc::new(|_| panic!("callback failed"))),
                _ => None,
            };
        let options = Options {
            endpoint: "http://127.0.0.1:0".into(),
            before_send,
            storage_directory: Some(dir),
            capture_errors: mode != "off",
            ..Default::default()
        };
        let c = Client::new("a&b", options.clone()).unwrap();
        let _second = (mode == "two").then(|| Client::new("second", options).unwrap());
        c.panic_test(mode == "locked");
        if mode == "limit" {
            for _ in 0..6 {
                let _ = std::panic::catch_unwind(|| panic!("failure"));
            }
            let _ = std::panic::catch_unwind(|| panic!("failure"));
            drop(c);
            std::process::exit(42);
        }
        if mode == "thread" {
            let _ = thread::spawn(|| panic!("{}", String::from("failure"))).join();
            drop(c);
            std::process::exit(42);
        }
        panic!("failure");
    }
    let mut sites = Vec::new();
    for mode in [
        "callback", "discard", "edit", "main", "thread", "locked", "off", "two", "limit",
    ] {
        let server = Server::new();
        let dir = server.options.storage_directory.as_ref().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["panic_recovery", "--test-threads=1"])
            .env(CHILD, dir)
            .env("PANIC_CASE", mode)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if start.elapsed() > Duration::from_secs(5) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timeout {mode}");
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(dir.join("hook").exists());
        let count = |key| {
            crate::storage::Store::open(Some(dir.clone()), key)
                .unwrap()
                .load(&|s| panic!("{s}"))
                .unwrap()
                .pending
                .len()
        };
        assert_eq!(count("second"), 0);
        if mode == "limit" {
            assert_eq!(count("a&b"), 6);
            continue;
        }
        let dropped = matches!(mode, "off" | "discard" | "callback");
        assert_eq!(count("a&b"), usize::from(!dropped), "{mode}");
        if dropped {
            continue;
        }
        let _client = server.client();
        let batch = body(&server.answer(200));
        let events = batch["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["event"], "$error");
        let p = &events[0]["props"];
        assert_eq!(p["$fatal"], true);
        assert_eq!(p["$handled"], false);
        assert_eq!(p["$mechanism"], "exception");
        assert_eq!(p["$error_type"], "panic");
        assert_eq!(
            p["$error_message"],
            if mode == "edit" { "edited" } else { "failure" }
        );
        assert_eq!(p["$environment"], "production");
        assert_eq!(p["$trail"].as_array().unwrap().is_empty(), mode == "locked");
        if matches!(mode, "main" | "thread") {
            let top = &p["$frames"][0];
            assert!(top["file"].as_str().unwrap().ends_with("delivery_tests.rs"));
            sites.push(top["line"].clone());
        }
    }
    assert_ne!(sites[0], sites[1]);
}

#[test]
fn endpoint_retry() {
    let mut server = Server::new();
    let mut bad = server.options.clone();
    bad.endpoint = "ftp://x".into();
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let log = warnings.clone();
    bad.logger = Arc::new(move |s| log.lock().unwrap().push(s.to_owned()));
    assert!(init("a&b", bad).is_none());
    assert!(current(|_| {}).is_none());
    assert_eq!(
        *warnings.lock().unwrap(),
        ["duckpanel: invalid endpoint; expected an http(s) base URL without query or fragment"]
    );
    server.options.endpoint.push_str("prefix/");
    let client = init("a&b", server.options.clone()).unwrap();
    assert!(current(|_| {}).is_some());
    client.track("event", Properties::new(), None);
    client.start_flush();
    let (mut socket, _) = server.request_at("/prefix/v1/batch");
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .unwrap();
    drop(client);
}

#[test]
fn reserved_track_names() {
    let server = Server::new();
    let c = server.client();
    for name in [
        "$error",
        "$timing",
        "$app_start",
        "$screen_load",
        "$web_vitals",
        "$hang",
        "$frame_stats",
        "$network_stats",
    ] {
        c.track(name, Properties::new(), None);
    }
    c.track("valid", Properties::new(), None);
    c.identify("u");
    let props = Properties::from_iter([("points".into(), json!(1))]);
    c.set_user_properties(props.clone());
    c.set_once(props);
    c.increment("points", None);
    c.capture_error(&std::io::Error::other("failure"), Properties::new());
    c.start_flush();
    let batch = body(&server.answer(200));
    let names: Vec<_> = batch["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["valid", "$identify", "$set", "$set_once", "$add", "$error"]
    );
    assert!(c.flush());
}
