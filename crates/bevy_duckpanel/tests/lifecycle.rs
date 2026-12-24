use bevy_app::{App, AppExit, Startup};
use bevy_duckpanel::{Duckpanel, DuckpanelPlugin};
use bevy_ecs::prelude::*;
use bevy_window::{AppLifecycle, WindowFocused};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn track(dp: Res<Duckpanel>) {
    dp.track("started", Default::default(), None);
}

fn exercise(signal: impl Message, exit: bool) {
    // Core init shares the first live client process-wide.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/bevy-{}-{}",
        std::process::id(),
        addr.port()
    ));
    fs::create_dir_all(&dir).unwrap();
    let mut app = App::new();
    app.add_plugins(DuckpanelPlugin {
        key: "test".into(),
        options: duckpanel::Options {
            endpoint: format!("http://{addr}/"),
            storage_directory: Some(dir.clone()),
            ..Default::default()
        },
    })
    .add_systems(Startup, track);
    app.update();
    let (tx, rx) = mpsc::channel();
    let storage = dir.clone();
    thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&mut socket);
        let len = reader
            .by_ref()
            .lines()
            .map(Result::unwrap)
            .take_while(|s| !s.is_empty())
            .filter_map(|s| {
                s.to_lowercase()
                    .strip_prefix("content-length: ")
                    .map(|v| v.parse::<usize>().unwrap())
            })
            .last()
            .unwrap();
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        let batch: serde_json::Value =
            serde_json::from_reader(flate2::read::GzDecoder::new(&body[..])).unwrap();
        let snapshot = fs::read_dir(storage)
            .unwrap()
            .flatten()
            .map(|f| f.path())
            .find(|path| path.extension().is_some_and(|e| e == "json"))
            .unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(snapshot).unwrap()).unwrap();
        assert_eq!(saved["outbox"][0]["count"], 2);
        thread::sleep(Duration::from_millis(120));
        tx.send(batch).unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
    });
    app.world_mut().write_message(signal);
    let start = Instant::now();
    app.update();
    let elapsed = start.elapsed();
    let batch = if exit {
        rx.try_recv().expect("exit returned before delivery")
    } else {
        assert!(elapsed < Duration::from_millis(50), "{elapsed:?}");
        rx.recv_timeout(Duration::from_secs(2)).unwrap()
    };
    assert_eq!(batch["sdk"]["name"], "bevy");
    assert_eq!(batch["events"][0]["event"], "started");
    assert_eq!(batch["events"][1]["event"], "$app_start");
    drop(app);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn focus_loss() {
    exercise(
        WindowFocused {
            window: Entity::PLACEHOLDER,
            focused: false,
        },
        false,
    );
}
#[test]
fn suspend() {
    exercise(AppLifecycle::Suspended, false);
}
#[test]
fn will_suspend() {
    exercise(AppLifecycle::WillSuspend, false);
}
#[test]
fn exit() {
    exercise(AppExit::Success, true);
}
