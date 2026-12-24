use bevy_app::{App, Update};
use bevy_duckpanel::{Duckpanel, DuckpanelAppExt, DuckpanelPlugin};
use bevy_ecs::prelude::*;
use bevy_window::{AppLifecycle, WindowFocused};
use duckpanel::Options;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

#[derive(Resource, Default)]
struct Work(i64);

static LOCK: Mutex<()> = Mutex::new(());

fn exercise(options: Options, run: impl FnOnce(&mut App, &AtomicI64, &Path)) {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../target/measuring-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let clock = Arc::new(AtomicI64::new(0));
    let now = clock.clone();
    let mut app = App::new();
    let work_clock = clock.clone();
    app.add_plugins(DuckpanelPlugin {
        key: "test".into(),
        options: Options {
            endpoint: "http://127.0.0.1:0".into(),
            storage_directory: Some(dir.clone()),
            monotonic_clock: Some(Arc::new(move || now.load(Relaxed) as f64)),
            flush_interval: Duration::from_secs(600),
            ..options
        },
    })
    .init_resource::<Work>()
    .add_systems(Update, move |work: Res<Work>| {
        work_clock.fetch_add(work.0, Relaxed);
    });
    run(&mut app, &clock, &dir);
    drop(app);
    fs::remove_dir_all(dir).unwrap();
}

// Port zero leaves the frozen batches in the local outbox.
fn events(dir: &Path, name: &str) -> Vec<Value> {
    let path = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|f| f.path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let mut result = vec![];
    for batch in saved["outbox"].as_array().unwrap() {
        let bytes: Vec<u8> = serde_json::from_value(batch["body"].clone()).unwrap();
        let body: Value =
            serde_json::from_reader(flate2::read::GzDecoder::new(&bytes[..])).unwrap();
        for event in body["events"].as_array().unwrap() {
            if event["event"] == name {
                result.push(event["props"].clone());
            }
        }
    }
    result
}

fn finish(app: &App, clock: &AtomicI64) {
    clock.fetch_add(60_000, Relaxed);
    let dp = app.world().resource::<Duckpanel>();
    dp.run_due();
    dp.start_flush();
}
fn buckets(normal: u64, slow: u64) -> Value {
    json!([0, 0, 0, normal, 0, 0, 0, 0, 0, 0, 0, 0, slow, 0, 0, 0])
}
fn update(app: &mut App, ms: i64) {
    app.world_mut().resource_mut::<Work>().0 = ms;
    app.update();
}

