use super::*;
use crate::delivery_tests::Server;
use std::{fs, path::PathBuf};

const TIME: u64 = 1_700_000_000_123;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn n(v: u64) -> String {
    format!("{v:016x} ")
}
// The first write: header, context, the pc and its module.
fn first(version: &str, overflow: u64, context: &str) -> String {
    let header = [libc::SIGSEGV as u64, 2, 8, TIME, overflow].map(n).concat();
    format!(
        "duckpanel-native {version}\n{header}\n{context}\nF{}{}\nM{}{}{}{}{}:{}\n.\n",
        n(0x1_0000_1234),
        n(7),
        n(7),
        n(0x1_0000_0000),
        n(1),
        n(1),
        hex(b"game"),
        hex(&[0xab; 16]),
    )
}
// The second write: the walked frames and the modules not written yet.
fn second() -> String {
    format!(
        "F{}{}\nF{}{}\nM{}{}{}{}{}:\n.\n",
        n(0x1_0000_0042),
        n(7),
        n(0x2_0000_0010),
        n(9),
        n(9),
        n(0x2_0000_0000),
        n(0),
        n(1),
        hex(b"libfoo.dylib"),
    )
}
fn record(version: &str, overflow: u64, context: &str) -> Vec<u8> {
    (first(version, overflow, context) + &second()).into_bytes()
}
const CONTEXT: &str = r#"{"$screen_name":"Play","$session_id":"s1","$app_version":"2.0","$release":"r1","$environment":"staging","$trail":[{"t":1,"kind":"screen","message":"Play"}]}"#;

#[test]
fn parses_a_record() {
    let (time, p) = parse(&record("1", 0, CONTEXT)).unwrap();
    assert_eq!(time, TIME as i64);
    assert_eq!(p["$error_type"], "SIGSEGV");
    assert_eq!(p["$error_message"], "Invalid memory access");
    assert_eq!(p["$mechanism"], "signal");
    assert_eq!(
        (&p["$handled"], &p["$fatal"]),
        (&json!(false), &json!(true))
    );
    assert_eq!(p["$screen_name"], "Play");
    assert_eq!(p["$session_id"], "s1");
    assert_eq!(p["$app_version"], "2.0");
    assert_eq!(p["$release"], "r1");
    assert_eq!(p["$environment"], "staging");
    assert_eq!(p["$trail"][0]["message"], "Play");
    assert_eq!(
        p["$frames"],
        json!([
            {"kind":"native","addr":"0x100001234","module":0,"in_app":true},
            {"kind":"native","addr":"0x100000042","module":0,"in_app":true},
            {"kind":"native","addr":"0x200000010","module":1,"in_app":false}
        ])
    );
    let id = if cfg!(target_os = "macos") {
        "abababab-abab-abab-abab-abababababab".to_owned()
    } else {
        "ab".repeat(16)
    };
    assert_eq!(
        p["$modules"],
        json!([
            {"name":"game","base":"0x100000000","debug_id":id,"arch":"arm64"},
            {"name":"libfoo.dylib","base":"0x200000000","arch":"arm64"}
        ])
    );
    let (_, p) = parse(&record("1", 1, CONTEXT)).unwrap();
    assert_eq!(p["$error_message"], "Stack overflow");
}

