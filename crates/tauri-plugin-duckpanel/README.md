# Duckpanel for Tauri 2

## Quick start

With Rust 1.97.1 and Tauri 2.13.x (`~2.13.1`), run these commands in `src-tauri`.

```sh
cargo add duckpanel
cargo add tauri-plugin-duckpanel
```

Set `DUCKPANEL_KEY` to the project key at build time. Register the plugin
once to use the hosted default (`https://ingest.duckpanel.io`).

```rust
pub fn run() {
    const KEY: &str = env!("DUCKPANEL_KEY");
    tauri::Builder::default()
        .plugin(tauri_plugin_duckpanel::init(KEY, Default::default()))
        .run(tauri::generate_context!())
        .expect("failed to run app");
}
```

Tauri manages one Rust client per app. All webviews share its identity,
consent and queue. Storage defaults to the `duckpanel` subdirectory of the
app data directory. `app_version` defaults to the app package version.
The plugin sets `sdk_name` to `tauri`.

## Self-hosting

Pass `duckpanel::Options { endpoint: env!("DUCKPANEL_ENDPOINT").to_owned(), ..Default::default() }`
as the second argument to `init`. See [Self-hosting](../../README.md#self-hosting)
for path prefixes and validation.

## Grant access

In `src-tauri/capabilities/default.json`, add `duckpanel:default` to the
permissions for trusted windows. The default set includes the timing, screen,
route, screen load and paint commands. This example grants all commands
to the window labelled `main`. Keep any other permissions your app needs.

```json
{
  "identifier": "default",
  "description": "Allow the main window to use Duckpanel",
  "windows": ["main"],
  "permissions": ["core:default", "duckpanel:default"]
}
```

## Call from a webview

The optional `@duckpanel/tauri` wrapper is private. With access to the SDK checkout, follow [Development](#development) before using this example.

```ts
import * as dp from "@duckpanel/tauri";

dp.captureErrors();

async function openProject(userId: string) {
  if (await dp.hasOptedOut()) return;
  await dp.identify(userId);
  await dp.register({ surface: "desktop" });
  await dp.setUserProperties({ plan: "pro" });
  await dp.setOnce({ firstSurface: "desktop" });
  await dp.increment("opens");
  await dp.track("project_opened", { source: "menu" }, { days: 30 });
}

async function reportFailure(error: Error) {
  await dp.captureError({
    name: error.name, message: error.message, stack: error.stack,
    context: { action: "open_project" }
  });
  return dp.flush();
}
```

Call `await dp.group("company", "acme", { plan: "pro" })` to set account properties and tag future events, or `await dp.group("company", null)` to forget the account.

In `track(event, props?, ttl?)`, the lifetime accepts whole months, weeks
and days. Use `increment(name, by?)` to supply a different amount.
Call `await dp.reset()` on sign-out. Connect `await dp.optOut()` and
`await dp.optIn()` to the user's consent controls. Both `hasOptedOut()`
and `flush()` return promises that resolve to booleans.

Each call invokes `plugin:duckpanel|<command>` using the snake_case name,
for example `setUserProperties` invokes `plugin:duckpanel|set_user_properties`.

## Measuring

### From JavaScript

- Call `await dp.time(name)` before an operation and `await dp.timeEnd(name, props)`
  when it finishes. The properties are optional.
- Call `await dp.screen("Cart")` for a named screen or `await dp.route(path)`
  to use a normalised path. Both measure their own `$screen_load` from the
  call until the next animation frame after the Rust command completes.
- Use `await dp.routeName(path)` to get the normalised name without changing
  the screen.

Automatic route-change screen loads, web vitals, `fetch`/XHR timings and
long tasks belong to the web SDK. The plugin does not forward them yet.
Webviews provide no native frame timings, so the plugin sends no `$frame_stats`.

### From Rust

Cold `$app_start` runs from plugin setup to the first webview paint.
An injected script estimates first paint with two successive animation
frame callbacks. Only the first report per launch counts. Desktop apps
do not report warm starts.

A watchdog thread waits 100 ms between pings to the Rust main thread.
It records `$hang` when the delay before a ping runs reaches
`options.hang_threshold` (default 500 ms, minimum 250 ms). To filter out
system sleep, it discards a cycle if its own wait overruns by at least
half the threshold.

Set `options.hang_error` to a `Duration` (default 2 s). The watchdog takes
one sample of the Rust main thread's stack when a ping waits past that delay. A recovered hang sends a non-fatal
`Hang` error alongside `$hang`. If the app dies during the hang, the next
launch reports the saved hang as fatal. `Duration::ZERO` or disabling
`capture_errors` turns off the error. Disabling `performance.hangs` also
turns off the measurement. On [supported targets](../../README.md#platforms-and-limits),
a debugger suppresses both and any saved hang is discarded at startup.

Call `tauri_plugin_duckpanel::request(&app, method, url)` before sending
an HTTP request from Rust. It returns `None` before setup. If it returns
`Some(call)`, use `call.end(Some(status))` for a response or `call.end(None)`
for no response. Only finished calls count towards `$network_stats`.
Use `options.network_name` to rename or omit endpoints.

Use `options.performance` to disable individual measurements.
`options.performance_sample_rate` applies to screen loads and network
calls. Cold starts and hangs are independent of the sample rate.

## Error capture

Call `captureErrors()` once per webview. It installs window listeners for
`error` and `unhandledrejection`. Repeated calls are idempotent, so each
event is forwarded once to `capture_error`. For handled errors, pass
`name`, `message` and optional `stack` and `context` to `captureError()`.

The resulting `$error` uses the name as `$error_type`, the message as
`$error_message` and supplied context as `$context`. The plugin parses
WebKit/Safari `fn@url:line:col` and V8 `at fn (url:line:col)` stacks into
`$frames` (up to 100 frames, 1 KiB per text field). Missing or unparseable
stacks yield empty frames without raising a JavaScript error.

Separately, `capture_errors: true` enables the Rust panic hook. It makes a
best-effort write of fatal reports to the journal for delivery on the next
launch. See [panic capture limitations](../../README.md#panic-capture).

Since 0.1.0, reports forwarded by `captureErrors()` have changed to
`$handled: false` for uncaught errors and unhandled rejections.
Manual `captureError()` calls still set `$handled: true`.

### Native crashes

This covers the Rust side only. The web SDK still reports webview errors.

With `capture_errors` on, the plugin changes `native_crashes: None` to
`Some(true)`. Explicit values win. `Some(false)` turns capture off.
`Some(true)` enables it even with `capture_errors` off.

The Rust panic hook and signal handler affect the whole process. The SDK
reports native crashes on the next launch. A debugger gets the signal first
and usually stops the crash before the handler runs. Native crashes and
hang errors have no screenshot or log attached.

See [platforms and limits](../../README.md#platforms-and-limits).
On unsupported targets, including Windows, enabling native capture logs
`duckpanel: native crash capture is not available on this platform`
once per client at startup and installs no native crash handler.

### Readable native crashes

In the workspace `Cargo.toml`, use

```toml
[profile.release]
debug = "line-tables-only"
split-debuginfo = "packed"
```

On macOS, this creates `target/release/<bin>.dSYM` with the same UUID as
the binary. Keep that bundle. On Linux, keep the unstripped binary with
its GNU build ID. Set
`DUCKPANEL_UPLOAD_TOKEN` in the environment. Never commit it.
After `cargo build --release`, run `npx duckpanel symbols upload target/release`.
See [Readable native crashes](../../README.md#readable-native-crashes).

In `tauri.conf.json`, you can run the upload before bundling.

```json
"build": { "beforeBundleCommand": "npx duckpanel symbols upload target/release" }
```

Keep using the web SDK's upload for webview source maps.

### Device logs

Create a `duckpanel::LogWriter::new()` before building the app. Set
`attach_logs: true` and `Options::log_writer` to `Some(writer.clone())`.
Give another clone to your Rust logger. For example, in a `log::Log`
implementation, use `std::io::Write` and call
`writeln!(writer.clone(), "{}", record.args())` for each record you want
to include. This example is not compiled here.

The SDK sends [logs](../../README.md#logs) without redaction. The plugin
does not capture the webview console. Use the web SDK for console output.

With `attach_logs` on, the panic hook writes your app's recent log text to disk
beside the saved report for upload at the next launch. The SDK deletes the log
after upload, after 24 hours, on opt-out or reset, or if logs are off at the
next start. Panic reports never include screenshots.

### Screenshots

Tauri has no cross-platform way to capture the webview. Setting
`attach_screenshot: true` only logs a warning.

## Focus and quit

On `WindowEvent::Focused(false)` the plugin saves and wakes the worker in
the background. On `RunEvent::ExitRequested` or `RunEvent::Exit` it waits
up to three seconds for a flush. It skips further exit events for three
seconds after that wait, so an immediate follow-up exit does not wait
again. It never loops. Persisted unsent events resume on the next launch.

## Development

These commands assume the SDK checkout and app are sibling directories.
From the app root, build the local ESM package and type declarations with
tsup, then install it by path.

```sh
guest=../duckpanel-rust/crates/tauri-plugin-duckpanel/guest-js
(cd "$guest" && env -u npm_config_allow_scripts npm ci && npm run build)
env -u npm_config_allow_scripts npm install "$guest"
```
