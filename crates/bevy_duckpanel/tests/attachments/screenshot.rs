use super::*;
use bevy_app::SubApp;
use bevy_render::RenderApp;
use bevy_window::{PrimaryWindow, Window};

fn select_source(render: bool, window: bool) {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let server = thread::spawn(move || serve(listener, tx));
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/screenshot-{}-{}",
        std::process::id(),
        addr.port()
    ));
    let (log, messages) = mpsc::channel();
    let mut app = App::new();
    app.add_plugins(DuckpanelPlugin {
        key: "test".into(),
        options: Options {
            endpoint: format!("http://{addr}"),
            storage_directory: Some(dir.clone()),
            capture_errors: true,
            attach_screenshot: true,
            flush_at: 1,
            monotonic_clock: Some(Arc::new(|| 0.)),
            logger: Arc::new(move |line| log.send(line.to_owned()).unwrap()),
            ..Default::default()
        },
    })
    .insert_resource(FallbackErrorHandler(previous))
    .add_systems(Update, fail);
    if render {
        app.insert_sub_app(RenderApp, SubApp::new());
    }
    if window {
        app.world_mut().spawn((Window::default(), PrimaryWindow));
    }
    app.finish();
    app.cleanup();
    app.update();
    let wanted = app.world().resource::<Duckpanel>().screenshot_wanted();
    if !wanted {
        app.update();
        // Both reports must arrive with the clock frozen, before flush cancels pending shots.
        for _ in 0..2 {
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
        }
    }
    app.world().resource::<Duckpanel>().flush();
    drop(app);
    drop(TcpStream::connect(addr).unwrap());
    let reports = server.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(wanted, render && window);
    if !wanted {
        assert_eq!(reports.len(), 2);
        assert!(reports.iter().all(|p| p.get("$attachments").is_none()));
        assert_eq!(
            messages
                .try_iter()
                .filter(|line| line == "duckpanel: screenshots are not available here")
                .count(),
            1
        );
    }
}

#[test]
fn headless() {
    select_source(false, true);
}

#[test]
fn rendered_primary_window() {
    select_source(true, true);
}

#[test]
fn no_primary_window() {
    select_source(true, false);
}
