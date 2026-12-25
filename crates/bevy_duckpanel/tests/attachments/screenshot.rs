use super::*;
use bevy_app::SubApp;
use bevy_render::RenderApp;
use bevy_window::{PrimaryWindow, Window};

fn exercise(
    render: bool,
    window: bool,
    mask: bool,
    count: usize,
    run: impl FnOnce(&mut App, &AtomicUsize),
) -> (Vec<Value>, Vec<Vec<u8>>, Vec<String>) {
    exercise_with_receiver(render, window, mask, count, |app, clock, _| run(app, clock))
}

fn exercise_with_receiver(
    render: bool,
    window: bool,
    mask: bool,
    count: usize,
    run: impl FnOnce(&mut App, &AtomicUsize, &mpsc::Receiver<Option<Vec<u8>>>),
) -> (Vec<Value>, Vec<Vec<u8>>, Vec<String>) {
    let clock = Arc::new(AtomicUsize::new(0));
    let now = clock.clone();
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
            monotonic_clock: Some(Arc::new(move || now.load(Relaxed) as f64)),
            mask,
            logger: Arc::new(move |line| log.send(line.to_owned()).unwrap()),
            ..Default::default()
        },
    })
    .insert_resource(FallbackErrorHandler(previous));
    if render {
        app.insert_sub_app(RenderApp, SubApp::new());
    }
    if window {
        app.world_mut().spawn((
            Window {
                resolution: (2, 2).into(),
                ..Default::default()
            },
            PrimaryWindow,
        ));
    }
    app.finish();
    app.cleanup();
    app.update();
    run(&mut app, &clock, &rx);
    let uploads = (0..count)
        .filter_map(|_| rx.recv_timeout(Duration::from_secs(10)).unwrap())
        .collect();
    app.world().resource::<Duckpanel>().flush();
    drop(app);
    drop(TcpStream::connect(addr).unwrap());
    let reports = server.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    (reports, uploads, messages.try_iter().collect())
}
fn select_source(render: bool, window: bool) {
    let (reports, _, messages) = exercise(render, window, true, 2, |app, _| {
        app.add_systems(Update, fail);
        app.update();
        app.update();
    });
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|p| p.get("$attachments").is_none()));
    assert_eq!(
        messages
            .into_iter()
            .filter(|line| line == "duckpanel: screenshots are not available here")
            .count(),
        1
    );
}

#[test]
fn headless() {
    select_source(false, true);
}

#[test]
fn rendered_primary_window() {
    let (reports, _, _) = exercise(true, true, true, 1, |app, _| {
        request(app);
        deliver(app, frame());
    });
    assert_eq!(reports[0]["$attachments"][0]["kind"], "screenshot");
}

#[test]
fn no_primary_window() {
    select_source(true, false);
}

use bevy::{
    asset::RenderAssetUsages,
    math::Vec2,
    reflect::{PartialReflect, ReflectMut},
};
use bevy_duckpanel::{DuckpanelMask, Regions};
use bevy_ecs::prelude::{Entity, With};
use bevy_image::Image;
use bevy_render::{
    render_resource::{Extent3d, TextureDimension, TextureFormat},
    view::screenshot::{Screenshot, ScreenshotCaptured},
};

