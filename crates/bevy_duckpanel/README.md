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

## Self-hosting

Set `options.endpoint` on the plugin to `std::env::var("DUCKPANEL_ENDPOINT")?`.
See [Self-hosting](../../README.md#self-hosting) for path prefixes and validation.
