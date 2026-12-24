use bevy_app::{App, AppExit, First, Last, Plugin};
use bevy_ecs::prelude::*;
use bevy_window::{AppLifecycle, WindowFocused};
use duckpanel::{Client, Options, PerformanceKind};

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
        client.watch_frames();
        app.init_resource::<Frame>()
            .insert_resource(Duckpanel(client))
            .add_message::<WindowFocused>()
            .add_message::<AppLifecycle>()
            .add_systems(First, start_frame)
            .add_systems(Last, end_frame);
    }
}

#[derive(Resource, Default)]
struct Frame {
    start: f64,
    last: Option<f64>,
    unfocused: bool,
    suspended: bool,
}

impl Frame {
    fn start(&mut self, client: &Client) {
        self.start = client.monotonic_ms();
    }

    fn end(&mut self, client: &Client) {
        if self.unfocused || self.suspended {
            self.last = None;
            return;
        }
        let Some(last) = self.last.replace(self.start) else {
            return;
        };
        if !client.measures(PerformanceKind::Frames) && !client.measures(PerformanceKind::Hangs) {
            return;
        }
        let interval = self.start - last;
        let work = client.monotonic_ms() - self.start;
        if interval.is_finite() && work.is_finite() && interval >= 0. && work >= 0. {
            client.record_frame(interval);
            client.record_hang(work);
        }
    }
}

fn start_frame(dp: Res<Duckpanel>, mut frame: ResMut<Frame>) {
    frame.start(&dp);
}

fn end_frame(
    dp: Res<Duckpanel>,
    mut frame: ResMut<Frame>,
    mut focus: MessageReader<WindowFocused>,
    mut lifecycle: MessageReader<AppLifecycle>,
    mut exit: MessageReader<AppExit>,
) {
    let mut background = false;
    for event in focus.read() {
        frame.unfocused = !event.focused;
        background |= frame.unfocused;
    }
    for event in lifecycle.read() {
        match event {
            AppLifecycle::WillSuspend | AppLifecycle::Suspended => {
                frame.suspended = true;
                background = true;
            }
            AppLifecycle::WillResume | AppLifecycle::Running => frame.suspended = false,
            _ => {}
        }
    }
    if background {
        frame.last = None;
        dp.background();
    }
    frame.end(&dp);
    if exit.read().count() > 0 {
        dp.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        cell::Cell,
        time::Instant,
    };

    struct Counting;
    #[global_allocator]
    static ALLOCATOR: Counting = Counting;
    thread_local! {static COUNT:Cell<usize>=const{Cell::new(0)};}

    // SAFETY: all pointers and layouts are passed unchanged to System.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            COUNT.with(|n| n.set(n.get().wrapping_add(1)));
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
            unsafe { System.dealloc(p, layout) }
        }
    }

    fn measure(steps: usize) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../target/frame-cost-{}", std::process::id()));
        let plugin = DuckpanelPlugin {
            key: "test".into(),
            options: Options {
                endpoint: "http://127.0.0.1:0".into(),
                storage_directory: Some(dir.clone()),
                monotonic_clock: Some(std::sync::Arc::new(|| 16.)),
                ..Default::default()
            },
        };
        let mut bare = App::new();
        let mut app = App::new();
        app.add_plugins(plugin);
        for (name, a) in [("bare", &mut bare), ("plugin", &mut app)] {
            a.update();
            COUNT.set(0);
            a.update();
            println!("{name}: {} allocations per update", COUNT.get());
        }
        let client = app.world().resource::<Duckpanel>();
        let mut state = Frame::default();
        let mut step = || {
            state.start(client);
            state.end(client);
        };
        step();
        let timer = Instant::now();
        COUNT.set(0);
        for _ in 0..steps {
            step();
        }
        let allocations = COUNT.get();
        println!(
            "{} ns per step, {allocations} allocations over {steps} steps",
            timer.elapsed().as_nanos() as f64 / steps as f64
        );
        assert_eq!(allocations, 0);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn allocation_free() {
        measure(100_000);
    }
    #[test]
    #[ignore]
    fn frame_cost() {
        measure(1_000_000);
    }
}
