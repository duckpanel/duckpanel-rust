# bevy_duckpanel

## Quick start

For Bevy 0.20 and Rust 1.97.1 or newer, install both crates from the registry.

```sh
cargo add duckpanel
cargo add bevy_duckpanel
```

Set `DUCKPANEL_KEY` to the project key. The plugin uses the hosted default
(`https://ingest.duckpanel.io`) and sets `sdk.name` to `bevy`. See the
[core SDK](../../README.md) for offline storage and panic capture.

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

## Error capture

Enable `capture_errors` to report errors returned by systems, commands,
observers and run conditions at severity `Warning` or `Error`. Reports are
unhandled and non-fatal. The usual per-error rate limit applies. A system
failing every frame sends only a few reports per minute.

At startup the plugin wraps the first app's `FallbackErrorHandler` in the
process. A second app keeps its own handler unwrapped. The wrapper always
passes the unchanged error to the previous handler, so your game continues
or stops as before.

Bevy defaults to `Panic` severity. The wrapper leaves these errors to your
handler. Bevy's default handler panics and the panic hook reports it, with
logs if enabled. If your handler swallows the error, you get no report.
The wrapper ignores `Info` and lower severities.

### Native crashes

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

## Screenshots

Set `attach_screenshot: true`. The plugin has no renderer dependency and takes
no pictures. When `screenshot_wanted()` returns true, capture a frame in your
game and call `supply_screenshot(rgba, width, height, regions)`.

Pass `Regions::mask(rects, computed_for)` or explicitly choose
`Regions::none_needed()` when nothing needs hiding. Only the rectangles you
supply are hidden. With `mask` on (the default), an empty mask list, a region
outside the frame or a frame size different from `computed_for` drops the
screenshot. Add `DuckpanelNoCapture` to any entity to block screenshots while
the component is present. Use [`no_screenshot_on`](../../README.md#error-attachments)
to exclude screens by name.

Register `capture` in `Update`. This example assumes one stationary, unscaled
UI node marked `Private` at the primary window's top left. Keep the layout
fixed through capture. For other layouts, compute each region in physical
pixels from the frame's top left.

Not compiled or run by this crate's tests (it needs `bevy_render`, which this crate does not depend on).

```rust,ignore
use bevy::{prelude::*, render::view::screenshot::{Screenshot, ScreenshotCaptured},
           window::PrimaryWindow};
use bevy_duckpanel::{Duckpanel, Rect, Regions};

#[derive(Component)]
struct Private;

fn capture(mut commands: Commands, dp: Res<Duckpanel>,
           window: Single<&Window, With<PrimaryWindow>>,
           node: Single<&ComputedNode, With<Private>>,
           pending: Query<(), With<Screenshot>>) {
    if !dp.screenshot_wanted() || !pending.is_empty() { return; }
    let frame = (window.physical_width(), window.physical_height());
    let size = node.size().ceil().as_uvec2();
    let rect = Rect { x: 0, y: 0, width: size.x, height: size.y };
    commands.spawn(Screenshot::primary_window()).observe(
        move |shot: On<ScreenshotCaptured>, dp: Res<Duckpanel>| {
            let Ok(image) = shot.image.clone().try_into_dynamic() else { return };
            let rgba = image.to_rgba8();
            let (w, h) = rgba.dimensions();
            dp.supply_screenshot(rgba.into_raw(), w, h, Regions::mask([rect], frame));
        },
    );
}
```

The SDK encodes JPEGs up to 1,280 pixels on the longest side. Busy frames
over 300 KiB are dropped if one lower-quality retry still exceeds the limit.

JPEG encoding is based in part on the work of the Independent JPEG Group.

## Logs

Set `attach_logs: true` and put `Some(writer.clone())` in `Options::log_writer`
for a `duckpanel::LogWriter::new()` you create before startup. In Bevy's
`LogPlugin::fmt_layer` callback, retrieve the writer from an app resource
and use `.with_writer(move || writer.clone())` on the formatting layer.
This example is not compiled here because the plugin has no `bevy_log`
dependency. The SDK sends [logs](../../README.md#logs) without redaction.

With `attach_logs` on, the panic hook writes your app's recent log text to disk
beside the saved report for upload at the next launch. The SDK deletes the log
after upload, after 24 hours, on opt-out or reset, or if logs are off at the
next start. Panic reports never include screenshots.

## Measuring

- `$app_start` measures cold start from plugin build through the first frame.
  Warm start covers the frame that receives `AppLifecycle::WillResume`.
  Both stop when the next update begins. This means the first frame was
  processed. The plugin cannot verify that it was drawn.
- `$frame_stats` groups the intervals between update starts by screen.
  In reactive or low-power modes these intervals include idle waits.
  Set `options.performance.frames = false` in those modes.
- `$hang` measures one update's own work from `First` to `Last`. Idle time
  between updates is excluded.
  Set `options.hang_threshold` to a `Duration` (default 500 ms, minimum 250 ms).
  Updates that reach the threshold can send one hang per 10 seconds.

The plugin runs `duckpanel-hang-watchdog` only when hang errors are on.
It stops when the client is dropped.
The watchdog samples the thread that added the plugin, normally the main thread that calls `app.update()`.
If you build the app on one thread and run it on another, hang errors sample
the wrong thread. Frame tracking still allocates nothing.

Set `options.hang_error` to a `Duration` (default 2 s). The watchdog takes
one stack sample when a frame runs past that delay. A recovered hang sends a non-fatal
`Hang` error alongside `$hang`. If the app dies during the hang, the next
launch reports the saved hang as fatal. `Duration::ZERO` or disabling
`capture_errors` turns off the error. Disabling `performance.hangs` also
turns off the measurement. On [supported targets](../../README.md#platforms-and-limits),
a debugger suppresses both and any saved hang is discarded at startup.

Frame and hang measurements skip the first update, unfocused or suspended
periods, and the first update after focus returns or the app resumes.
All windows share one focus flag. Moving focus between windows can briefly
give the wrong focus state.

### Screens

Call `dp.screen("Shop")` on the `Duckpanel` resource, or name the screen
when Bevy adds or changes a resource such as `State<GameState>`.

```rust,ignore
use bevy_duckpanel::DuckpanelAppExt;

app.duckpanel_screen::<State<GameState>>(|s| format!("{:?}", s.get()));
```

`$screen_load` runs from the start of the update that changed the screen
to the start of the next update. Calling `screen` directly on the core
client skips load timing.

### HTTP calls

Before sending a request with your HTTP client, start a timer with
`let call = dp.request(method, url);`. Finish with `call.end(Some(status))`
or `call.end(None)` if no response arrived. Dropping the timer without
calling `end` omits the call from `$network_stats`.

Default endpoint names keep the host, non-default port and path, replace
ID-like segments with `*` and omit the query and fragment. The optional
`options.network_name` callback receives the URL, method and default name.
Return `Some(name)` to name the endpoint or `None` to omit the call.

### Controls and frame cost

Turn off individual measurements in `options.performance`.
`options.performance_sample_rate` samples screen loads, frames and network
calls per installation. Starts and hangs are independent of the sample rate.

The work done every frame takes no lock, does no I/O and allocates nothing.
A frame that ends a hang, screen load or start queues that event just like
`track`, taking a lock and writing to the journal.

Measured cost: about 9 ns per frame on an Apple M-series laptop (release build).

## Self-hosting

Set `options.endpoint` on the plugin to `std::env::var("DUCKPANEL_ENDPOINT")?`.
See [Self-hosting](../../README.md#self-hosting) for path prefixes and validation.
