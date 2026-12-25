use bevy_app::{App, Update};
use bevy_duckpanel::{Duckpanel, DuckpanelNoCapture, DuckpanelPlugin};
use bevy_ecs::error::{BevyError, ErrorContext, FallbackErrorHandler, Severity};
use duckpanel::{LogWriter, Options};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::Duration,
};

static LOCK: Mutex<()> = Mutex::new(());
static CALLS: AtomicUsize = AtomicUsize::new(0);
fn previous(mut error: BevyError, _: ErrorContext) {
    CALLS.fetch_add(1, Relaxed);
    if let Some(payload) = error.take_payload() {
        std::panic::resume_unwind(payload)
    }
}

fn serve(listener: TcpListener, delivered: mpsc::Sender<Option<Vec<u8>>>) -> Vec<Value> {
    let mut errors = vec![];
    for socket in listener.incoming() {
        let mut socket = socket.unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            if reader.read_line(&mut headers).unwrap() == 0 {
                return errors;
            }
        }
        let headers = headers.to_lowercase();
        let len = headers
            .lines()
            .find_map(|s| s.strip_prefix("content-length: "))
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let mut bytes = vec![0; len];
        reader.read_exact(&mut bytes).unwrap();
        let mut answer = json!({});
        if headers.starts_with("put ") {
            assert!(headers.contains("content-type: image/jpeg"));
            assert!(bytes.starts_with(&[255, 216]));
            delivered.send(Some(bytes)).unwrap();
        } else {
            let batch: Value =
                serde_json::from_reader(flate2::read::GzDecoder::new(&bytes[..])).unwrap();
            for event in batch["events"].as_array().unwrap() {
                if event["event"] != "$error" {
                    continue;
                }
                let p = &event["props"];
                errors.push(p.clone());
                let first = &p["$attachments"][0];
                if first["kind"] == "screenshot" {
                    answer = json!({"attachments":[{"id":first["id"],"token":"test"}]});
                } else {
                    delivered.send(None).unwrap();
                }
            }
        }
        let body = answer.to_string();
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    }
    errors
}

fn run(capture_errors: bool, shots: bool, exercise: impl FnOnce(&mut App)) -> Vec<Value> {
    run_with_writer(capture_errors, shots, None, exercise)
}

fn run_with_writer(
    capture_errors: bool,
    shots: bool,
    before_attachment: Option<duckpanel::BeforeAttachment>,
    exercise: impl FnOnce(&mut App),
) -> Vec<Value> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    CALLS.store(0, Relaxed);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let server = thread::spawn(move || serve(listener, tx));
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/attachments-{}-{}",
        std::process::id(),
        addr.port()
    ));
    let mut writer = LogWriter::new();
    writer.write_all(b"before build").unwrap();
    let mut app = App::new();
    app.add_plugins(DuckpanelPlugin {
        key: "test".into(),
        options: Options {
            endpoint: format!("http://{addr}"),
            storage_directory: Some(dir.clone()),
            capture_errors,
            attach_screenshot: shots,
            attach_logs: true,
            before_attachment,
            log_writer: Some(writer.clone()),
            flush_at: 1,
            monotonic_clock: Some(Arc::new(|| 0.)),
            ..Default::default()
        },
    })
    .insert_resource(FallbackErrorHandler(previous));
    #[cfg(feature = "screenshot")]
    if shots {
        app.insert_sub_app(bevy_render::RenderApp, bevy_app::SubApp::new());
        app.world_mut()
            .spawn((bevy_window::Window::default(), bevy_window::PrimaryWindow));
        app.finish();
        app.cleanup();
    }
    writer.write_all(b"loading").unwrap();
    writer.flush().unwrap();
    app.update();
    exercise(&mut app);
    // Wait for the error or requested upload. Flushing early would cancel a pending image.
    if shots {
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }
    app.world().resource::<Duckpanel>().flush();
    drop(app);
    drop(TcpStream::connect(addr).unwrap());
    let reports = server.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    reports
}

fn fail() -> Result<(), BevyError> {
    Err(BevyError::error("failed"))
}

#[test]
fn severities() {
    for severity in [
        Severity::Error,
        Severity::Warning,
        Severity::Ignore,
        Severity::Info,
        Severity::Panic,
    ] {
        let reports = run(true, false, |app| {
            app.add_systems(Update, move || -> Result<(), BevyError> {
                Err(if severity == Severity::Panic {
                    "failed".into()
                } else {
                    BevyError::new(severity, "failed")
                })
            });
            app.update();
            assert_eq!(CALLS.load(Relaxed), 1);
        });
        if matches!(severity, Severity::Warning | Severity::Error) {
            assert_eq!(reports.len(), 1);
            let p = &reports[0];
            assert_eq!(p["$handled"], false);
            assert_eq!(p["$fatal"], false);
            assert_eq!(p["$mechanism"], "exception");
            assert_eq!(p["$error_type"], "BevyError");
            assert_eq!(p["$error_message"], BevyError::error("failed").to_string());
            assert!(p["$context"]["bevy"].as_str().unwrap().contains("System"));
            assert_eq!(p["$attachments"][0]["kind"], "log");
        } else {
            assert!(reports.is_empty())
        }
    }
}

