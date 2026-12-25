# Changelog

## Unreleased

- Server client: `TrackOptions::groups` is a new public field for sending accounts on one event. Use `..Default::default()` when constructing `TrackOptions`. The method `group(distinct_id, type, id, properties)` sends `$group_set`.

- New `group(type, id, properties)`: events carry the app's current accounts as `$groups`, remembered across launches and forgotten on `reset`.

- Ordinary events now carry the current screen as `$screen_name`.

- The first event of each session now carries `$session_start: true`.

- `$session_start`, `$groups`, `$referrer_host` and `$utm_*` passed by the app are dropped with a warning; only the SDK sets them. `$group_set` can no longer be tracked directly.

- Every event now carries the `release` option as `$release`, and `$environment` when the environment is not production, not only error reports.

- Added a headless Bevy conformance adapter and its [contract 1.3 device report](docs/conformance/contract-1.3-bevy.txt).

- Added `Options::native_crashes` for native crash reports on the next launch. The core defaults to `None` and requires `Some(true)`. Server clients never install a signal handler. Bevy and Tauri enable capture by default with `capture_errors`.
- Added `Options::hang_error` (default 2 s, zero disables it). Bevy and Tauri report long hangs with a stack, non-fatal on recovery or fatal on the next launch if the app dies.
- On supported macOS and Linux targets, debugger breaks no longer count as hangs. The SDK skips hang measurements and errors under a debugger.
- Linux arm64: native crash and hang stacks no longer lose frames that return through pointer-authenticated code (for example glibc callbacks).
- Crash and hang reports sent on the next launch now carry the release, app version and session of the run that crashed or hung, never the new run's. A value that run did not save is left out.
- Crash and hang reports sent on the next launch now carry the `$environment` of the run that crashed or hung instead of the new run's. Records saved by older versions send none.
- Adding these fields breaks `Options` literals that list every field. Add both fields or use `..Default::default()`.

- Opt into error attachments with `attach_logs`, `attach_screenshot` and `attach_on`. Review them with `before_attachment`. Uploads require server approval. Panic logs are saved to disk for the next launch.
- Mask and encode screenshots supplied by integrations as JPEG. Exclude screens with `no_screenshot_on`.
- Added `jpeg-encoder` pinned to `=0.6.1` under `(MIT OR Apache-2.0) AND IJG`.
- Bevy and Tauri measure starts, screen loads, hangs and HTTP calls. Bevy also summarises frame times per screen.
- The core records frames without locks. Plugins share internal recorders for starts, screen loads, hangs and requests.
- Set `hang_threshold` to adjust hang detection and `network_name` to rename or omit endpoints.

- Server panic reports from `capture_errors` now send `$fatal: false` unless the build aborts on panic, because an unwinding panic may still be caught.
- Measure custom timings with device `time` and `time_end` or independent server timer handles from `ServerClient::time` and `ServerContext::time`.
- Use `screen` to record a breadcrumb and include `$screen_name` on device errors. Use `route_name` to normalise paths.
- Error reports include `$mechanism`. Runtime columns move from one-based to zero-based. Missing or zero runtime columns are omitted. Caller-supplied frames stay unchanged.
- Both clients refuse SDK performance event names in `track`.
- Device options now include `performance` switches and `performance_sample_rate`.

## 0.1.0 (2026-12-21)

- The device and server clients support duckpanel contract 1.2. An omitted or blank endpoint uses `DEFAULT_ENDPOINT`. An invalid explicit endpoint triggers a warning and leaves the client uninitialised.
- The device client supports identity, opt-out, event lifetimes and offline delivery. It journals each queued event and replays pending events on restart.
- Applications can report errors manually or enable panic capture for delivery on the next launch.
- The in-memory `ServerClient` supports request contexts and bounded shutdown. Errors without a distinct ID on the call or context use `$server`.
- The Bevy plugin provides a shared client resource and flushes on focus loss, suspend and exit.
- The Tauri plugin and private `@duckpanel/tauri` package share one client across webviews, capture webview errors and unhandled rejections, and flush on focus loss and quit.