#[test]
fn steady_frames() {
    exercise(Options::default(), |app, clock, dir| {
        app.world().resource::<Duckpanel>().screen("Game");
        for _ in 0..6 {
            update(app, 16);
        }
        finish(app, clock);
        let stats = events(dir, "$frame_stats");
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0]["$scene"], "Game");
        assert_eq!(stats[0]["$buckets"], buckets(5, 0));
    });
}
#[test]
fn idle_gap_is_only_a_frame() {
    exercise(Options::default(), |app, clock, dir| {
        update(app, 0);
        clock.fetch_add(700, Relaxed);
        update(app, 0);
        finish(app, clock);
        assert_eq!(events(dir, "$frame_stats")[0]["$buckets"], buckets(0, 1));
        assert!(events(dir, "$hang").is_empty());
    });
}
#[test]
fn work_is_a_hang_and_a_frame() {
    exercise(Options::default(), |app, clock, dir| {
        update(app, 16);
        update(app, 700);
        update(app, 0);
        finish(app, clock);
        let hangs = events(dir, "$hang");
        assert_eq!(hangs.len(), 1);
        assert_eq!(hangs[0]["$duration_ms"], 700);
        assert_eq!(events(dir, "$frame_stats")[0]["$buckets"], buckets(1, 1));
    });
}
fn pause(off: impl Message, on: impl Message) {
    exercise(Options::default(), |app, clock, dir| {
        update(app, 16);
        update(app, 16);
        app.world_mut().write_message(off);
        let start = Instant::now();
        update(app, 700);
        assert!(start.elapsed() < Duration::from_millis(50));
        assert_eq!(events(dir, "$frame_stats")[0]["$buckets"], buckets(1, 0));
        update(app, 700);
        app.world_mut().write_message(on);
        update(app, 700);
        update(app, 0);
        finish(app, clock);
        let stats = events(dir, "$frame_stats");
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[1]["$buckets"], buckets(0, 1));
        assert!(events(dir, "$hang").is_empty());
    });
}
#[test]
fn focus() {
    let focus = |focused| WindowFocused {
        window: Entity::PLACEHOLDER,
        focused,
    };
    pause(focus(false), focus(true));
}
#[test]
fn suspend() {
    pause(AppLifecycle::Suspended, AppLifecycle::WillResume);
    pause(AppLifecycle::WillSuspend, AppLifecycle::Running);
}
#[test]
fn first_and_backwards_frames_are_skipped() {
    exercise(Options::default(), |app, clock, dir| {
        clock.store(100, Relaxed);
        update(app, 700);
        clock.store(50, Relaxed);
        update(app, 700);
        update(app, -1);
        finish(app, clock);
        assert!(events(dir, "$frame_stats").is_empty());
        assert!(events(dir, "$hang").is_empty());
    });
}
#[test]
fn switches() {
    for mode in ["opted out", "all off", "frames off"] {
        let mut options = Options::default();
        if mode != "opted out" {
            options.performance.frames = false;
        }
        if mode == "all off" {
            options.performance.hangs = false;
            options.performance.app_start = false;
            options.performance.screen_load = false;
        }
        exercise(options, |app, clock, dir| {
            if mode == "opted out" {
                app.world().resource::<Duckpanel>().opt_out();
            }
            update(app, 16);
            update(app, 700);
            finish(app, clock);
            assert!(events(dir, "$frame_stats").is_empty());
            assert_eq!(
                events(dir, "$hang").len(),
                usize::from(mode == "frames off")
            );
        });
    }
}

#[test]
fn cold_start() {
    for (enabled, ms) in [(true, 812), (true, 60001), (false, 812)] {
        let mut options = Options::default();
        options.performance.app_start = enabled;
        exercise(options, |app, clock, dir| {
            update(app, ms);
            for _ in 1..10 {
                update(app, 16);
            }
            finish(app, clock);
            let starts = events(dir, "$app_start");
            if enabled && ms == 812 {
                assert_eq!(starts.len(), 1);
                assert_eq!(starts[0]["$start_kind"], "cold");
                assert_eq!(starts[0]["$duration_ms"], 812);
            } else {
                assert!(starts.is_empty());
            }
        });
    }
}

#[test]
fn warm_start() {
    exercise(Options::default(), |app, clock, dir| {
        update(app, 16);
        update(app, 16);
        app.world_mut().write_message(AppLifecycle::Suspended);
        update(app, 1000);
        app.world_mut().write_message(AppLifecycle::WillResume);
        update(app, 300);
        update(app, 16);
        update(app, 16);
        finish(app, clock);
        let starts = events(dir, "$app_start");
        assert_eq!(starts.len(), 2);
        assert_eq!(starts[1]["$start_kind"], "warm");
        assert_eq!(starts[1]["$duration_ms"], 300);
    });
}

#[test]
fn manual_screen() {
    exercise(Options::default(), |app, clock, dir| {
        app.add_systems(Update, |dp: Res<Duckpanel>, mut once: Local<bool>| {
            if !*once {
                dp.screen("Shop");
                *once = true;
            }
        });
        update(app, 47);
        update(app, 16);
        duckpanel::Client::screen(app.world().resource::<Duckpanel>(), "Core");
        update(app, 16);
        finish(app, clock);
        let loads = events(dir, "$screen_load");
        assert_eq!(loads.len(), 1);
        assert_eq!(loads[0]["$screen_name"], "Shop");
        assert_eq!(loads[0]["$duration_ms"], 47);
    });
}

#[derive(Resource)]
struct Level(u32);

