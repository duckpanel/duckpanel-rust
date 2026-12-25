mod common;
use common::measurements;
use serde_json::{Value, json};
use tauri::Manager;
use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder, mock_context, noop_assets};

#[test]
fn commands_share_state_and_use_app_defaults() {
    check_commands(false);
}
#[test]
fn explicit_options_win() {
    check_commands(true);
}
fn check_commands(explicit: bool) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    use std::io::Write;
    let mut writer = duckpanel::LogWriter::new();
    let options = duckpanel::Options {
        attach_logs: true,
        log_writer: Some(writer.clone()),
        endpoint: format!("http://{}/", server.server_addr()),
        storage_directory: explicit.then(|| storage.path().join("custom")),
        app_version: explicit.then(|| "7.8.9".into()),
        ..Default::default()
    };
    // Mock contexts have no app capability manifest. Grant the local IPC calls explicitly.
    let mut context = mock_context(noop_assets());
    context.config_mut().app.app_directories_override = Some(
        tauri::utils::config::AppDirectoriesOverride::Root(storage.path().into()),
    );
    for command in [
        "track",
        "identify",
        "register",
        "set_user_properties",
        "set_once",
        "increment",
        "reset",
        "opt_in",
        "opt_out",
        "has_opted_out",
        "capture_error",
        "flush",
    ] {
        context.runtime_authority_mut().__allow_command(
            format!("plugin:duckpanel|{command}"),
            tauri::utils::acl::ExecutionContext::Local,
        );
    }
    let app = mock_builder()
        .plugin(tauri_plugin_duckpanel::init("test", options))
        .build(context)
        .unwrap();
    let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let other = tauri::WebviewWindowBuilder::new(&app, "other", Default::default())
        .build()
        .unwrap();
    let invoke = |command: &str, args: Value| {
        call(
            if command == "identify" { &other } else { &view },
            command,
            args,
        )
    };

    invoke("opt_out", json!({}));
    assert!(
        invoke("has_opted_out", json!({}))
            .deserialize::<bool>()
            .unwrap()
    );
    invoke("opt_in", json!({}));
    assert!(
        !invoke("has_opted_out", json!({}))
            .deserialize::<bool>()
            .unwrap()
    );
    invoke("track", json!({"event":false}));
    invoke("identify", json!({"userId":"u"}));
    invoke("register", json!({"props":{"plan":"free"}}));
    invoke(
        "track",
        json!({"event":"started","props":{"n":4},"ttl":{"days":2}}),
    );
    invoke("set_user_properties", json!({"props":{"level":3}}));
    invoke("set_once", json!({"props":{"first":true}}));
    invoke("increment", json!({"name":"hits","by":2.5}));
    invoke("reset", json!({}));
    assert_ne!(app.state::<duckpanel::Client>().distinct_id(), "u");
    writer.write_all(b"web view ready\n").unwrap();
    for stack in [
        include_str!("fixtures/webkit.txt"),
        "Error: bad\n    at save (app.js:4:7)",
    ] {
        invoke(
            "capture_error",
            json!({"name":"RangeError","message":"bad","stack":stack,"context":{"n":7}}),
        );
    }
    invoke(
        "capture_error",
        json!({"name":"","stack":"garbage","context":42}),
    );
    for unhandled in [json!(false), json!("true"), json!(true)] {
        invoke(
            "capture_error",
            json!({"message":"bad","unhandled":unhandled}),
        );
    }
    let receiver = std::thread::spawn(move || {
        let mut request = server
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let batch: Value =
            serde_json::from_reader(flate2::read::GzDecoder::new(request.as_reader())).unwrap();
        request.respond(tiny_http::Response::empty(200)).unwrap();
        batch
    });
    assert!(invoke("flush", json!({})).deserialize::<bool>().unwrap());
    let batch = receiver.join().unwrap();
    assert_eq!(batch["sdk"]["name"], "tauri");

    let events = batch["events"].as_array().unwrap();
    assert_eq!(events.len(), 11);
    for event in &events[5..10] {
        assert_eq!(event["props"]["$handled"], true);
        assert!(event["props"].get("$attachments").is_none());
    }
    let props = &events[10]["props"];
    assert_eq!(props["$handled"], false);
    assert_eq!(props["$fatal"], false);
    assert_eq!(props["$mechanism"], "exception");
    assert_eq!(props["$attachments"][0]["kind"], "log");
    for (event, site) in events[5..7].iter().zip(["load", "save"]) {
        assert_eq!(event["event"], "$error");
        let p = &event["props"];
        assert_eq!(p["$error_type"], "RangeError");
        assert_eq!(p["$error_message"], "bad");
        assert_eq!(p["$frames"][0]["function"], site);
        assert_eq!(p["$handled"], true);
        assert_eq!(p["$fatal"], false);
        assert_eq!(p["$context"]["n"], 7);
    }
    let p = &events[7]["props"];
    assert_eq!(p["$error_type"], "Error");
    assert_eq!(p["$error_message"], "");
    assert_eq!(p["$frames"], json!([]));
    assert!(p.get("$context").is_none());
    assert_eq!(events[0]["event"], "$identify");
    let e = &events[1];
    assert_eq!(e["event"], "started");
    assert_eq!(e["distinct_id"], "u");
    assert_eq!(e["ttl_days"], 2);
    assert_eq!(e["props"]["n"], 4);
    assert_eq!(e["props"]["plan"], "free");
    assert_eq!(
        e["props"]["$app_version"],
        if explicit {
            "7.8.9".to_string()
        } else {
            app.package_info().version.to_string()
        }
    );
    assert_eq!(events[2]["props"]["$set"]["level"], 3);
    assert_eq!(events[3]["props"]["$set_once"]["first"], true);
    assert_eq!(events[4]["props"]["$add"]["hits"], 2.5);
    assert!(
        storage
            .path()
            .join(if explicit { "custom" } else { "duckpanel" })
            .read_dir()
            .unwrap()
            .next()
            .is_some()
    );
}

