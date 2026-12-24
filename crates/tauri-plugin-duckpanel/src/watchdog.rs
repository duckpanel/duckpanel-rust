use duckpanel::{Client, PerformanceKind};
use std::{sync::mpsc, thread, time::Duration};
use tauri::{AppHandle, Runtime};

pub fn start<R: Runtime>(
    app: &AppHandle<R>,
    client: &Client,
    threshold: Duration,
    hangs: bool,
) -> Option<thread::JoinHandle<()>> {
    if !hangs {
        return None;
    }
    // Match the minimum applied by Client::new.
    let tolerance_ms = threshold.max(Duration::from_millis(250)).as_secs_f64() * 500.;
    let app = app.clone();
    let client = client.clone();
    thread::Builder::new()
        .name("duckpanel-watchdog".into())
        .spawn(move || {
            while cycle(&client, tolerance_ms, thread::sleep, |ping| {
                app.run_on_main_thread(ping)
            }) {}
        })
        .ok()
}

// Stop if the runtime rejects or drops a ping. Only one can be outstanding.
fn cycle(
    client: &Client,
    tolerance_ms: f64,
    sleep: impl FnOnce(Duration),
    post: impl FnOnce(Box<dyn FnOnce() + Send>) -> tauri::Result<()>,
) -> bool {
    const INTERVAL: Duration = Duration::from_millis(100);
    let before = client.monotonic_ms();
    sleep(INTERVAL);
    let posted = client.monotonic_ms();
    if !client.measures(PerformanceKind::Hangs)
        || posted - before - INTERVAL.as_secs_f64() * 1000. >= tolerance_ms
    {
        return true;
    }
    let client = client.clone();
    let (done, wait) = mpsc::channel();
    post(Box::new(move || {
        client.record_hang(client.monotonic_ms() - posted);
        let _ = done.send(());
    }))
    .is_ok()
        && wait.recv().is_ok()
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    };
    use std::time::Duration;
    use tauri::test::{mock_builder, mock_context, noop_assets};

    #[test]
    fn ping_delay_excludes_sleep_and_respects_consent() {
        for (sleep, delay, expected) in [(100, 700, true), (100, 300, false), (350, 700, false)] {
            let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let clock = Arc::new(AtomicU64::new(0));
            let now = clock.clone();
            let client = duckpanel::Client::new(
                "test",
                duckpanel::Options {
                    endpoint: "http://127.0.0.1:0".into(),
                    storage_directory: Some(storage.path().into()),
                    monotonic_clock: Some(Arc::new(move || now.load(Relaxed) as f64)),
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(cycle(
                &client,
                250.,
                |duration| {
                    assert_eq!(duration, Duration::from_millis(100));
                    clock.store(sleep, Relaxed);
                },
                |ping| {
                    clock.fetch_add(delay, Relaxed);
                    ping();
                    Ok(())
                }
            ));
            let events = common::measurements(&client, &storage);
            if expected {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0]["event"], "$hang");
                assert_eq!(events[0]["props"]["$duration_ms"], 700);
            } else {
                assert!(events.is_empty());
            }
            client.opt_out();
            assert!(cycle(
                &client,
                250.,
                |_| {},
                |_| panic!("posted while opted out")
            ));
        }
    }

    #[test]
    fn disabled_hangs_start_no_thread() {
        let app = mock_builder().build(mock_context(noop_assets())).unwrap();
        let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let options = duckpanel::Options {
            endpoint: "http://127.0.0.1:0".into(),
            storage_directory: Some(storage.path().into()),
            performance: duckpanel::PerformanceOptions {
                hangs: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let hangs = options.performance.hangs;
        let client = duckpanel::Client::new("test", options).unwrap();
        assert!(start(app.handle(), &client, Duration::from_millis(500), hangs).is_none());
    }

    #[test]
    fn opted_out_launch_starts_watchdog_for_later_opt_in() {
        let app = mock_builder().build(mock_context(noop_assets())).unwrap();
        let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let options = duckpanel::Options {
            endpoint: "http://127.0.0.1:0".into(),
            storage_directory: Some(storage.path().into()),
            opt_out_by_default: true,
            performance: duckpanel::PerformanceOptions {
                hangs: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let hangs = options.performance.hangs;
        let client = duckpanel::Client::new("test", options).unwrap();
        assert!(client.has_opted_out());
        assert!(start(app.handle(), &client, Duration::from_millis(500), hangs).is_some());
    }
}
