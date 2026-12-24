use duckpanel::{Client, PerformanceKind};
use std::{sync::mpsc, thread, time::Duration};
use tauri::{AppHandle, Runtime};

pub fn start<R: Runtime>(
    app: &AppHandle<R>,
    client: &Client,
    threshold: Duration,
    hang_error: Duration,
    hangs: bool,
) -> Option<thread::JoinHandle<()>> {
    if !hangs {
        return None;
    }
    // Match the minimum applied by Client::new.
    let threshold = threshold.max(Duration::from_millis(250));
    let tolerance_ms = threshold.as_secs_f64() * 500.;
    let error_ms = hang_error.max(threshold).as_secs_f64() * 1000.;
    let app = app.clone();
    let client = client.clone();
    thread::Builder::new()
        .name("duckpanel-watchdog".into())
        .spawn(move || {
            let handle = if client.hang_errors_on() {
                let (send, receive) = mpsc::channel();
                if app
                    .run_on_main_thread(move || {
                        let _ = send.send(duckpanel::ThreadHandle::current());
                    })
                    .is_err()
                {
                    return;
                }
                let Ok(handle) = receive.recv() else { return };
                Some(handle)
            } else {
                None
            };
            while cycle(
                &client,
                tolerance_ms,
                error_ms,
                || handle.as_ref().and_then(duckpanel::sample),
                thread::sleep,
                |ping| app.run_on_main_thread(ping),
            ) {}
        })
        .ok()
}