#[test]
fn the_first_write_alone_gives_frame_zero() {
    let whole = record("1", 0, CONTEXT);
    let cut = whole.len() - 2;
    for bytes in [first("1", 0, CONTEXT).into_bytes(), whole[..cut].to_vec()] {
        let (_, p) = parse(&bytes).unwrap();
        assert_eq!(p["$error_type"], "SIGSEGV");
        assert_eq!(p["$frames"].as_array().unwrap().len(), 1);
        assert_eq!(p["$frames"][0]["addr"], "0x100001234");
        assert_eq!(p["$modules"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn missing_context_gives_an_empty_trail() {
    for context in ["", "{", r#"{"$trail":5,"$screen_name":3}"#] {
        let (_, p) = parse(&record("1", 0, context)).unwrap();
        assert_eq!(p["$trail"], json!([]));
        assert!(!p.contains_key("$screen_name"));
    }
}

#[test]
fn rejects_bad_records() {
    let good = record("1", 0, CONTEXT);
    let part = first("1", 0, CONTEXT).into_bytes();
    let mut magic = good.clone();
    magic[0] = b'D';
    let mut flag = good.clone();
    let at = good.iter().position(|b| *b == b'\n').unwrap() + 1 + 4 * 17 + 15;
    flag[at] = b'2';
    for bad in [
        vec![],
        magic,
        record("2", 0, CONTEXT),
        part[..part.len() - 2].to_vec(),
        part[..part.len() / 2].to_vec(),
        flag,
        vec![0xff; 64],
    ] {
        assert!(parse(&bad).is_none());
    }
}

#[test]
fn context_keeps_the_newest_crumbs_that_fit() {
    let crumb = |i: usize, data: usize| json!({"t":i,"kind":"custom","message":format!("c{i}"),"data":{"x":"y".repeat(data)}});
    let mut trail: std::collections::VecDeque<_> = (0..100).map(|i| crumb(i, 200)).collect();
    trail.push_back(crumb(100, 600));
    let p = Properties::from_iter([("$screen_name".into(), json!("Play"))]);
    let bytes = context(p, &trail);
    assert!(bytes.len() <= native::LIMIT);
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["$screen_name"], "Play");
    let kept = v["$trail"].as_array().unwrap();
    assert!(kept.len() > 10 && kept.len() < 100);
    assert_eq!(kept.last().unwrap()["message"], "c100");
    assert!(kept.last().unwrap().get("data").is_none());
    assert_eq!(kept[kept.len() - 2]["message"], "c99");
    assert!(kept[kept.len() - 2].get("data").is_some());
}

#[test]
fn one_owner_per_process() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(uuid::Uuid::new_v4().to_string());
    fs::create_dir_all(&dir).unwrap();
    let first = native::install(&dir.join("a.native"), b"{}").unwrap();
    assert!(native::install(&dir.join("b.native"), b"{}").is_err());
    assert!(!dir.join("b.native").exists());
    drop(first);
    drop(native::install(&dir.join("b.native"), b"{}").unwrap());
    assert!(native::install(&dir.join("missing/c.native"), b"{}").is_err());
    fs::remove_dir_all(dir).unwrap();
}

fn store_path(server: &Server) -> PathBuf {
    Store::open(server.options.storage_directory.clone(), "a&b")
        .unwrap()
        .sidecar("native")
}
fn errors_queued(c: &Client) -> usize {
    let s = c.shared().state.lock().unwrap();
    assert!(s.queue.outbox.is_empty());
    s.queue
        .pending
        .iter()
        .filter(|e| e.event == "$error")
        .count()
}

#[test]
fn sends_a_record_once_and_deletes_both_files() {
    let mut server = Server::new();
    server.options.flush_interval = std::time::Duration::from_millis(10);
    let path = store_path(&server);
    fs::write(&path, record("1", 0, CONTEXT)).unwrap();
    fs::write(path.with_extension("hang"), "{}").unwrap();
    let client = server.client();
    assert!(!path.exists() && !path.with_extension("hang").exists());
    let (mut socket, body) = server.request();
    std::io::Write::write_all(
        &mut socket,
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .unwrap();
    let body: Value = serde_json::from_reader(flate2::read::GzDecoder::new(&body[..])).unwrap();
    let errors: Vec<_> = body["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["event"] == "$error")
        .collect();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["time"], TIME);
    let p = &errors[0]["props"];
    assert_eq!(p["$error_type"], "SIGSEGV");
    assert_eq!(p["$mechanism"], "signal");
    assert_eq!(p["$session_id"], "s1");
    assert_eq!(p["$modules"][0]["name"], "game");
    assert!(p.get("$attachments").is_none());
    drop(client);
}

#[test]
fn bad_or_empty_records_are_deleted_unsent() {
    for bytes in [b"duckpanel-native 2\n".to_vec(), b"junk".to_vec(), vec![]] {
        let server = Server::new();
        let path = store_path(&server);
        fs::write(&path, bytes).unwrap();
        let client = server.client();
        assert!(!path.exists());
        assert_eq!(errors_queued(&client), 0);
    }
}

#[test]
fn opted_out_deletes_both_files_unread() {
    let mut server = Server::new();
    server.options.opt_out_by_default = true;
    let path = store_path(&server);
    fs::write(&path, record("1", 0, CONTEXT)).unwrap();
    fs::write(path.with_extension("hang"), "{}").unwrap();
    let client = server.client();
    assert!(!path.exists() && !path.with_extension("hang").exists());
    assert_eq!(errors_queued(&client), 0);
}

// A client that saves a hang and is then dropped without recording it, as
// when the process is killed during the hang.
fn saved_hang() -> (Server, PathBuf) {
    let mut server = Server::new();
    server.options.endpoint = "http://127.0.0.1:0".into();
    server.options.capture_errors = true;
    let client = server.client();
    client.group("company", Some("acme"), None);
    client.screen("Play");
    client.hang_stack(
        native::NativeStack::for_test(vec![saved_hang as *const () as u64; 2]),
        client.hang_epoch(),
    );
    drop(client);
    let path = store_path(&server).with_extension("hang");
    assert!(path.exists());
    (server, path)
}
// A client whose worker is held from the start: a launch with journalled
// events flushes at once, which would move them out of `pending` first.
fn held_client(server: &Server) -> Client {
    crate::client::HOLD_NEW_WORKERS.set(true);
    let client = server.client();
    crate::client::HOLD_NEW_WORKERS.set(false);
    client
}
// The errors queued at launch; releases the worker so a drop can flush.
fn hang_errors(c: &Client) -> Vec<Properties> {
    let mut s = c.shared().state.lock().unwrap();
    assert!(s.worker_held, "create the client with held_client");
    s.worker_held = false;
    c.shared().changed.notify_all();
    s.queue
        .pending
        .iter()
        .filter(|e| e.event == "$error")
        .map(|e| e.props.clone())
        .collect()
}

#[test]
fn a_saved_hang_is_sent_once_as_fatal() {
    let (server, path) = saved_hang();
    let client = held_client(&server);
    assert!(!path.exists());
    let errors = hang_errors(&client);
    assert_eq!(errors.len(), 1);
    let p = &errors[0];
    assert_eq!(p["$error_type"], "Hang");
    assert_eq!(p["$mechanism"], "hang");
    assert_eq!(
        (&p["$handled"], &p["$fatal"]),
        (&json!(false), &json!(true))
    );
    assert_eq!(p["$screen_name"], "Play");
    assert_eq!(p["$frames"].as_array().unwrap().len(), 2);
    assert_eq!(p["$modules"].as_array().unwrap().len(), 1);
    assert!(p.get("$attachments").is_none());
    // The closing flush moves it to a stored batch; a later launch adds none.
    drop(client);
    assert!(hang_errors(&held_client(&server)).is_empty());
}

#[test]
fn a_crash_wins_over_a_saved_hang() {
    let (server, path) = saved_hang();
    fs::write(store_path(&server), record("1", 0, CONTEXT)).unwrap();
    let client = held_client(&server);
    assert!(!path.exists());
    let errors = hang_errors(&client);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["$error_type"], "SIGSEGV");
}

#[test]
fn bad_saved_hangs_are_deleted_unsent() {
    let (server, path) = saved_hang();
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    saved["v"] = json!(2);
    let mut missing = saved.clone();
    missing["v"] = json!(1);
    missing["props"].as_object_mut().unwrap().remove("$frames");
    for bytes in [
        saved.to_string().into_bytes(),
        missing.to_string().into_bytes(),
        b"garbage".to_vec(),
    ] {
        fs::write(&path, bytes).unwrap();
        let client = held_client(&server);
        assert!(!path.exists());
        assert!(hang_errors(&client).is_empty());
    }
}

#[test]
fn a_saved_hang_under_a_debugger_is_deleted_unsent() {
    let (server, path) = saved_hang();
    native::test_switch(native::DEBUGGER, true);
    let client = held_client(&server);
    native::test_switch(native::DEBUGGER, false);
    assert!(!path.exists());
    assert!(hang_errors(&client).is_empty());
}

const PANIC_CHILD: &str = "DUCKPANEL_HANG_PANIC_CHILD";

// The child: the only client in its process, so the panic hook is its own.
#[test]
fn hang_then_panic_child() {
    let Some(dir) = std::env::var_os(PANIC_CHILD) else {
        return;
    };
    let hang = Store::open(Some(dir.clone().into()), "a&b")
        .unwrap()
        .sidecar("hang");
    let client = Client::new(
        "a&b",
        Options {
            endpoint: "http://127.0.0.1:0".into(),
            storage_directory: Some(dir.into()),
            capture_errors: true,
            release: Some("r-old".into()),
            app_version: Some("1.0".into()),
            ..Default::default()
        },
    )
    .unwrap();
    client.group("company", Some("acme"), None);
    client.screen("Play");
    client.track("old", Properties::new(), None);
    client.hang_stack(
        native::NativeStack::for_test(vec![hang_then_panic_child as *const () as u64]),
        client.hang_epoch(),
    );
    assert!(hang.exists());
    assert!(std::thread::spawn(|| panic!("failure")).join().is_err());
    std::process::exit(42);
}

#[test]
fn a_journalled_panic_deletes_the_saved_hang() {
    let mut server = Server::new();
    server.options.endpoint = "http://127.0.0.1:0".into();
    let path = store_path(&server).with_extension("hang");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "client::errors::recovery::tests::hang_then_panic_child",
        ])
        .env(
            PANIC_CHILD,
            server.options.storage_directory.as_ref().unwrap(),
        )
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(42));
    assert!(!path.exists());
    let errors = hang_errors(&held_client(&server));
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["$error_type"], "panic");
    assert_eq!(errors[0]["$fatal"], true);
}