fn call(
    view: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    command: &str,
    args: Value,
) -> tauri::ipc::InvokeResponseBody {
    get_ipc_response(
        view,
        tauri::webview::InvokeRequest {
            cmd: format!("plugin:duckpanel|{command}"),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "tauri://localhost".parse().unwrap(),
            body: args.into(),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .unwrap()
}

#[test]
fn webview_groups() {
    use std::sync::{Arc, mpsc};

    let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let (tx, warnings) = mpsc::channel();
    let options = duckpanel::Options {
        endpoint: "http://127.0.0.1:0".into(),
        storage_directory: Some(storage.path().into()),
        logger: Arc::new(move |line| tx.send(line.to_owned()).unwrap()),
        ..Default::default()
    };
    let mut context = mock_context(noop_assets());
    for command in ["screen", "track", "group"] {
        context.runtime_authority_mut().__allow_command(
            format!("plugin:duckpanel|{command}"),
            tauri::utils::acl::ExecutionContext::Local,
        );
    }
    let app = mock_builder()
        .plugin(tauri_plugin_duckpanel::init("test", options))
        .build(context)
        .unwrap();
    let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let invoke = |command, args| call(&view, command, args);
    invoke("screen", json!({"name":"Cart"}));
    invoke("track", json!({"event":"opened"}));
    invoke("group", json!({"type":"team","groupId":"bad","props":[]}));
    assert!(
        warnings
            .try_iter()
            .any(|line| line == "duckpanel: group properties must be an object")
    );
    invoke(
        "group",
        json!({"type":"company","groupId":"acme","props":{"plan":"pro"}}),
    );
    invoke("track", json!({"event":"joined"}));
    invoke("group", json!({"type":"company","groupId":null}));
    invoke("track", json!({"event":"left"}));

    let events = measurements(&app.state::<duckpanel::Client>(), &storage);
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["props"]["$screen_name"], "Cart");
    assert_eq!(events[0]["props"]["$session_start"], true);
    assert_eq!(events[1]["event"], "$group_set");
    assert_eq!(events[1]["props"]["$set"]["plan"], "pro");
    assert_eq!(events[2]["props"]["$groups"], json!({"company":"acme"}));
    assert!(events[3]["props"].get("$groups").is_none());
}

#[test]
fn webview_timings_and_screens() {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    };
    let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let clock = Arc::new(AtomicU64::new(0));
    let now = clock.clone();
    let options = duckpanel::Options {
        endpoint: "http://127.0.0.1:0".into(),
        storage_directory: Some(storage.path().into()),
        monotonic_clock: Some(Arc::new(move || now.load(Relaxed) as f64)),
        ..Default::default()
    };
    let mut context = mock_context(noop_assets());
    let commands = [
        "time",
        "time_end",
        "screen",
        "route",
        "route_name",
        "screen_load",
    ];
    for command in commands.into_iter().chain(["capture_error"]) {
        context.runtime_authority_mut().__allow_command(
            format!("plugin:duckpanel|{command}"),
            tauri::utils::acl::ExecutionContext::Local,
        );
    }
    let app = mock_builder()
        .plugin(tauri_plugin_duckpanel::init("test", options))
        .build(context)
        .unwrap();
    let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let invoke = |command, args| call(&view, command, args);
    invoke("time", json!({"name":"load"}));
    invoke("time_end", json!({"name":"load","props":false}));
    clock.store(1234, Relaxed);
    invoke("time_end", json!({"name":"load","props":{"n":1}}));
    invoke("screen", json!({"name":"Cart"}));
    for command in commands {
        invoke(command, json!({}));
        invoke(
            command,
            json!({"name":1,"route":false,"path":[],"duration_ms":"240"}),
        );
    }
    invoke("capture_error", json!({"message":"cart"}));
    invoke("screen_load", json!({"duration_ms":240}));
    invoke("route", json!({"path":"/orders/8841?tab=2"}));
    assert_eq!(
        invoke(
            "route_name",
            json!({"route":"/u/550e8400-e29b-41d4-a716-446655440000/edit"})
        )
        .deserialize::<String>()
        .unwrap(),
        "/u/*/edit"
    );
    invoke("capture_error", json!({"message":"orders"}));
    app.state::<duckpanel::Client>().start_flush();
    let events = common::batch_events(&storage);
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["event"], "$timing");
    assert_eq!(events[0]["props"]["$name"], "load");
    assert_eq!(events[0]["props"]["$duration_ms"], 1234);
    assert_eq!(events[0]["props"]["n"], 1);
    assert_eq!(events[1]["event"], "$error");
    assert_eq!(events[1]["props"]["$screen_name"], "Cart");
    assert_eq!(events[2]["event"], "$screen_load");
    assert_eq!(events[2]["props"]["$screen_name"], "Cart");
    assert_eq!(events[2]["props"]["$duration_ms"], 240);
    assert_eq!(events[3]["props"]["$screen_name"], "/orders/*");
    app.state::<duckpanel::Client>().opt_out();
}