// Stop if the runtime rejects or drops a ping. Only one can be outstanding.
fn cycle(
    client: &Client,
    tolerance_ms: f64,
    error_ms: f64,
    sample: impl FnOnce() -> Option<duckpanel::NativeStack>,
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
    let clock = client.clone();
    let (done, wait) = mpsc::channel();
    if post(Box::new(move || {
        let _ = done.send(clock.monotonic_ms() - posted);
    }))
    .is_err()
    {
        return false;
    }
    let mut sampler = Some(sample);
    let elapsed = loop {
        match wait.recv_timeout(INTERVAL) {
            Ok(ms) => break ms,
            // The event loop dropped the ping (the app is exiting): a saved stack stays, so the next launch reports a fatal Hang, on purpose.
            Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if client.monotonic_ms() - posted >= error_ms
            && let Some(sample) = sampler.take()
            && client.measures(PerformanceKind::Hangs)
            && client.hang_errors_on()
            && let epoch = client.hang_epoch()
            && let Some(stack) = sample()
        {
            // The main thread may have resumed while we sampled it.
            match wait.try_recv() {
                Ok(ms) => break ms,
                Err(mpsc::TryRecvError::Disconnected) => return false,
                Err(mpsc::TryRecvError::Empty) => client.hang_stack(stack, epoch),
            }
        }
    };
    client.record_hang(elapsed);
    true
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

    #[cfg(all(
        any(target_os = "macos", target_os = "linux"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn pending_ping_samples_once_only_for_enabled_long_hangs() {
        for (enabled, delay, expected) in [(true, 700, 0), (false, 2500, 0), (true, 2500, 1)] {
            let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let clock = Arc::new(AtomicU64::new(0));
            let now = clock.clone();
            let client = Client::new(
                "test",
                duckpanel::Options {
                    endpoint: "http://127.0.0.1:0".into(),
                    storage_directory: Some(storage.path().into()),
                    monotonic_clock: Some(Arc::new(move || now.load(Relaxed) as f64)),
                    capture_errors: enabled,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(client.hang_errors_on(), enabled);
            let mut samples = 0;
            assert!(cycle(
                &client,
                250.,
                2000.,
                || {
                    samples += 1;
                    None
                },
                |_| {
                    clock.store(100, Relaxed);
                },
                |ping| {
                    clock.fetch_add(delay, Relaxed);
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(350));
                        ping();
                    });
                    Ok(())
                }
            ));
            assert_eq!(samples, expected);
            let events = common::measurements(&client, &storage);
            let hang = events
                .iter()
                .find(|event| event["event"] == "$hang")
                .unwrap();
            assert_eq!(hang["props"]["$duration_ms"], delay);
        }
    }

    #[cfg(all(
        any(target_os = "macos", target_os = "linux"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn sampled_stack_is_sent_unless_the_ping_arrived_while_sampling() {
        use std::sync::{Mutex, atomic::AtomicBool};
        // A real thread kept parked, sampled as the blocked main thread.
        let stop = Arc::new(AtomicBool::new(false));
        let (send, receive) = mpsc::channel();
        let parked = {
            let stop = stop.clone();
            thread::spawn(move || {
                send.send(duckpanel::ThreadHandle::current()).unwrap();
                while !stop.load(Relaxed) {
                    thread::park();
                }
            })
        };
        let handle = receive.recv().unwrap();
        let saved = |storage: &tempfile::TempDir| {
            storage
                .path()
                .read_dir()
                .unwrap()
                .flatten()
                .any(|e| e.path().extension().is_some_and(|x| x == "hang"))
        };
        for ping_while_sampling in [false, true] {
            let storage = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let clock = Arc::new(AtomicU64::new(0));
            let now = clock.clone();
            let client = Client::new(
                "test",
                duckpanel::Options {
                    endpoint: "http://127.0.0.1:0".into(),
                    storage_directory: Some(storage.path().into()),
                    monotonic_clock: Some(Arc::new(move || now.load(Relaxed) as f64)),
                    capture_errors: true,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(client.hang_errors_on());
            type Ping = Box<dyn FnOnce() + Send>;
            let slot: Arc<Mutex<Option<Ping>>> = Arc::default();
            let held = slot.clone();
            let dir = storage.path().to_owned();
            let mut sampled = false;
            assert!(cycle(
                &client,
                250.,
                2000.,
                || {
                    sampled = true;
                    let stack = duckpanel::sample(&handle);
                    assert!(stack.is_some());
                    if ping_while_sampling {
                        // The main thread resumes before the watchdog checks.
                        held.lock().unwrap().take().unwrap()();
                    }
                    stack
                },
                |_| clock.store(100, Relaxed),
                |ping| {
                    clock.fetch_add(2500, Relaxed);
                    if ping_while_sampling {
                        *slot.lock().unwrap() = Some(ping);
                    } else {
                        thread::spawn(move || {
                            // Ping once the stack is saved; a panic here
                            // drops the ping and fails the cycle.
                            let start = std::time::Instant::now();
                            while !dir
                                .read_dir()
                                .unwrap()
                                .flatten()
                                .any(|e| e.path().extension().is_some_and(|x| x == "hang"))
                            {
                                assert!(start.elapsed() < Duration::from_secs(10));
                                thread::sleep(Duration::from_millis(10));
                            }
                            ping();
                        });
                    }
                    Ok(())
                }
            ));
            assert!(sampled);
            assert!(!saved(&storage));
            let events = common::measurements(&client, &storage);
            assert_eq!(events.iter().filter(|e| e["event"] == "$hang").count(), 1);
            let errors: Vec<_> = events.iter().filter(|e| e["event"] == "$error").collect();
            if ping_while_sampling {
                assert!(errors.is_empty(), "{errors:?}");
            } else {
                assert_eq!(errors.len(), 1);
                let p = &errors[0]["props"];
                assert_eq!(p["$error_type"], "Hang");
                assert_eq!(p["$fatal"], false);
                assert!(!p["$frames"].as_array().unwrap().is_empty());
            }
        }
        stop.store(true, Relaxed);
        parked.thread().unpark();
        parked.join().unwrap();
    }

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
                2000.,
                || None,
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
                2000.,
                || None,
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
        assert!(
            start(
                app.handle(),
                &client,
                Duration::from_millis(500),
                Duration::from_secs(2),
                hangs
            )
            .is_none()
        );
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
        assert!(
            start(
                app.handle(),
                &client,
                Duration::from_millis(500),
                Duration::from_secs(2),
                hangs
            )
            .is_some()
        );
    }
}