fn frame() -> Image {
    Image::new(
        Extent3d {
            width: 2,
            height: 2,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        [240, 50, 10, 255].repeat(4),
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::MAIN_WORLD,
    )
}
fn shots(app: &mut App) -> Vec<Entity> {
    let w = app.world_mut();
    w.query_filtered::<Entity, With<Screenshot>>()
        .iter(w)
        .collect()
}
fn request(app: &mut App) {
    let dp = app.world().resource::<Duckpanel>();
    dp.capture_unhandled_with("Oops", "error", vec![], Default::default());
    assert!(dp.screenshot_wanted());
    app.update();
    assert!(!app.world().resource::<Duckpanel>().screenshot_wanted());
}
fn deliver(app: &mut App, image: Image) {
    let entities = shots(app);
    assert_eq!(entities.len(), 1);
    app.world_mut().trigger(ScreenshotCaptured {
        entity: entities[0],
        image,
    });
}
fn uploaded(mask: bool, prepare: impl FnOnce(&mut App, &mut Image)) -> Vec<u8> {
    let (_, uploads, _) = exercise(true, true, mask, 1, |app, _| {
        let mut image = frame();
        prepare(app, &mut image);
        request(app);
        deliver(app, image);
    });
    assert_eq!(uploads.len(), 1);
    uploads.into_iter().next().unwrap()
}
fn encoded(pixel: [u8; 4]) -> Vec<u8> {
    duckpanel::encode_screenshot(&pixel.repeat(4), 2, 2, &Regions::none_needed(), true)
        .unwrap()
        .bytes
}
#[test]
fn masked_ui() {
    use bevy_ui::{ComputedNode, ComputedUiTargetCamera, UiGlobalTransform};
    let bytes = uploaded(true, |app, _| {
        let cam = app.world_mut().spawn(bevy_camera::Camera::default()).id();
        let mut target = ComputedUiTargetCamera::default();
        let ReflectMut::Struct(fields) = target.reflect_mut() else {
            panic!()
        };
        fields.field_mut("camera").unwrap().apply(&Some(cam));
        app.world_mut().spawn((
            DuckpanelMask,
            ComputedNode {
                size: Vec2::splat(8.),
                ..Default::default()
            },
            UiGlobalTransform::default(),
            target,
        ));
    });
    assert_eq!(bytes, encoded([0, 0, 0, 255]));
}
#[test]
fn bgra() {
    let bytes = uploaded(true, |_, image| {
        image.texture_descriptor.format = TextureFormat::Bgra8Unorm
    });
    assert_eq!(bytes, encoded([10, 50, 240, 255]));
}
#[test]
fn zero_marks() {
    assert_eq!(uploaded(true, |_, _| {}), encoded([240, 50, 10, 255]));
}
#[test]
fn mask_off() {
    assert_eq!(
        uploaded(false, |app, _| {
            app.world_mut().spawn(DuckpanelMask);
        }),
        encoded([240, 50, 10, 255])
    );
}
fn rejected(change: impl FnOnce(&mut Image), reason: &str) {
    let (reports, _, logs) = exercise(true, true, true, 1, |app, _| {
        request(app);
        let mut image = frame();
        change(&mut image);
        deliver(app, image);
    });
    assert!(reports[0].get("$attachments").is_none());
    assert!(logs.contains(&format!("duckpanel: screenshot skipped: {reason}")));
}
#[test]
fn resized() {
    rejected(
        |i| i.texture_descriptor.size.width = 3,
        "frame size changed",
    )
}
#[test]
fn unsupported() {
    rejected(
        |i| i.texture_descriptor.format = TextureFormat::Rgba16Float,
        "unsupported frame format",
    )
}
#[test]
fn wrong_length() {
    rejected(|i| i.data = Some(vec![0; 15]), "unexpected frame length")
}
#[test]
fn missing_data() {
    rejected(|i| i.data = None, "unexpected frame length")
}
fn skipped(mask: bool, prepare: impl FnOnce(&mut App)) {
    let (reports, _, logs) = exercise(true, true, mask, 2, |app, clock| {
        prepare(app);
        for t in [0, 2000] {
            clock.store(t, Relaxed);
            request(app);
            assert!(shots(app).is_empty());
        }
    });
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|p| p.get("$attachments").is_none()));
    assert_eq!(
        logs.iter()
            .filter(|l| l.starts_with("duckpanel: screenshot skipped: "))
            .count(),
        1
    );
}
#[test]
fn missing_bounds() {
    skipped(true, |app| {
        app.world_mut().spawn(DuckpanelMask);
    })
}
#[test]
fn window_gone() {
    skipped(false, |app| {
        let w = app.world_mut();
        let id = w
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(w)
            .unwrap();
        w.despawn(id);
    })
}
#[test]
fn blocked_at_capture() {
    let (reports, _, _) = exercise(true, true, true, 1, |app, _| {
        app.world_mut().spawn(DuckpanelNoCapture);
        request(app);
        assert!(shots(app).is_empty());
    });
    assert!(reports[0].get("$attachments").is_none());
}
#[test]
fn one_in_flight() {
    let (reports, _, _) = exercise(true, true, true, 2, |app, clock| {
        request(app);
        let first = shots(app);
        assert_eq!(first.len(), 1);
        // Release the core's pending report while Bevy still owns the observer.
        app.world().resource::<Duckpanel>().flush();
        clock.store(2000, Relaxed);
        request(app);
        assert_eq!(shots(app), first);
    });
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|p| p.get("$attachments").is_none()));
}
#[test]
fn despawn_allows_retry() {
    let (_, uploads, _) = exercise(true, true, true, 2, |app, clock| {
        request(app);
        let first = shots(app)[0];
        app.world_mut().despawn(first);
        // Release the core's pending report while Bevy still owns the observer.
        app.world().resource::<Duckpanel>().flush();
        clock.store(2000, Relaxed);
        request(app);
        deliver(app, frame());
    });
    assert_eq!(uploads.len(), 1);
}
fn excluded(report: impl FnOnce(&mut App)) {
    exercise(true, true, true, 0, |app, _| {
        report(app);
        assert!(!app.world().resource::<Duckpanel>().screenshot_wanted());
        assert!(shots(app).is_empty());
    });
}
#[test]
fn handled() {
    excluded(|app| {
        app.world()
            .resource::<Duckpanel>()
            .capture_error(&std::io::Error::other("handled"), Default::default())
    })
}
#[test]
fn panic_report() {
    excluded(|app| {
        app.add_systems(Update, || -> () { panic!("panic") });
        assert!(catch_unwind(AssertUnwindSafe(|| app.update())).is_err());
    })
}
#[cfg(all(
    any(target_os = "macos", target_os = "linux"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
#[test]
fn hang() {
    let (reports, _, _) = exercise(true, true, true, 1, |app, _| {
        let dp = app.world().resource::<Duckpanel>();
        let handle = duckpanel::ThreadHandle::current();
        let stack = thread::spawn(move || duckpanel::sample(&handle))
            .join()
            .unwrap()
            .unwrap();
        dp.hang_stack(stack, dp.hang_epoch());
        dp.record_hang(5000.);
        assert!(!dp.screenshot_wanted());
        assert!(shots(app).is_empty());
    });
    assert_eq!(reports[0]["$mechanism"], "hang");
    assert!(reports[0].get("$attachments").is_none());
}

#[test]
fn replaced_window_allows_retry() {
    let (_, uploads, _) = exercise(true, true, true, 2, |app, clock| {
        request(app);
        let first = shots(app)[0];
        let w = app.world_mut();
        let window = w
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(w)
            .unwrap();
        w.despawn(window);
        w.spawn((
            Window {
                resolution: (2, 2).into(),
                ..Default::default()
            },
            PrimaryWindow,
        ));
        app.world().resource::<Duckpanel>().flush();
        clock.store(2000, Relaxed);
        request(app);
        assert!(!shots(app).contains(&first));
        deliver(app, frame());
    });
    assert_eq!(uploads.len(), 1);
}

#[test]
fn undrawn_window_warns_once_and_skips_only_fully_transparent_frames() {
    let (reports, _, messages) = exercise_with_receiver(true, true, true, 0, |app, clock, rx| {
        use TextureFormat::{Bgra8UnormSrgb, Rgba8UnormSrgb};
        let mut uploads = vec![];
        for (format, pixel) in [
            (Bgra8UnormSrgb, [0; 4]),
            (Rgba8UnormSrgb, [0; 4]),
            (Bgra8UnormSrgb, [10, 50, 240, 1]),
            (Rgba8UnormSrgb, [240, 50, 10, 1]),
        ] {
            let mut image = frame();
            image.texture_descriptor.format = format;
            let data = image.data.as_mut().unwrap();
            data.fill(0);
            data[..4].copy_from_slice(&pixel);
            request(app);
            deliver(app, image);
            let entity = shots(app)[0];
            app.world_mut().despawn(entity);
            let upload = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(upload.is_some(), pixel[3] != 0);
            uploads.extend(upload);
            clock.fetch_add(2000, Relaxed);
        }
        assert_eq!(uploads[0], uploads[1]);
    });
    assert_eq!(
        reports
            .iter()
            .filter(|p| p.get("$attachments").is_none())
            .count(),
        2
    );

    assert_eq!(
        messages
            .iter()
            .filter(|s| *s == "duckpanel: screenshot skipped: window was not drawn")
            .count(),
        1
    );
}
