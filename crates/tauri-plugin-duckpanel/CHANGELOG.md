# Changelog

## Unreleased

- `group()` from the web view; events now carry the session mark, release, current screen and accounts (from the core).

- Added `Options::native_crashes` for native crash reports on the next launch. With `capture_errors` on, `None` becomes `Some(true)`. Explicit values are preserved.
- Added `Options::hang_error` (default 2 s, zero disables it). The plugin reports long hangs with a stack, non-fatal on recovery or fatal on the next launch if the app dies.
- On supported macOS and Linux targets, debugger breaks no longer count as hangs. The SDK skips hang measurements and errors under a debugger.
- Adding these fields breaks `Options` literals that list every field. Add both fields or use `..Default::default()`.

- Attach device logs from your Rust logger, including panic logs saved for the next launch.
- Changed `captureErrors()` from `$handled: true` in 0.1.0 to `$handled: false` for uncaught webview errors and unhandled rejections. Manual `captureError()` stays handled.
- Measure cold start and Rust main-thread hangs. Time Rust HTTP calls with `request`.
- Added `time`, `timeEnd`, `screen`, `route` and `routeName` to the JavaScript wrapper. Both `screen` and `route` measure screen loads.
- The `duckpanel:default` permission set includes the new commands.

## 0.1.0 (2026-12-21)

- Added the unpublished Tauri 2.13 plugin and private `@duckpanel/tauri` package. All webviews share one client with `sdk.name` set to `tauri`.
- Capture webview errors and unhandled rejections with WebKit and V8 frames. Enable Rust panic capture with `capture_errors`.
- Save and flush in the background on focus loss and wait up to three seconds on quit.
