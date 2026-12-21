use bevy_app::{App, AppExit, Last, Plugin};
use bevy_ecs::prelude::*;
use bevy_window::{AppLifecycle, WindowFocused};
use duckpanel::{Client, Options};

pub struct DuckpanelPlugin {
    pub key: String,
    pub options: Options,
}

#[derive(Resource)]
pub struct Duckpanel(Client);

impl std::ops::Deref for Duckpanel {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.0
    }
}

impl Plugin for DuckpanelPlugin {
    fn build(&self, app: &mut App) {
        let mut options = self.options.clone();
        options.sdk_name = Some("bevy");
        let Some(client) = duckpanel::init(&self.key, options) else {
            return;
        };
        app.insert_resource(Duckpanel(client))
            .add_message::<WindowFocused>()
            .add_message::<AppLifecycle>()
            .add_systems(Last, flush);
    }
}

fn flush(
    dp: Res<Duckpanel>,
    mut focus: MessageReader<WindowFocused>,
    mut lifecycle: MessageReader<AppLifecycle>,
    mut exit: MessageReader<AppExit>,
) {
    let lost_focus = focus.read().filter(|e| !e.focused).count() > 0;
    let suspending = lifecycle
        .read()
        .filter(|e| matches!(e, AppLifecycle::WillSuspend | AppLifecycle::Suspended))
        .count()
        > 0;
    if exit.read().count() > 0 {
        dp.flush();
    } else if lost_focus || suspending {
        dp.start_flush();
    }
}
