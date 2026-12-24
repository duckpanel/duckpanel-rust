# Changelog

## Unreleased

- With `capture_errors`, report system errors at severity `Warning` or `Error` and preserve the game's error handler.
- Supply screenshots from your game, block capture with `DuckpanelNoCapture` and attach logs with `LogWriter`.
- Measure cold and warm starts, update hangs and frame times per screen.
- Measure screen loads with `Duckpanel::screen` or follow a resource with `duckpanel_screen`.
- Time HTTP calls with `Duckpanel::request`.

## 0.1.0 (2026-12-21)

- Added `DuckpanelPlugin` and the `Duckpanel` resource for Bevy 0.20, tested with 0.20.1.
- Start background flushes on focus loss and suspend, and wait for delivery on exit.
