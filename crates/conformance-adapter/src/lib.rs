use bevy_app::{App, Update};
use bevy_duckpanel::{DuckpanelNoCapture, DuckpanelPlugin};
use bevy_ecs::{
    error::{BevyError, FallbackErrorHandler},
    prelude::{Entity, ResMut, Resource},
};
use duckpanel::{Client, Options, Properties};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

#[cfg(all(
    any(target_os = "macos", target_os = "linux"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
const CRASH: Option<fn() -> !> = Some(duckpanel::trigger_crash);
#[cfg(not(all(
    any(target_os = "macos", target_os = "linux"),
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
const CRASH: Option<fn() -> !> = None;

#[derive(Default, PartialEq)]
pub enum Mode {
    #[default]
    Core,
    Bevy,
}

#[derive(Resource, Default)]
struct Failure(Option<String>);

fn fail(mut failure: ResMut<Failure>) -> Result<(), BevyError> {
    match failure.0.take() {
        Some(message) => Err(BevyError::error(message)),
        None => Ok(()),
    }
}

fn screenshot(source: &Value, mask: bool) -> Option<duckpanel::Screenshot> {
    if mask && source["masking"] == "unavailable" {
        return None;
    }
    let shot = &source["screenshot"];
    let content_type = match shot["format"].as_str()? {
        "png" => "image/png",
        "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return None,
    };
    let bytes: usize = decode(&shot["bytes"]).ok()?;
    let retry = decode(&shot["reencoded_bytes"]).unwrap_or(bytes);
    Some(duckpanel::Screenshot {
        bytes: duckpanel::fit_screenshot(|step| {
            Some(vec![0; if step == 0 { bytes } else { retry }])
        })?,
        content_type,
    })
}

#[derive(Default)]
struct Adapter {
    mode: Mode,
    app: Option<App>,
    marker: Option<Entity>,
    source: Arc<Mutex<Value>>,
    client: Option<Client>,
    lines: Vec<String>,
    screen: Option<String>,
    last_init: Option<(String, Options)>,
    clock: Arc<Mutex<f64>>,
}

impl Adapter {
    fn feed(&self, c: &Client) {
        for line in &self.lines {
            c.record_log(line);
        }
    }
    fn start(&mut self, key: &str, options: Options) {
        if self.mode == Mode::Bevy {
            let attach = options.attach_screenshot;
            let mut app = App::new();
            app.insert_resource(FallbackErrorHandler(|_, _| {}))
                .init_resource::<Failure>()
                .add_systems(Update, fail)
                .add_plugins(DuckpanelPlugin {
                    key: key.into(),
                    options: Options {
                        capture_errors: true,
                        ..options
                    },
                });
            app.finish();
            app.cleanup();
            app.update();
            self.app = Some(app);
            self.marker = None;
            self.client = duckpanel::current(|_| {});
            if let Some(client) = self.client.as_ref().filter(|_| attach) {
                let source = self.source.clone();
                client.set_screenshot_source(Some(Arc::new(move |request| {
                    let shot = screenshot(&source.lock().unwrap(), request.mask());
                    request.complete(shot);
                })));
            }
        } else {
            self.client = duckpanel::init(key, options);
        }
        if let Some(c) = &self.client {
            self.feed(c);
        }
    }
}

pub fn run(mode: Mode) -> io::Result<()> {
    let mut capabilities = vec![
        "release_on_events",
        "session_start",
        "screen_on_events",
        "groups",
        "storage",
        "sync_storage",
        "instances",
        "exceptions",
        "await_flush",
        "gzip",
        "dev_environment",
        "logs",
    ];
    if CRASH.is_some() {
        // Panics, native crashes and saved hangs all keep their run's values.
        capabilities.extend(["native_frames", "previous_run"]);
    }
    let bevy = mode == Mode::Bevy;
    if bevy {
        capabilities.push("screenshot");
    }
    let mut skips = json!({
        "C-PLAT-5": "The library cannot read the caller's package version.",
        "C-PLAT-8": "Shell lifecycle callbacks require native tests.",
        "C-PLAT-9": "Native apps have no page lifecycle.",
    });
    if bevy {
        skips["C-PLAT-1"] = json!("The headless plugin adapter has no device metadata provider.");
        skips["C-PLAT-12"] =
            json!("The plugin has no console hook. App logs reach it only through LogWriter.");
        skips["C-PERF-1"] = json!(
            "The plugin measures app start from frames; this headless adapter drives frames per command and does not declare it."
        );
    } else {
        skips["C-PLAT-1"] = json!("The headless core has no device metadata provider.");
        skips["C-PLAT-11"] = json!("The core supports manual error capture only.");
        skips["C-PLAT-12"] = json!("The core has no console hook.");
    }
    let hello = json!({"hello": {
        "sdk": if bevy { "bevy" } else { duckpanel::SDK_NAME },
        "version": duckpanel::SDK_VERSION,
        "contract": "1.3",
        "capabilities": capabilities,
        "skips": skips
    }});
    println!("{hello}");
    let mut handle = Adapter {
        mode,
        ..Default::default()
    };
    for line in io::stdin().lines() {
        let command: Value = match serde_json::from_str(&line?) {
            Ok(c) => c,
            Err(e) => {
                println!("{}", json!({"id":null,"ok":false,"error":e.to_string()}));
                continue;
            }
        };
        let id = &command["id"];
        let response = match execute(&command, &mut handle) {
            Ok(value) => json!({"id":id,"ok":true,"value":value}),
            Err(error) => json!({"id":id,"ok":false,"error":error}),
        };
        println!("{response}");
        if let (Some("crash"), Some(crash)) = (command["cmd"].as_str(), CRASH) {
            io::stdout().flush()?;
            crash();
        }
        if command["cmd"] == "close" {
            break;
        }
    }
    Ok(())
}

fn warning(line: &str) {
    println!("{}", json!({"warning":line}));
}

fn options(v: &Value, clock: Arc<Mutex<f64>>) -> Result<Options, &'static str> {
    let mut o = Options {
        native_crashes: Some(true),
        endpoint: decode::<Option<String>>(&v["endpoint"])?.unwrap_or_default(),
        storage_directory: Some(
            env::var_os("DUCKPANEL_CONFORMANCE_STATE_DIR")
                .ok_or("missing state directory")?
                .into(),
        ),
        logger: Arc::new(warning),
        monotonic_clock: Some(Arc::new(move || *clock.lock().unwrap())),
        ttl: v.get("ttl").cloned(),
        environment: v["environment"].as_str().map(String::from),
        app_version: v["app_version"].as_str().map(String::from),
        release: v["release"].as_str().map(String::from),
        ..Options::default()
    };
    if let Some(n) = v.get("flush_at") {
        o.flush_at = decode(n)?;
    }
    if let Some(n) = v.get("max_queued_events") {
        o.max_queued_events = decode(n)?;
    }
    if let Some(n) = v.get("flush_interval_ms") {
        o.flush_interval = Duration::from_millis(decode(n)?);
    }
    if let Some(b) = v.get("capture_errors") {
        o.capture_errors = decode(b)?;
    }
    if let Some(b) = v.get("opt_out_by_default") {
        o.opt_out_by_default = decode(b)?;
    }
    if let Some(rate) = v.get("performance_sample_rate") {
        o.performance_sample_rate = rate.as_f64().unwrap_or(f64::NAN);
    }
    if v["attach_on"] == "all" {
        o.attach_on = duckpanel::AttachOn::All;
    }
    if let Some(names) = v.get("no_screenshot_on") {
        o.no_screenshot_on = decode(names)?;
    }
    for (name, field) in [
        ("attach_logs", &mut o.attach_logs),
        ("attach_screenshot", &mut o.attach_screenshot),
        ("mask", &mut o.mask),
    ] {
        if let Some(value) = v.get(name) {
            *field = decode(value)?;
        }
    }
    if v["before_attachment"] == "test" {
        o.before_attachment = Some(Arc::new(|info| {
            if info.kind != duckpanel::AttachmentKind::Log {
                return false;
            }
            let line = json!({
                "kind":"log",
                "screen_name":info.screen_name,
                "error_type":info.error_type,
                "handled":info.handled,
                "fatal":info.fatal,
                "count":info.lines.as_ref().map_or(0,Vec::len)
            });
            info.lines = Some(vec![line.to_string()]);
            true
        }));
    }
    let perf = &mut o.performance;
    for (key, field) in [
        ("app_start", &mut perf.app_start),
        ("screen_load", &mut perf.screen_load),
        ("web_vitals", &mut perf.web_vitals),
        ("hangs", &mut perf.hangs),
        ("frames", &mut perf.frames),
        ("network", &mut perf.network),
    ] {
        if let Some(value) = v["performance"].get(key) {
            *field = decode(value)?;
        }
    }
    Ok(o)
}

