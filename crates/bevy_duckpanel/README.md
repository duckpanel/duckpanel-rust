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

## Measuring

- `$app_start` measures cold start from plugin build through the first frame.
  Warm start covers the frame that receives `AppLifecycle::WillResume`.
  Both stop when the next update begins. This means the first frame was
  processed. The plugin cannot verify that it was drawn.
- `$frame_stats` groups the intervals between update starts by screen.
  In reactive or low-power modes these intervals include idle waits.
  Set `options.performance.frames = false` in those modes.
- `$hang` measures one update's own work from `First` to `Last`. Idle time
  between updates is excluded. A debugger pause during an update counts.
  Set `options.hang_threshold` to a `Duration` (default 500 ms, minimum 250 ms).
  Updates that reach the threshold can send one hang per 10 seconds.
  The plugin does not yet send hang errors with a stack trace.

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
