# Changelog

## Unreleased

- `Duckpanel::group` (from the core client).

- Added the optional `screenshot` feature to capture the primary window automatically. By default, the plugin blacks out `DuckpanelMask` entities and Bevy text inputs. It skips the picture if it cannot safely apply the masks.
- Skip fully transparent frames and warn once when the window was not drawn.
- Added `bevy` as a dev-dependency for the windowed example only.

- Added `Options::native_crashes` for native crash reports on the next launch. With `capture_errors` on, `None` becomes `Some(true)`. Explicit values are preserved.
- Added `Options::hang_error` (default 2 s, zero disables it). The plugin reports long hangs with a stack, non-fatal on recovery or fatal on the next launch if the app dies.
- On supported macOS and Linux targets, debugger breaks no longer count as hangs. The SDK skips hang measurements and errors under a debugger.
- Adding these fields breaks `Options` literals that list every field. Add both fields or use `..Default::default()`.

- With `capture_errors`, report system errors at severity `Warning` or `Error` and preserve the game's error handler.
- Supply screenshots from your game, block capture with `DuckpanelNoCapture` and attach logs with `LogWriter`.
- Measure cold and warm starts, update hangs and frame times per screen.
- Measure screen loads with `Duckpanel::screen` or follow a resource with `duckpanel_screen`.
- Time HTTP calls with `Duckpanel::request`.

## 0.1.0 (2026-12-21)

- Added `DuckpanelPlugin` and the `Duckpanel` resource for Bevy 0.20, tested with 0.20.1.
- Start background flushes on focus loss and suspend, and wait for delivery on exit.