#[test]
fn only_first_paint_can_record_cold_start() {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    };
    for (enabled, first) in [(true, 812), (false, 812), (true, 60001)] {
        let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let clock = Arc::new(AtomicU64::new(0));
        let now = clock.clone();
        let options = duckpanel::Options {
            endpoint: "http://127.0.0.1:0".into(),
            storage_directory: Some(storage.path().into()),
            monotonic_clock: Some(Arc::new(move || now.load(Relaxed) as f64)),
            performance: duckpanel::PerformanceOptions {
                app_start: enabled,
                hangs: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut context = mock_context(noop_assets());
        context.runtime_authority_mut().__allow_command(
            "plugin:duckpanel|painted".into(),
            tauri::utils::acl::ExecutionContext::Local,
        );
        let app = mock_builder()
            .plugin(tauri_plugin_duckpanel::init("test", options))
            .build(context)
            .unwrap();
        for (label, time) in [("main", first), ("other", first.max(900))] {
            let view = tauri::WebviewWindowBuilder::new(&app, label, Default::default())
                .build()
                .unwrap();
            clock.store(time, Relaxed);
            call(&view, "painted", json!({}));
        }
        let events = measurements(&app.state::<duckpanel::Client>(), &storage);
        if enabled && first == 812 {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0]["event"], "$app_start");
            assert_eq!(events[0]["props"]["$start_kind"], "cold");
            assert_eq!(events[0]["props"]["$duration_ms"], 812);
        } else {
            assert!(events.is_empty());
        }
    }
}

#[test]
fn request_without_plugin_returns_none() {
    let app = mock_builder().build(mock_context(noop_assets())).unwrap();
    assert!(tauri_plugin_duckpanel::request(&app, "GET", "http://localhost/").is_none());
}

