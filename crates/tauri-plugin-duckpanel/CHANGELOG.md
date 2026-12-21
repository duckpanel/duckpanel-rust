# Changelog

## 0.1.0 (2026-12-21)

- Added the unpublished Tauri 2.13 plugin and private `@duckpanel/tauri` package. All webviews share one client with `sdk.name` set to `tauri`.
- Capture webview errors and unhandled rejections with WebKit and V8 frames. Enable Rust panic capture with `capture_errors`.
- Save and flush in the background on focus loss and wait up to three seconds on quit.
