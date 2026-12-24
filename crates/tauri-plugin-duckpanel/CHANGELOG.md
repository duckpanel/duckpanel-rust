# Changelog

## Unreleased

- Measure cold start and Rust main-thread hangs. Time Rust HTTP calls with `request`.
- Added `time`, `timeEnd`, `screen`, `route` and `routeName` to the JavaScript wrapper. Both `screen` and `route` measure screen loads.
- The `duckpanel:default` permission set includes the new commands.

## 0.1.0 (2026-12-21)

- Added the unpublished Tauri 2.13 plugin and private `@duckpanel/tauri` package. All webviews share one client with `sdk.name` set to `tauri`.
- Capture webview errors and unhandled rejections with WebKit and V8 frames. Enable Rust panic capture with `capture_errors`.
- Save and flush in the background on focus loss and wait up to three seconds on quit.