#[test]
fn request_times_rust_http_calls() {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    };
    fn assert_send<T: Send>() {}
    assert_send::<tauri_plugin_duckpanel::HttpCall>();

    let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let clock = Arc::new(AtomicU64::new(0));
    let now = clock.clone();
    let options = duckpanel::Options {
        endpoint: "http://127.0.0.1:0".into(),
        storage_directory: Some(storage.path().into()),
        monotonic_clock: Some(Arc::new(move || now.load(Relaxed) as f64)),
        performance: duckpanel::PerformanceOptions {
            hangs: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let app = mock_builder()
        .plugin(tauri_plugin_duckpanel::init("test", options))
        .build(mock_context(noop_assets()))
        .unwrap();
    let call =
        tauri_plugin_duckpanel::request(&app, "post", "http://localhost:8080/items/42#f").unwrap();
    clock.store(35, Relaxed);
    call.end(Some(503));
    clock.fetch_add(60_000, Relaxed);
    let client = app.state::<duckpanel::Client>();
    client.run_due();
    let events = measurements(&client, &storage);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"], "$network_stats");
    let props = &events[0]["props"];
    assert_eq!(props["$endpoint"], "localhost:8080/items/*");
    assert_eq!(props["$method"], "POST");
    assert_eq!(props["$failed"], 1);
    assert_eq!(props["$buckets"][2], 1);
}

#[test]
fn device_logs_and_unavailable_screenshots() {
    use std::{
        io::{Read, Write},
        sync::{Arc, mpsc},
        time::Duration,
    };
    for attach_logs in [true, false] {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let (tx, warnings) = mpsc::channel();
        let mut writer = duckpanel::LogWriter::new();
        writer.write_all(b"before setup").unwrap();
        let options = duckpanel::Options {
            endpoint: format!("http://{}/", server.server_addr()),
            storage_directory: Some(storage.path().into()),
            attach_on: duckpanel::AttachOn::All,
            attach_logs,
            attach_screenshot: true,
            log_writer: Some(writer.clone()),
            monotonic_clock: Some(Arc::new(|| 0.)),
            logger: Arc::new(move |line| {
                if line == "duckpanel: screenshots are not available here" {
                    tx.send(()).unwrap();
                }
            }),
            ..Default::default()
        };
        let mut context = mock_context(noop_assets());
        for command in ["capture_error", "opt_out", "opt_in", "flush"] {
            context.runtime_authority_mut().__allow_command(
                format!("plugin:duckpanel|{command}"),
                tauri::utils::acl::ExecutionContext::Local,
            );
        }
        let app = mock_builder()
            .plugin(tauri_plugin_duckpanel::init("test", options))
            .build(context)
            .unwrap();
        let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let invoke = |cmd| call(&view, cmd, json!({}));
        assert!(warnings.try_recv().is_err());
        writer.write_all(b"first\nsecond\n").unwrap();
        for expect_log in [attach_logs, false] {
            invoke("capture_error");
            std::thread::scope(|scope| {
                let receiver = scope.spawn(|| {
                    let receive = || {
                        server
                            .recv_timeout(Duration::from_secs(5))
                            .unwrap()
                            .unwrap()
                    };
                    let mut request = receive();
                    let batch: Value =
                        serde_json::from_reader(flate2::read::GzDecoder::new(request.as_reader()))
                            .unwrap();
                    let props = &batch["events"][0]["props"];
                    assert_eq!(batch["events"][0]["event"], "$error");
                    if !expect_log {
                        request.respond(tiny_http::Response::empty(200)).unwrap();
                        assert!(props.get("$attachments").is_none());
                        return;
                    }
                    let list = props["$attachments"].as_array().unwrap();
                    assert_eq!(list.len(), 1);
                    assert_eq!(list[0]["kind"], "log");
                    let reply = json!({"attachments":[{"id":list[0]["id"],"token":"test"}]});
                    request
                        .respond(tiny_http::Response::from_string(reply.to_string()))
                        .unwrap();
                    let mut upload = receive();
                    assert_eq!(upload.method(), &tiny_http::Method::Put);
                    let mut text = String::new();
                    flate2::read::GzDecoder::new(upload.as_reader())
                        .read_to_string(&mut text)
                        .unwrap();
                    upload.respond(tiny_http::Response::empty(200)).unwrap();
                    assert_eq!(text, "first\nsecond");
                });
                assert!(invoke("flush").deserialize::<bool>().unwrap());
                receiver.join().unwrap();
            });
            invoke("opt_out");
            invoke("opt_in");
        }
        assert_eq!(warnings.try_iter().count(), 1);
    }
}

#[cfg(all(
    any(target_os = "macos", target_os = "linux"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
mod native {
    use super::*;
    use duckpanel::Options;
    fn segv_handler() -> usize {
        unsafe extern "C" {
            fn sigaction(
                signal: i32,
                action: *const std::ffi::c_void,
                old: *mut std::ffi::c_void,
            ) -> i32;
        }
        // On the supported 64-bit ABIs the handler is the first word.
        // Reserve aligned space for the entire action, including the signal mask.
        let mut action = [0usize; 32];
        // SAFETY: SIGSEGV is 11, null queries only, and action holds the result.
        assert_eq!(
            unsafe { sigaction(11, std::ptr::null(), action.as_mut_ptr().cast()) },
            0
        );
        action[0]
    }

    #[test]
    fn native_defaults() {
        if let Ok(mode) = std::env::var("TAURI_HANDLER_CASE") {
            let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let before = segv_handler();
            let options = Options {
                storage_directory: Some(dir.path().into()),
                endpoint: "http://127.0.0.1:0".into(),
                capture_errors: matches!(mode.as_str(), "default" | "disabled"),
                native_crashes: match mode.as_str() {
                    "enabled" => Some(true),
                    "disabled" => Some(false),
                    _ => None,
                },
                ..Default::default()
            };
            let _app = mock_builder()
                .plugin(tauri_plugin_duckpanel::init("test", options))
                .build(mock_context(noop_assets()))
                .unwrap();
            let after = segv_handler();
            if mode == "default" || mode == "enabled" {
                assert_ne!(after, 0);
                assert_ne!(after, before)
            } else {
                assert_eq!(after, before)
            }
            return;
        }
        for mode in ["disabled", "off", "default", "enabled"] {
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "native::native_defaults"])
                    .env("TAURI_HANDLER_CASE", mode)
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }
}