// C-ERR-6: a report about an earlier run carries that run's identity. The
// new run uses `r-new`/`2.0`, shows `Menu` and adds a crumb before recovery:
// the file is moved aside at launch, put back after the crumb, then
// recovered again.
fn new_run(server: &mut Server, file: &std::path::Path) -> Client {
    let saved = fs::read(file).unwrap();
    fs::remove_file(file).unwrap();
    server.options.release = Some("r-new".into());
    server.options.app_version = Some("2.0".into());
    server.options.environment = Some("env-new".into());
    let client = held_client(server);
    client.group("company", Some("other"), None);
    client.screen("Menu");
    client.track("new", Properties::new(), None);
    fs::write(file, saved).unwrap();
    client.shared().recover_native();
    assert!(!file.exists());
    client
}
fn messages(p: &Properties) -> Vec<&str> {
    p["$trail"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["message"].as_str().unwrap())
        .collect()
}
const OLD: &str = r#"{"$groups":{"company":"acme"},"$screen_name":"Play","$session_id":"s1","$app_version":"1.0","$release":"r-old","$environment":"env-old","$trail":[{"t":1,"kind":"custom","message":"old"}]}"#;

#[test]
fn a_native_record_keeps_the_previous_runs_identity() {
    let mut server = Server::new();
    let path = store_path(&server);
    fs::write(&path, record("1", 0, OLD)).unwrap();
    let client = new_run(&mut server, &path);
    let errors = hang_errors(&client);
    assert_eq!(errors.len(), 1);
    let p = &errors[0];
    assert_eq!(p["$release"], "r-old");
    assert_eq!(p["$environment"], "env-old");
    assert_eq!(p["$app_version"], "1.0");
    assert_eq!(p["$session_id"], "s1");
    assert_eq!(p["$screen_name"], "Play");
    assert_eq!(p["$groups"], json!({"company":"acme"}));
    assert_eq!(messages(p), ["old"]);
}

