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

For automatic capture in Bevy 0.20, turn on all three switches before a
picture can leave the game.

1. Enable the `screenshot` feature in Cargo.toml (off by default).
2. Set `attach_screenshot: true` in `Options` (off by default).
3. Enable screenshots for your project on the server.

```toml
bevy_duckpanel = { version = "0.1", features = ["screenshot"] }
```

The plugin uses Bevy's screenshot API to capture the primary window for
unhandled, non-native errors. Set `attach_on: AttachOn::All` to include handled
errors too. Panics, native crashes and hangs never get a screenshot.

### What to mask

With `mask` on (the default), the plugin blacks out only Bevy text inputs
(`EditableText`) and entities you mark with `DuckpanelMask`. Mark UI nodes or
world entities with bounds, such as sprites, meshes and 2D text.

Add these lines to a system with `mut commands: Commands` and the Bevy prelude
in scope. The snippet needs that system context, so doctests skip it.

```rust,ignore
use bevy_duckpanel::DuckpanelMask;
commands.spawn((Node::default(), DuckpanelMask));
commands.spawn((Sprite::default(), DuckpanelMask));
```

**Everything else goes through as drawn**, including unmarked HUD text,
images and world text. The picture still goes out if nothing marked is on
screen. With `mask: false`, even text inputs and marked entities stay visible.

Masks cannot protect secrets shown through a camera that renders to a texture,
such as a minimap or an in-game monitor. Screen-space shaders can move pixels
outside a mask. Capture does not cover secondary windows or OS overlays.

Add `DuckpanelNoCapture` to any entity to block capture while it exists.
Use `no_screenshot_on` to exclude screens or `before_attachment` to veto an
upload. JPEGs are limited to 1,280 pixels on the longest side and 300 KiB.
See [Error attachments](../../README.md#error-attachments).

### When the plugin skips a picture

The plugin sends the report without a picture and logs a one-time warning
(`duckpanel: screenshot skipped: <reason>`) in these cases.

- With masking on, a marked entity has neither a UI node nor bounds, or its
  bounds cross a camera's near plane.
- A UI camera used for masking targets something other than the primary window.
  A camera used for masking has a custom viewport or differs in size from the window.
- The frame size changed after the plugin calculated the mask regions.
- The frame is neither 8-bit RGBA nor 8-bit BGRA, or its byte count is wrong.
- The primary window is gone, an entity has `DuckpanelNoCapture`, or another
  capture is still in progress.
- Every pixel is fully transparent. The plugin treats this as an undrawn window.
  This can happen on macOS when the screen locks or the display sleeps.
  An empty transparent window counts too.
- The plugin's capture code panics.

Without a window or renderer, headless apps get no pictures and a one-time
`screenshots are not available here` warning. The primary window must exist
when the app starts: a window spawned later gets no pictures. With the feature
on, `supply_screenshot()` has no request to answer.

A marked UI node that no camera draws, such as one not laid out yet, is skipped
rather than masked, because it is not in the picture.

If a minimised or occluded window stops rendering, the SDK sends the report
after one second without a picture. Further captures stay blocked until the
window draws again.

Only macOS (Metal) has been verified. Windows, Linux, mobile and web are
unproven. The undrawn-window check may behave differently there.

### Frame cost

Normal frames add one flag check and no allocations. On request, the plugin
walks marked entities, text inputs and cameras, then spawns one entity.
When the frame arrives, the plugin moves its bytes without copying them.
A helper thread reorders colour channels, applies masks, scales the image
and encodes the JPEG. It also logs the undrawn-window warning. Your logger
must be `Send + Sync`, as `Options` already requires.

### Try it

The [windowed example](examples/screenshot.rs) triggers a system error and
checks the masked and visible areas in the uploaded JPEG.

```sh
cargo run -p bevy_duckpanel --example screenshot --features screenshot
```

Without the feature, your game can still check `screenshot_wanted()` and
pass its own frame and mask regions to `supply_screenshot()`.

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
