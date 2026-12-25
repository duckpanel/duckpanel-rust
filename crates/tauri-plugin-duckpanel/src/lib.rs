mod commands;
mod stack;
mod watchdog;

use std::time::{Duration, Instant};
use tauri::{
    Manager, Runtime,
    plugin::{Builder, TauriPlugin},
};

/// A timed HTTP call. Dropping it without calling [`HttpCall::end`] skips it.
pub struct HttpCall(duckpanel::CallTimer);

impl HttpCall {
    /// Finish timing with the response status, or `None` if no response arrived.
    pub fn end(self, status: Option<u16>) {
        self.0.end(status);
    }
}

/// Start timing an HTTP call from Rust with any client, including inside a command.
/// Use the web SDK for web view `fetch` and XHR calls.
///
/// Returns `None` when the app has no managed Duckpanel client, for example
/// before plugin setup or if initialization failed.
pub fn request<R: Runtime>(app: &impl Manager<R>, method: &str, url: &str) -> Option<HttpCall> {
    let client = app.try_state::<duckpanel::Client>()?;
    Some(HttpCall(client.start_call(method, url)))
}

pub fn init<R: Runtime>(key: &str, mut options: duckpanel::Options) -> TauriPlugin<R> {
    let key = key.to_owned();
    const EXIT_TIMEOUT: Duration = Duration::from_secs(3);
    let mut last_exit_wait: Option<Instant> = None;
    Builder::new("duckpanel")
        .js_init_script(include_str!("init.js"))
        .invoke_handler(tauri::generate_handler![
            commands::painted,
            commands::time,
            commands::time_end,
            commands::screen,
            commands::route,
            commands::route_name,
            commands::screen_load,
            commands::track,
            commands::group,
            commands::identify,
            commands::register,
            commands::set_user_properties,
            commands::set_once,
            commands::increment,
            commands::reset,
            commands::opt_in,
            commands::opt_out,
            commands::has_opted_out,
            commands::capture_error,
            commands::flush
        ])
        .setup(move |app, _| {
            if options.storage_directory.is_none() {
                options.storage_directory = Some(app.path().app_data_dir()?.join("duckpanel"));
            }
            options
                .app_version
                .get_or_insert_with(|| app.package_info().version.to_string());
            options.sdk_name = Some("tauri");
            if options.capture_errors && options.native_crashes.is_none() {
                options.native_crashes = Some(true);
            }
            let threshold = options.hang_threshold;
            let hang_error = options.hang_error;
            let hangs = options.performance.hangs;
            if let Some(client) = duckpanel::Client::new(&key, options) {
                app.manage(commands::Painted::default());
                watchdog::start(app, &client, threshold, hang_error, hangs);
                app.manage(client);
            }
            Ok(())
        })
        .on_event(move |app, event| match event {
            tauri::RunEvent::WindowEvent { event, .. } => window_event(app, event),
            tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit => {
                if last_exit_wait.is_some_and(|end| end.elapsed() < EXIT_TIMEOUT) {
                    return;
                }
                let Some(state) = app.try_state::<duckpanel::Client>() else {
                    return;
                };
                let client = state.inner().clone();
                let (tx, rx) = std::sync::mpsc::channel();
                tauri::async_runtime::spawn_blocking(move || {
                    let _ = tx.send(client.flush());
                });
                let _ = rx.recv_timeout(EXIT_TIMEOUT);
                // Even a full timeout must cover the following Exit. A cancelled
                // quit can flush again once this cooldown expires.
                last_exit_wait = Some(Instant::now());
            }
            _ => {}
        })
        .build()
}