#[test]
fn a_native_record_without_context_leaves_identity_out() {
    let mut server = Server::new();
    let path = store_path(&server);
    fs::write(&path, record("1", 0, "{}")).unwrap();
    let client = new_run(&mut server, &path);
    let errors = hang_errors(&client);
    assert_eq!(errors.len(), 1);
    let p = &errors[0];
    for key in [
        "$release",
        "$environment",
        "$app_version",
        "$session_id",
        "$screen_name",
        "$groups",
    ] {
        assert!(!p.contains_key(key), "{key} filled from the new run");
    }
    assert_eq!(p["$trail"], json!([]));
    assert_eq!(p["$platform"], std::env::consts::OS);
}

// A hang saved by a run with `r-old`/`1.0`, screen `Play` and crumb `old`.
fn old_hang(server: &mut Server) -> (PathBuf, String) {
    server.options.endpoint = "http://127.0.0.1:0".into();
    server.options.capture_errors = true;
    server.options.release = Some("r-old".into());
    server.options.app_version = Some("1.0".into());
    server.options.environment = Some("env-old".into());
    let client = server.client();
    client.group("company", Some("acme"), None);
    client.screen("Play");
    client.track("old", Properties::new(), None);
    let session = client.shared().state.lock().unwrap().session.id.clone();
    client.hang_stack(
        native::NativeStack::for_test(vec![old_hang as *const () as u64; 2]),
        client.hang_epoch(),
    );
    drop(client);
    (store_path(server).with_extension("hang"), session)
}