#[test]
fn state_screens() {
    exercise(Options::default(), |app, clock, dir| {
        app.duckpanel_screen::<Level>(|l| format!("level-{}", l.0));
        update(app, 16);
        app.insert_resource(Level(1));
        update(app, 16);
        app.world()
            .resource::<Duckpanel>()
            .capture_error(&std::io::Error::other("test"), Default::default());
        update(app, 16);
        app.world_mut().resource_mut::<Level>().0 = 2;
        update(app, 240);
        update(app, 16);
        update(app, 16);
        app.world_mut().write_message(WindowFocused {
            window: Entity::PLACEHOLDER,
            focused: false,
        });
        app.world_mut().resource_mut::<Level>().0 = 3;
        update(app, 16);
        update(app, 16);
        finish(app, clock);
        let errors = events(dir, "$error");
        assert!(
            errors[0]["$trail"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["kind"] == "screen" && c["message"] == "level-1")
        );
        assert!(
            events(dir, "$frame_stats")
                .iter()
                .any(|p| p["$scene"] == "level-1")
        );
        let loads = events(dir, "$screen_load");
        assert_eq!(loads.len(), 2);
        assert_eq!(loads[0]["$screen_name"], "level-1");
        assert_eq!(loads[1]["$screen_name"], "level-2");
        assert_eq!(loads[1]["$duration_ms"], 240);
    });
}

#[test]
fn screen_switches() {
    for enabled in [false, true] {
        let mut options = Options::default();
        options.performance.screen_load = enabled;
        if enabled {
            options.performance_sample_rate = 0.;
        }
        exercise(options, |app, clock, dir| {
            app.insert_resource(Level(1))
                .duckpanel_screen::<Level>(|l| format!("level-{}", l.0));
            update(app, 16);
            update(app, 16);
            finish(app, clock);
            assert!(events(dir, "$screen_load").is_empty());
        });
    }
}

#[test]
fn network_calls() {
    fn assert_send<T: Send>() {}
    assert_send::<bevy_duckpanel::HttpCall>();

    for (status, ms, bucket) in [(Some(200), 35, 2usize), (None, 20, 1)] {
        exercise(Options::default(), |app, clock, dir| {
            let dp = app.world().resource::<Duckpanel>();
            let call = dp.request("get", "https://api.example.com/users/42?x=1");
            clock.fetch_add(ms, Relaxed);
            std::thread::spawn(move || call.end(status)).join().unwrap();
            finish(app, clock);
            let stats = events(dir, "$network_stats");
            assert_eq!(stats.len(), 1);
            assert_eq!(stats[0]["$endpoint"], "api.example.com/users/*");
            assert_eq!(stats[0]["$method"], "GET");
            assert_eq!(stats[0]["$buckets"][bucket], 1);
            assert_eq!(stats[0]["$failed"], u64::from(status.is_none()));
        });
    }
}

#[test]
fn network_dropped_or_disabled() {
    for enabled in [true, false] {
        let mut options = Options::default();
        options.performance.network = enabled;
        exercise(options, |app, clock, dir| {
            let dp = app.world().resource::<Duckpanel>();
            let call = dp.request("get", "https://api.example.com/users/42?x=1");
            clock.fetch_add(35, Relaxed);
            if enabled {
                drop(call);
            } else {
                call.end(Some(200));
            }
            finish(app, clock);
            assert!(events(dir, "$network_stats").is_empty());
        });
    }
}

