# Changelog

## 0.1.0 (2026-12-21)

- The device and server clients support duckpanel contract 1.2. An omitted or blank endpoint uses `DEFAULT_ENDPOINT`. An invalid explicit endpoint triggers a warning and leaves the client uninitialised.
- The device client supports identity, opt-out, event lifetimes and offline delivery. It journals each queued event and replays pending events on restart.
- Applications can report errors manually or enable panic capture for delivery on the next launch.
- The in-memory `ServerClient` supports request contexts and bounded shutdown. Errors without a distinct ID on the call or context use `$server`.
- The Bevy plugin provides a shared client resource and flushes on focus loss, suspend and exit.
- The Tauri plugin and private `@duckpanel/tauri` package share one client across webviews, capture webview errors and unhandled rejections, and flush on focus loss and quit.