#[test]
fn a_saved_hang_keeps_the_previous_runs_identity() {
    let mut server = Server::new();
    let (path, session) = old_hang(&mut server);
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let client = new_run(&mut server, &path);
    assert_ne!(client.shared().state.lock().unwrap().session.id, session);
    let times: Vec<_> = (client.shared().state.lock().unwrap().queue.pending.iter())
        .filter(|e| e.event == "$error")
        .map(|e| e.time)
        .collect();
    assert_eq!(times, [saved["time"].as_i64().unwrap()]);
    let errors = hang_errors(&client);
    assert_eq!(errors.len(), 1);
    let p = &errors[0];
    assert_eq!(p["$error_type"], "Hang");
    assert_eq!(p["$release"], "r-old");
    assert_eq!(p["$environment"], "env-old");
    assert_eq!(p["$app_version"], "1.0");
    assert_eq!(p["$session_id"], json!(session));
    assert_eq!(p["$screen_name"], "Play");
    assert_eq!(p["$groups"], json!({"company":"acme"}));
    let trail = messages(p);
    assert!(
        trail.contains(&"old") && !trail.contains(&"new"),
        "{trail:?}"
    );
}

#[test]
fn a_saved_hang_from_an_older_version_leaves_identity_out() {
    let mut server = Server::new();
    let (path, _) = old_hang(&mut server);
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let props = saved["props"].as_object_mut().unwrap();
    props.remove("$groups");
    props.remove("$release");
    props.remove("$app_version");
    props.remove("$environment");
    fs::write(&path, saved.to_string()).unwrap();
    let client = new_run(&mut server, &path);
    let errors = hang_errors(&client);
    assert_eq!(errors.len(), 1);
    assert!(!errors[0].contains_key("$groups"));
    assert!(!errors[0].contains_key("$release"));
    assert!(!errors[0].contains_key("$app_version"));
    assert!(!errors[0].contains_key("$environment"));
}

#[test]
fn a_journalled_panic_keeps_the_previous_runs_identity() {
    let mut server = Server::new();
    server.options.endpoint = "http://127.0.0.1:0".into();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "client::errors::recovery::tests::hang_then_panic_child",
        ])
        .env(
            PANIC_CHILD,
            server.options.storage_directory.as_ref().unwrap(),
        )
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(42));
    server.options.release = Some("r-new".into());
    server.options.app_version = Some("2.0".into());
    // The journal loads inside `Client::new`: no crumb can come first.
    let client = held_client(&server);
    client.group("company", Some("other"), None);
    client.screen("Menu");
    client.track("new", Properties::new(), None);
    let errors = hang_errors(&client);
    assert_eq!(errors.len(), 1);
    let p = &errors[0];
    assert_eq!(p["$error_type"], "panic");
    assert_eq!(p["$release"], "r-old");
    assert_eq!(p["$app_version"], "1.0");
    assert_eq!(p["$screen_name"], "Play");
    assert_eq!(p["$groups"], json!({"company":"acme"}));
    assert_ne!(
        p["$session_id"],
        json!(client.shared().state.lock().unwrap().session.id)
    );
    assert_eq!(messages(p), ["Play", "old"]);
}

#[test]
fn saved_hang_without_release_does_not_inherit_new_release() {
    let (mut server, path) = saved_hang();
    let errors = hang_errors(&new_run(&mut server, &path));
    assert_eq!(errors.len(), 1);
    assert!(!errors[0].contains_key("$release"));
}

#[test]
fn session_mark_after_recovery() {
    for native in [true, false] {
        let server = if native {
            let server = Server::new();
            fs::write(store_path(&server), record("1", 0, OLD)).unwrap();
            server
        } else {
            saved_hang().0
        };
        let c = held_client(&server);
        c.track("live", Properties::new(), None);
        {
            let events = c.shared().state.lock().unwrap().queue.pending.clone();
            assert_eq!(events[0].event, "$error");
            assert!(!events[0].props.contains_key("$session_start"));
            assert_eq!(events[1].props["$session_start"], true);
        }
        hang_errors(&c);
    }
}

#[test]
fn native_context_tracks_groups() {
    let server = Server::new();
    let client = server.client();
    let context = || {
        let shared = client.shared();
        let state = shared.state.lock().unwrap();
        serde_json::from_slice::<Value>(&shared.native_context(&state)).unwrap()
    };
    assert!(context().get("$groups").is_none());
    client.group("company", Some("acme"), None);
    assert_eq!(context()["$groups"], json!({"company":"acme"}));
    client.group("company", None, None);
    assert!(context().get("$groups").is_none());
}

#[test]
fn native_context_omits_empty_release() {
    let mut server = Server::new();
    server.options.release = Some(String::new());
    let client = server.client();
    let shared = client.shared();
    let state = shared.state.lock().unwrap();
    let context: Value = serde_json::from_slice(&shared.native_context(&state)).unwrap();
    drop(state);
    assert!(context.get("$release").is_none());
}