#[test]
fn disabled() {
    assert!(
        run(false, false, |app| {
            assert!(std::ptr::fn_addr_eq(
                app.world().fallback_error_handler(),
                previous as bevy_ecs::error::ErrorHandler
            ));
            app.add_systems(Update, fail);
            app.update();
            assert_eq!(CALLS.load(Relaxed), 1);
        })
        .is_empty()
    );
}

#[test]
fn flood() {
    let reports = run(true, false, |app| {
        app.add_systems(Update, fail);
        for _ in 0..100 {
            app.update();
        }
        assert_eq!(CALLS.load(Relaxed), 100);
    });
    assert_eq!(reports.len(), 5);
}

#[test]
fn panic_payload() {
    // Both Update and its enclosing Main schedule propagate the panic.
    for capture in [false, true] {
        let reports = run(capture, false, |app| {
            app.add_systems(Update, || -> () { panic!("original") });
            let payload = catch_unwind(AssertUnwindSafe(|| app.update())).unwrap_err();
            assert_eq!(payload.downcast_ref::<&str>(), Some(&"original"));
            assert_eq!(CALLS.load(Relaxed), 2);
        });
        assert!(reports.is_empty());
    }
}

#[cfg(not(feature = "screenshot"))]
#[test]
fn screenshots() {
    use bevy_duckpanel::{Rect, Regions};
    let rect = Rect {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
    };
    for (regions, expected) in [
        (Some(Regions::mask([rect], (2, 2))), true),
        (Some(Regions::none_needed()), true),
        (Some(Regions::mask([rect], (3, 2))), false),
        (None, false),
    ] {
        let reports = run(true, true, |app| {
            app.add_systems(Update, fail);
            app.update();
            let dp = app.world().resource::<Duckpanel>();
            assert!(dp.screenshot_wanted());
            if let Some(regions) = regions {
                dp.supply_screenshot(vec![255; 16], 2, 2, regions);
                assert!(!dp.screenshot_wanted());
            }
        });
        assert_eq!(reports.len(), 1);
        let list = reports[0]["$attachments"].as_array().unwrap();
        assert_eq!(list.len(), 1 + usize::from(expected));
        if expected {
            assert_eq!(list[0]["kind"], "screenshot");
        }
        assert_eq!(list.last().unwrap()["kind"], "log");
    }
}

#[test]
fn marker() {
    let reports = run(true, true, |app| {
        app.world_mut().spawn(DuckpanelNoCapture);
        app.update();
        app.add_systems(Update, fail);
        app.update();
        assert!(!app.world().resource::<Duckpanel>().screenshot_wanted());
    });
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["$attachments"][0]["kind"], "log");
}

#[test]
fn second_app_keeps_its_own_handler() {
    static SECOND: AtomicUsize = AtomicUsize::new(0);
    fn second_handler(_: BevyError, _: ErrorContext) {
        SECOND.fetch_add(1, Relaxed);
    }

    let mut unchanged = false;
    let reports = run(true, false, |first| {
        let plugin = first.get_added_plugins::<DuckpanelPlugin>()[0];
        let mut second = App::new();
        second
            .add_plugins(DuckpanelPlugin {
                key: plugin.key.clone(),
                options: plugin.options.clone(),
            })
            .insert_resource(FallbackErrorHandler(second_handler))
            .add_systems(Update, fail);
        second.update();
        unchanged = std::ptr::fn_addr_eq(
            second.world().fallback_error_handler(),
            second_handler as bevy_ecs::error::ErrorHandler,
        );
    });
    assert!(unchanged);
    assert_eq!(SECOND.load(Relaxed), 1);
    assert!(reports.is_empty());
}

#[test]
fn device_log_binds_at_build() {
    let (tx, rx) = mpsc::channel();
    let reports = run_with_writer(
        true,
        false,
        Some(Arc::new(move |info| {
            tx.send(info.lines.clone()).unwrap();
            true
        })),
        |app| {
            app.add_systems(Update, fail);
            app.update();
        },
    );
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["$attachments"][0]["kind"], "log");
    assert_eq!(rx.try_recv().unwrap().unwrap(), ["loading"]);
}

#[cfg(feature = "screenshot")]
#[path = "attachments/screenshot.rs"]
mod screenshot;