#[cfg(all(
    any(target_os = "macos", target_os = "linux"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
mod hangs {
    use super::*;
    use std::{process::Command, thread};

    fn app(dir: &Path) -> App {
        configured_app(dir, Options::default())
    }

    fn configured_app(dir: &Path, options: Options) -> App {
        let mut app = unstarted(dir, options);
        app.update();
        app
    }

    fn unstarted(dir: &Path, options: Options) -> App {
        let mut app = App::new();
        app.add_plugins(DuckpanelPlugin {
            key: "test".into(),
            options: Options {
                endpoint: "http://127.0.0.1:0".into(),
                storage_directory: Some(dir.into()),
                capture_errors: true,
                flush_interval: Duration::from_secs(600),
                ..options
            },
        });
        app
    }

    fn skipped_block(case: &str, prepare: impl FnOnce(&mut App)) {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = directory(case);
        let mut first = unstarted(&dir, Options::default());
        prepare(&mut first);
        first.add_systems(Update, |_: &mut World| stuck(3000));
        first.update();
        drop(first);
        let saved = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "hang"));
        let next = app(&dir);
        next.world().resource::<Duckpanel>().start_flush();
        drop(next);
        let errors = events(&dir, "$error");
        fs::remove_dir_all(dir).unwrap();
        assert_eq!((saved, errors.len()), (false, 0));
    }

    #[test]
    fn skipped_first_update() {
        skipped_block("first", |_| {});
    }

    #[test]
    fn skipped_unfocused_update() {
        skipped_block("unfocused", |app| {
            app.update();
            app.world_mut().write_message(WindowFocused {
                window: Entity::PLACEHOLDER,
                focused: false,
            });
            app.update();
        });
    }

    #[inline(never)]
    fn stuck(ms: u64) {
        thread::sleep(Duration::from_millis(ms));
        std::hint::black_box(ms);
    }

    fn block(ms: u64) -> Vec<Value> {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = directory(&ms.to_string());
        let mut app = app(&dir);
        app.add_systems(Update, move |_: &mut World| stuck(ms));
        app.update();
        app.world().resource::<Duckpanel>().start_flush();
        drop(app);
        let metrics = events(&dir, "$hang");
        let errors = events(&dir, "$error");
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(metrics.len(), 1);
        errors
    }

    // Kills and reaps the child on drop, even if the test panics first.
    struct Reap(std::process::Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn directory(case: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../target/hang-{case}-{}", std::process::id()))
    }

    #[test]
    fn hang_error_respects_threshold() {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = directory("threshold");
        let mut app = configured_app(
            &dir,
            Options {
                hang_threshold: Duration::from_secs(2),
                hang_error: Duration::from_secs(1),
                ..Default::default()
            },
        );
        app.add_systems(Update, |_: &mut World| stuck(1500));
        app.update();
        let saved = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "hang"));
        app.world().resource::<Duckpanel>().start_flush();
        drop(app);
        let errors = events(&dir, "$error");
        fs::remove_dir_all(dir).unwrap();
        assert!(!saved, "saved a hang below hang_threshold");
        assert!(errors.is_empty());
    }

    #[test]
    fn short_block() {
        assert!(block(1500).is_empty())
    }

    #[test]
    fn long_block() {
        let errors = block(2500);
        assert_eq!(errors.len(), 1);
        let e = &errors[0];
        assert_eq!(e["$error_type"], "Hang");
        assert_eq!(e["$mechanism"], "hang");
        assert_eq!(e["$fatal"], false);
        assert!(
            e["$frames"].as_array().unwrap().iter().any(|f| {
                // In-app frames carry addresses only, even on macOS.
                {
                    let start = stuck as *const () as u64;
                    let addr = u64::from_str_radix(
                        f["addr"].as_str().unwrap().trim_start_matches("0x"),
                        16,
                    )
                    .unwrap();
                    (start..start + 256).contains(&addr)
                }
            }),
            "{e}"
        );
    }

    #[test]
    fn killed_hang() {
        if let Some(dir) = std::env::var_os("BEVY_HANG_DIR") {
            let mut app = app(Path::new(&dir));
            app.add_systems(Update, |_: &mut World| -> () {
                loop {
                    thread::park()
                }
            });
            app.update();
            return;
        }
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = directory("killed");
        fs::create_dir(&dir).unwrap();
        let child = Reap(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "hangs::killed_hang"])
                .env("BEVY_HANG_DIR", &dir)
                .spawn()
                .unwrap(),
        );
        let start = Instant::now();
        let saved = loop {
            if fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .any(|e| e.path().extension().is_some_and(|x| x == "hang"))
            {
                break true;
            }
            if start.elapsed() > Duration::from_secs(12) {
                break false;
            }
            thread::sleep(Duration::from_millis(50));
        };
        drop(child);
        let next = app(&dir);
        next.world().resource::<Duckpanel>().start_flush();
        drop(next);
        let errors = events(&dir, "$error");
        fs::remove_dir_all(dir).unwrap();
        assert!(saved, "no saved hang");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["$error_type"], "Hang");
        assert_eq!(errors[0]["$fatal"], true);
    }
}
