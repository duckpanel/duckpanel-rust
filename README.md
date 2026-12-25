# Duckpanel Rust SDK

## Quick start

With Rust 1.85 or newer, install the SDK from the registry.

```sh
cargo add duckpanel
```

For [Bevy](#bevy), also run `cargo add bevy_duckpanel`. For [Tauri](#tauri),
run `cargo add duckpanel` and `cargo add tauri-plugin-duckpanel` in `src-tauri`.

Set `DUCKPANEL_KEY` to your project key. With default options, the client
uses `duckpanel::DEFAULT_ENDPOINT` (`https://ingest.duckpanel.io`) under
contract 1.3. Keep the client alive for the application's lifetime.

```rust
fn main() -> Result<(), std::env::VarError> {
    let key = std::env::var("DUCKPANEL_KEY")?;
    let client = duckpanel::init(&key, Default::default()).expect("invalid endpoint");
    client.track("app_started", Default::default(), None);
    Ok(())
}
```

## Self-hosting

Set `DUCKPANEL_ENDPOINT` to your server's base URL and pass it explicitly.
The SDK never reads the environment itself. Use the same `endpoint` field
on `ServerOptions` for the server client.

```rust
fn connect() -> Result<Option<duckpanel::Client>, std::env::VarError> {
    let key = std::env::var("DUCKPANEL_KEY")?;
    let options = duckpanel::Options {
        endpoint: std::env::var("DUCKPANEL_ENDPOINT")?,
        ..Default::default()
    };
    Ok(duckpanel::init(&key, options))
}
```

An omitted, empty or whitespace-only endpoint selects the hosted default.
Supply an absolute HTTP or HTTPS URL without a query or fragment. The SDK
removes trailing slashes and keeps the path prefix, so `/prefix/` becomes
`/prefix/v1/batch?key=…` for event delivery.

An invalid explicit endpoint produces this warning.

```text
duckpanel: invalid endpoint; expected an http(s) base URL without query or fragment
```

Initialisation returns `None` and the client stays uninitialised. It sends
nothing and never falls back to the hosted default. A later call with a
valid endpoint works.

## Identify users and track events

Run `cargo add serde_json` for the JSON properties and lifetimes in this example.

```rust
use duckpanel::{Options, Properties, init};
use serde_json::json;

fn main() -> Result<(), std::env::VarError> {
    let client = init(&std::env::var("DUCKPANEL_KEY")?, Options {
        ttl: Some(json!({"months": 1})),
        ..Options::default()
    }).expect("invalid endpoint");

    client.identify("account-42");
    let mut props = Properties::new();
    props.insert("level".into(), json!(3));
    client.track("level_started", props, Some(json!({"days": 7})));
    client.track("level_finished", Properties::new(), None);
    client.reset(); // Sign out.
    Ok(())
}
```

The shorter lifetime wins. Here the first event lasts seven days and the second inherits one calendar month. Use whole months, weeks or days totaling 1 to 3650 days.

Delivery runs on a background thread. Calling `client.flush()` or dropping the last handle waits up to five seconds for delivery. Pending events are saved for restart.

## Custom timings

On a device, call `client.time("checkout")` before the work and
`client.time_end("checkout", Default::default())` afterwards. Starting the
same name again restarts the timer. The SDK sends a `$timing` event with
the elapsed milliseconds and any properties passed at the end.

On the server, `server.time(user_id, "checkout")` or
`request.time("checkout")` returns an `Option<ServerTimer>`. If you get
`Some(timer)`, call `timer.end(Default::default())` once. The timer keeps
the user ID and excludes default and request properties.

## Screens

Call `client.screen("Checkout")` to add a breadcrumb and set the
`$screen_name` on subsequent error reports. For paths, use
`client.screen(&duckpanel::route_name("/orders/42?tab=details"))`.
The helper removes queries and fragments and replaces ID-like segments
with `*`, giving `/orders/*`.

## Performance options

The core measures nothing automatically. For integrations,
`Options::performance` provides six switches, all enabled by default
(`app_start`, `screen_load`, `web_vitals`, `hangs`, `frames` and `network`).
`Options::performance_sample_rate` ranges from 0 to 1 and defaults to 1.
Sampling applies per installation to screen loads, frames and network
calls. Custom timings remain available at every rate.

See what the plugins measure in [Bevy](crates/bevy_duckpanel/README.md#measuring)
and [Tauri](crates/tauri-plugin-duckpanel/README.md#measuring).

## Offline storage

The client appends each queued event to a local journal before returning.
The worker groups event saves into a full snapshot about every 100 ms.
Identity, registered properties, consent and batch changes trigger immediate
snapshots, as do flush and shutdown.

A hard process kill loses no completed journal write. On restart the client
replays entries newer than the snapshot and ignores an incomplete final line.
A power cut may lose about 100 ms of events. The SDK does not call `fsync`,
so this estimate is no guarantee.

## Device opt-out

Call `client.opt_out()` to clear pending events and stop collection. Check the saved choice with `client.has_opted_out()`. Call `client.opt_in()` when the user opts back in.

## Manual error capture

Pass a caught error and context to the client. Manual capture works with default options. Automatic panic capture is off by default.

```rust
fn report(client: &duckpanel::Client, error: &dyn std::error::Error) {
    let mut context = duckpanel::Properties::new();
    context.insert("operation".into(), serde_json::json!("save"));
    client.capture_error(error, context);
}
```

## Panic capture

Set `Options::capture_errors` to `true` to install a process-wide panic hook.
Keep the first enabled client alive. The hook writes fatal reports to the journal
for delivery on the next launch, then calls the previous hook.

For panics, the hook waits for `before_send` on a separate thread before
writing anything. Returning `None` or panicking drops the report.
With `panic = "abort"`, a panic inside `before_send` aborts the process
before any report is written. The callback must never take locks the app
might hold while panicking.

Capture is best effort. The hook skips the report if the journal lock is busy.
If the client state lock is busy, the report may lack the event trail and
automatic properties.

## Native crashes

`Options::native_crashes` is an `Option<bool>`. It defaults to `None`.
The core installs a signal handler only for `Some(true)`. Bevy and Tauri
use `Some(true)` when you leave it at `None` and enable `capture_errors`.
Set `Some(false)` to opt out. `ServerClient` never installs a signal handler.

The panic hook and signal handler both affect the whole process. The first
client to enable native capture installs the handler. It catches SIGSEGV,
SIGBUS, SIGILL, SIGFPE, SIGABRT, SIGTRAP and SIGSYS. It writes a record to
a file opened in advance, then calls the previous handler so other tools
and system crash reports still work. If the file can't be opened, the SDK
logs one warning and skips installation. Another library can replace the
handler later.

If your app or a library recovers from a crash signal, set
`native_crashes: Some(false)`. For example, a JIT or WebAssembly runtime
may use guard pages, and a JVM may handle signals internally. Duckpanel
records the crash before the previous handler can recover. The next launch
then reports a false crash, and native crash and hang capture stop for
the rest of the original run.

A child process forked without `exec` inherits the handler. Duckpanel
reports a crash in that child as a crash in the app.

The handler is installed even under a debugger. The debugger gets the
signal first, so a crash usually stops there and goes unreported.

On the next launch, the SDK sends an `$error` with `$mechanism: "signal"`,
`$handled: false` and `$fatal: true`. Each frame has an address and, when
known, a module. `$modules` lists file names, base addresses, debug IDs
and architectures. The report also carries the screen, the session and
the newest breadcrumbs (up to about 12 KiB).

The panic hook still reports panics. With `panic = "unwind"`, the SDK
treats SIGABRT on the same thread within one second of the last panic as
part of that panic. With `panic = "abort"`, the same rule has no time limit.
A segfault after a caught panic still gets its own report.

### Platforms and limits

- Native crash capture and hang errors work on macOS and Linux only.
- Tested on macOS arm64 and x86_64 and Linux aarch64. Linux x86_64 is untested.
- Stack overflow capture relies on Rust's alternate signal stack on the main
  thread and threads started with `std::thread`. It doesn't cover foreign
  threads. macOS reports `Stack overflow`. Linux reports `SIGSEGV` with
  the message `Invalid memory access`.
- Linux refreshes the module list once a second. A library loaded just
  before the crash may be missing. On Linux x86_64, build with
  `RUSTFLAGS="-C force-frame-pointers=yes"` for full stacks. The walk can
  stop early in code built without frame pointers.
- Windows and other targets don't support native crash capture or hang
  errors yet. With `native_crashes: Some(true)`, including the plugin
  default with `capture_errors` on, each client logs
  `duckpanel: native crash capture is not available on this platform`
  once at startup and installs no native crash handler.
- The Rust SDK can't report out-of-memory exits on any platform, including macOS.

## Hang errors

The core has no main loop. Bevy watches frames and Tauri watches main-thread
pings. Set `Options::hang_error` to a `Duration` (default 2 s).
`Duration::ZERO` turns off hang errors. If a nonzero value is below
`hang_threshold`, the SDK raises it to that threshold and logs a warning.

The watchdog takes no stack sample until a frame or ping passes
`hang_error`. It then samples once, briefly suspending the thread on
macOS or signalling it on Linux. If the thread resumes between checks
(100 ms apart), you may get only the usual `$hang` measurement.

When the hang ends, the SDK reports a `Hang` error with `$mechanism: "hang"`
and `$fatal: false` alongside `$hang`. If the app dies during the hang,
the next launch reports the saved hang with `$fatal: true`. A native crash
takes precedence over a saved hang.

Set `performance.hangs` to `false` to disable both reports.
`capture_errors: false` disables the error alone. On supported targets,
the SDK skips both sampling and `$hang` under a debugger. It sends no hang
error and deletes any saved hang found at startup without sending it.

## Error privacy and storage

Native frames and modules use file names only. Rust panic locations include
the paths written into the build on the developer's machine, sent as they are.
The error's message is sent as it is. To remove anything private from it, edit `$error_message` in `before_send`.
The callback also runs for native reports on the next launch.
Native crashes and hang errors have no screenshot or log attached.

The SDK keeps crash and hang records in its storage directory. It removes
them on opt-out, on reset and after processing them. It discards unreadable
records and unknown file format versions. A partial crash record can still
supply the first frame.

## Readable native crashes

Keep debug info in your release build. In the workspace `Cargo.toml`, use

```toml
[profile.release]
debug = "line-tables-only"
split-debuginfo = "packed"
```

`debug = true` also works. You can ship a stripped binary
(`strip = "symbols"`) if you keep the matching debug files for upload.

- On macOS, the default `"unpacked"` leaves a debug map pointing to object
  files. Setting `split-debuginfo = "packed"` creates
  `target/release/<bin>.dSYM`. Its UUID matches the binary's.
- On Linux, keep the unstripped binary or run
  `objcopy --only-keep-debug <bin> <bin>.debug` before stripping.
  Pass `-C link-arg=-Wl,--build-id` to rustc to get a GNU build ID.
  Without one the module has no debug ID. Duckpanel can group its frames
  but can't turn their addresses into function names and source lines.

Cargo has no after-build step. Run this command after `cargo build --release`
with the debug files in the upload directory.

```sh
npx duckpanel symbols upload target/release [--url U] [--wait [--timeout S]]
```

Set `DUCKPANEL_UPLOAD_TOKEN` in the environment. Never commit it.
Without a token the command prints one line and exits with status 0.

Duckpanel has no symbols for system libraries. Those frames show the
function name if the device supplied one, or the module and address.

## Error attachments

Device attachments are off by default. In `Options`, enable `attach_logs`,
`attach_screenshot` or both. The default `attach_on`, `AttachOn::Unhandled`,
covers unhandled or fatal reports. Use `AttachOn::All` to include handled errors.

The SDK holds up to 10 attachments totalling at most 5 MiB in memory.
It uploads one only if your project's server settings accept that kind and
the server requests it by name in its response. Opt-out and reset clear them.

Use `before_attachment` to review each candidate. Return `true` to keep it or
`false` to drop it. Check `info.kind` and the report's own `info.screen_name`,
`info.error_type`, `info.handled` and `info.fatal`. You can edit `info.lines` for logs.

### Logs

A log attachment contains your app's own output, whatever you write to
`LogWriter`. **The SDK sends it without redaction.** The server scrubs secrets
on upload. Create a writer with `LogWriter::new()` and set `Options::log_writer`
to `Some(writer.clone())`, or get one from `client.log_writer()` after startup.

The writer records nothing before the client exists, while opted out or with
`attach_logs` off. It keeps the last 500 lines, up to 2 KiB per line and
256 KiB total. The SDK compresses the log with gzip.

With `attach_logs` on, the panic hook writes your app's recent log text to disk
beside the saved report for upload at the next launch. The SDK deletes the log
after upload, after 24 hours, on opt-out or reset, or if logs are off at the
next start. Panic reports never include screenshots.

### Screenshots

The core relies on integrations for pictures. With the `screenshot` feature,
[Bevy](crates/bevy_duckpanel/README.md#screenshots) captures the primary window
automatically. Leave `mask` on
(the default) to black out supplied regions. Set `no_screenshot_on` to screen
names or patterns. Matching covers the whole name, respects case and treats
`*` as a wildcard. A non-empty list also blocks screenshots on unknown screens.

The SDK limits JPEGs to 1,280 pixels on the longest side and 300 KiB.
If the first JPEG is too large, it retries once at lower quality, then drops
the image if it still exceeds the limit.

JPEG encoding is based in part on the work of the Independent JPEG Group.

## Server

Use the same `duckpanel` crate as in the [quick start](#quick-start). Create one `duckpanel::ServerClient` at startup and share cheap clones across handlers. In an Axum app, put the client in router state and pass it with the authenticated user's ID to a helper like `checkout`. The example simulates one request using `DUCKPANEL_KEY`.

```rust
use duckpanel::{ServerClient, ServerOptions};
fn checkout(client: &ServerClient, user_id: &str) {
    client.track(user_id, "checkout_started", Default::default(), Default::default());
}
fn main() {
    let client = ServerClient::new(&std::env::var("DUCKPANEL_KEY").unwrap(), ServerOptions::default()).expect("invalid endpoint");
    checkout(&client, "user-42");
    println!("Undelivered: {}", client.shutdown().undelivered);
}
```

### Request identity and properties

Supply a nonempty string `distinct_id` on every event and user update. A missing or invalid ID triggers a warning and drops the call. `client.context(distinct_id, props)` binds both values to one request. Concurrent handles never share IDs or properties. An explicit ID takes precedence for a call through `request.with_id(other_id)`.

The client never remembers a user between calls. It has no sessions, `identify`, `reset`, `register`, `opt_out` or `opt_in`. Check consent in your handler before tracking.

Properties merge in order, with later values winning — `default_props`, automatic properties, request properties, then caller properties. Automatic properties include `$platform` (`server`), `$runtime` (`rust`) and `$runtime_version` (the compiler version when available). For imports, pass `TrackOptions { time: Some(unix_ms), ..Default::default() }` to `track` to override the server clock with Unix milliseconds.

### Errors

Only `capture_error` allows an omitted ID. An explicit valid `distinct_id` on the call takes precedence over the request handle's ID. If the call omits the ID, `capture_error` uses the handle's ID. With neither an ID nor a handle, it uses the fixed literal `$server`. Automatic panic reports also use `$server`. The SDK never generates or stores this ID as identity. An explicitly empty or non-string ID (including `null`) triggers a warning and drops the report even with a valid request handle. The environment defaults to `production`.

Manual capture always works. Automatic capture is off by default because the panic hook affects the whole process. The device signal handler is also process-wide. Server clients never install it. Set `capture_errors: true` to opt in and keep the first enabled client alive. The hook chains the previous hook and preserves normal crash behaviour.

### Delivery and shutdown

The queue lives entirely in memory. Nothing goes to disk, including a spool file. Rust has no standard end-of-request hook (`per_request`). Call `client.flush()` at request end if needed, or shut down there if the process ends with the request.

Call `client.shutdown()` before exit, for example from a drop guard. The SDK leaves termination signals to the application because replacing its handlers could change how the process exits. Shutdown stops timers, flushes and returns a `ShutdownReport` with the `undelivered` count. Later calls warn and do nothing. Dropping the last clone also attempts a best-effort flush. Both waits are bounded by `shutdown_timeout_ms`, which defaults to 5000 and is clamped to 0–60000 with a warning.

## Bevy

For Bevy 0.20, add [bevy_duckpanel](crates/bevy_duckpanel/README.md) alongside the core dependency. The plugin requires Rust 1.97.1.

Add `DuckpanelPlugin` to your Bevy app and request `Res<Duckpanel>` in systems. The resource dereferences to the core client.

```rust
use bevy::prelude::*;
use bevy_duckpanel::{Duckpanel, DuckpanelPlugin};

fn main() -> Result<(), std::env::VarError> {
    App::new()
        .add_plugins(DefaultPlugins)
        .add_plugins(DuckpanelPlugin {
            key: std::env::var("DUCKPANEL_KEY")?,
            options: Default::default(),
        })
        .add_systems(Startup, game_started)
        .run();
    Ok(())
}

fn game_started(dp: Res<Duckpanel>) {
    dp.track("game_started", Default::default(), None);
}
```

When a window loses focus or Bevy sends `AppLifecycle::WillSuspend` or `Suspended`, the plugin starts a flush without waiting for delivery. On `AppExit`, it waits up to five seconds. Pending events carry over to the next launch.

## Tauri

The [Tauri plugin and JavaScript guide](crates/tauri-plugin-duckpanel/README.md) covers registration, permissions and webview calls. All webviews share one Rust client per app, with `sdk.name` set to `tauri`. Call `captureErrors()` in each webview for uncaught errors and unhandled rejections. Enable `capture_errors` for Rust panics and, by default, native crashes.

Focus loss starts a background save and flush. On quit, the plugin waits up to three seconds for delivery. Persisted events carry over to the next launch.

## Conformance

The Rust SDK meets Duckpanel contract 1.3. The core adapter declares `logs`
and runs the log scenarios through the real panic hook. Only the core adapter skips the screenshot scenarios.

- [Device report](docs/conformance/contract-1.3.txt) — 64 PASS, 13 SKIP, 0 FAIL. Skipped rules include C-PLAT-1, C-PLAT-5, C-PLAT-8, C-PLAT-9, C-PERF-1, C-PERF-3, C-PERF-4, C-HANG-1, C-HANG-2, C-ATT-2, C-ATT-3, C-ATT-5 and C-ATT-7.
- [Bevy device report](docs/conformance/contract-1.3-bevy.txt) — 68 PASS, 9 SKIP, 0 FAIL. The adapter runs the plugin in a headless Bevy app with real unhandled system errors and a test image source, so the suite checks attachment rules while the [windowed example](crates/bevy_duckpanel/examples/screenshot.rs) verifies capture. Skipped rules include C-PLAT-1, C-PLAT-5, C-PLAT-8, C-PLAT-9, C-PERF-1, C-PERF-3, C-PERF-4, C-HANG-1 and C-HANG-2.
- [Server report](docs/conformance/contract-1.3-server.txt) — 46 PASS, 1 SKIP, 0 FAIL. The suite automatically skips C-SRV-8 because Rust lacks `per_request`. The server adapter's hello declares `"capabilities":["server","context","instances","exceptions","await_flush","gzip"],"skips":{}`.
