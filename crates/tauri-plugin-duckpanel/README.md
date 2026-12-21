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
permissions for trusted windows. This example grants all 12 commands to
the window labelled `main`. Keep any other permissions your app needs.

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

In `track(event, props?, ttl?)`, the lifetime accepts whole months, weeks
and days. Use `increment(name, by?)` to supply a different amount.
Call `await dp.reset()` on sign-out. Connect `await dp.optOut()` and
`await dp.optIn()` to the user's consent controls. Both `hasOptedOut()`
and `flush()` return promises that resolve to booleans.

Each call invokes `plugin:duckpanel|<command>` using the snake_case name,
for example `setUserProperties` invokes `plugin:duckpanel|set_user_properties`.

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