fn window_event<R: Runtime>(app: &tauri::AppHandle<R>, event: &tauri::WindowEvent) {
    if matches!(event, tauri::WindowEvent::Focused(false)) {
        let Some(state) = app.try_state::<duckpanel::Client>() else {
            return;
        };
        let client = state.inner().clone();
        tauri::async_runtime::spawn_blocking(move || client.background());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::{
        RunEvent, WindowEvent,
        test::{mock_builder, mock_context, noop_assets},
    };

    fn pending() -> (
        tauri::App<tauri::test::MockRuntime>,
        tempfile::TempDir,
        tiny_http::Server,
    ) {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let options = duckpanel::Options {
            storage_directory: Some(dir.path().into()),
            performance: duckpanel::PerformanceOptions {
                hangs: false,
                ..Default::default()
            },
            endpoint: format!("http://{}/", server.server_addr()),
            ..Default::default()
        };
        let app = mock_builder()
            .plugin(init("test", options))
            .build(mock_context(noop_assets()))
            .unwrap();
        app.state::<duckpanel::Client>()
            .track("pending", Default::default(), None);
        (app, dir, server)
    }

    #[test]
    fn focus_loss_saves_and_wakes_without_waiting() {
        let (app, dir, server) = pending();
        app.state::<duckpanel::Client>().record_frame(16.);
        let start = Instant::now();
        // MockRuntime cannot emit focus events and RunEvent::WindowEvent is non-exhaustive.
        window_event(app.handle(), &WindowEvent::Focused(false));
        assert!(start.elapsed() < Duration::from_millis(50));
        let _request = server
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert!(dir.path().read_dir().unwrap().flatten().any(|e| {
            e.path().extension().is_some_and(|x| x == "json")
                && serde_json::from_slice::<serde_json::Value>(&std::fs::read(e.path()).unwrap())
                    .unwrap()["outbox"][0]["count"]
                    == 2
        }));
        // Clear queued work before releasing the stalled request and temporary store.
        app.state::<duckpanel::Client>().opt_out();
    }

    #[test]
    fn prevented_exit_does_not_rearm_on_main_events_cleared() {
        let (app, _dir, _server) = pending();
        // An empty first flush returns immediately. A second flush would stall.
        app.state::<duckpanel::Client>().opt_out();
        let first = tauri::WebviewWindowBuilder::new(&app, "first", Default::default())
            .build()
            .unwrap();
        let mut requests = 0;
        let mut retry = None;
        app.run_return(move |handle, event| match event {
            RunEvent::Ready => first.close().unwrap(),
            RunEvent::ExitRequested { api, .. } => {
                requests += 1;
                if requests == 1 {
                    api.prevent_exit();
                    let client = handle.state::<duckpanel::Client>();
                    client.opt_in();
                    client.track("retry", Default::default(), None);
                }
            }
            RunEvent::MainEventsCleared if requests == 1 && retry.is_none() => {
                // MockRuntime removes the last window even when exit is prevented.
                let next = tauri::WebviewWindowBuilder::new(handle, "next", Default::default())
                    .build()
                    .unwrap();
                retry = Some(Instant::now());
                next.close().unwrap();
            }
            RunEvent::Exit => {
                let elapsed = retry.unwrap().elapsed();
                handle.state::<duckpanel::Client>().opt_out();
                assert_eq!(requests, 2);
                // The mock loop sleeps one second between turns.
                assert!(elapsed < Duration::from_secs(3), "retry took {elapsed:?}");
            }
            _ => {}
        });
    }

    #[test]
    fn exit_requested_and_exit_share_one_deadline() {
        let (app, _dir, server) = pending();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let mut start = Instant::now();
        let mut requested = false;
        let mut stalled = None;
        app.run_return(move |handle, event| match event {
            RunEvent::Ready => {
                start = Instant::now();
                window.close().unwrap();
            }
            RunEvent::ExitRequested { .. } => {
                assert!(!requested);
                requested = true;
                stalled = server.try_recv().unwrap();
                assert!(stalled.is_some());
            }
            RunEvent::Exit => {
                assert!(requested);
                assert!(stalled.is_some());
                assert!(start.elapsed() < Duration::from_millis(3100));
                handle.state::<duckpanel::Client>().opt_out();
            }
            _ => {}
        });
    }
}