fn decode<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, &'static str> {
    serde_json::from_value(v.clone()).map_err(|_| "incorrect argument type")
}

fn execute(c: &Value, adapter: &mut Adapter) -> Result<Value, &'static str> {
    let string = |k: &str| c[k].as_str().ok_or("expected string");
    let props = |k: &str| -> Result<Properties, _> {
        c.get(k)
            .map(decode)
            .transpose()
            .map(Option::unwrap_or_default)
    };
    let cmd = string("cmd")?;
    let opts = &c["options"];
    macro_rules! client {
        () => {
            match duckpanel::current(warning) {
                Some(client) => client,
                None => return Ok(Value::Null),
            }
        };
    }
    match cmd {
        "endpoint" => {
            return Ok(json!(
                duckpanel::resolve_endpoint(c.get("endpoint"))
                    .inspect_err(|message| warning(message))
                    .ok()
            ));
        }
        "init" => {
            let key = string("key")?;
            let mut options = options(opts, adapter.clock.clone())?;
            // Per-command frames would emit $app_start in unrelated scenarios, so this adapter omits the app_start capability.
            if adapter.mode == Mode::Bevy && opts["performance"].get("app_start").is_none() {
                options.performance.app_start = false;
            }
            adapter.start(key, options.clone());
            adapter.last_init = Some((key.to_owned(), options));
            return Ok(Value::Null);
        }
        "route_name" => return Ok(json!(duckpanel::route_name(string("route")?))),
        "ttl_days" => {
            return Ok(json!(duckpanel::ttl_days(
                &c["ttl"],
                decode(&c["time_ms"])?
            )));
        }
        "crash" if CRASH.is_none() => return Err("native crashes not supported"),
        "crash" => {}
        "close" => {
            adapter.app = None;
            drop(adapter.client.take());
            return Ok(Value::Null);
        }
        "group" => client!().group_value(string("type")?, &c["group_id"], c.get("props")),
        "track" => client!().track(string("event")?, props("props")?, opts.get("ttl").cloned()),
        "identify" => client!().identify(string("user_id")?),
        "set" => client!().set_user_properties(props("props")?),
        "set_once" => client!().set_once(props("props")?),
        "register" => client!().register(props("props")?),
        "add" => {
            for (name, value) in props("props")? {
                client!().increment(&name, Some(decode(&value)?));
            }
        }
        "reset" => client!().reset(),
        "opt_out" => client!().opt_out(),
        "opt_in" => client!().opt_in(),
        "has_opted_out" => return Ok(json!(client!().has_opted_out())),
        "clock" => {
            *adapter.clock.lock().unwrap() += decode::<f64>(&c["advance_ms"])?;
            client!().run_due();
        }
        "attachment_source" => {
            // Each scenario supplies one source immediately after init. The current
            // ring receives it once, and later clients replay only the latest source.
            if adapter.mode == Mode::Bevy {
                *adapter.source.lock().unwrap() =
                    json!({"screenshot":c["screenshot"],"masking":c["masking"]});
            }
            adapter.lines = c.get("log").map(decode).transpose()?.unwrap_or_default();
            if let Some(client) = &adapter.client {
                adapter.feed(client);
            }
        }
        "mark_no_capture" => {
            if let Some(app) = &mut adapter.app {
                if decode(&c["on"])? {
                    adapter
                        .marker
                        .get_or_insert_with(|| app.world_mut().spawn(DuckpanelNoCapture).id());
                } else if let Some(entity) = adapter.marker.take() {
                    app.world_mut().despawn(entity);
                }
                app.update();
            }
        }
        "screen" | "route" => {
            let name = if cmd == "route" {
                duckpanel::route_name(string("path")?)
            } else {
                string("name")?.to_owned()
            };
            client!().screen(&name);
            adapter.screen = Some(name);
        }
        "time" => client!().time(string("name")?),
        "time_end" => client!().time_end(string("name")?, props("props")?),
        "flush" | "background" => {
            if cmd == "background" {
                client!().background();
            }
            client!().flush();
        }
        "capture_error" if c["unhandled"] == true => {
            let message = string("message")?.to_owned();
            if let Some(app) = &mut adapter.app {
                app.world_mut().resource_mut::<Failure>().0 = Some(message);
                app.update();
                return Ok(Value::Null);
            }
            let (key, mut options) = adapter.last_init.clone().ok_or("missing init")?;
            options.capture_errors = true;
            drop(adapter.client.take());
            let client =
                duckpanel::init(&key, options.clone()).ok_or("panic capture init failed")?;
            adapter.feed(&client);
            if let Some(name) = &adapter.screen {
                client.screen(name);
            }
            let _ = std::thread::spawn(move || panic!("{message}")).join();
            drop(client);
            adapter.start(&key, options);
        }
        "capture_error" => client!().capture_error(
            &io::Error::other(string("message")?.to_owned()),
            props("context")?,
        ),
        _ => return Err("unknown command"),
    }
    Ok(Value::Null)
}

#[test]
fn route_is_remembered_for_panic_capture() {
    let mut adapter = Adapter::default();
    let path = "/items/123";
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(format!("route-test-{}", std::process::id()));
    adapter.start(
        "test",
        Options {
            storage_directory: Some(dir.clone()),
            endpoint: "http://127.0.0.1:0".into(),
            ..Default::default()
        },
    );
    execute(&json!({"cmd":"route","path":path}), &mut adapter).unwrap();
    drop(adapter.client.take());
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(adapter.screen, Some(duckpanel::route_name(path)));
}

#[test]
fn unavailable_masking_only_blocks_masked_requests() {
    let source = json!({"screenshot":{"format":"png","bytes":42},"masking":"unavailable"});
    assert!(screenshot(&source, true).is_none());
    assert_eq!(screenshot(&source, false).unwrap().bytes.len(), 42);
}
