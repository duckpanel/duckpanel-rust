#[cfg(feature = "screenshot")]
mod capture;
#[cfg(feature = "screenshot")]
mod regions;

use bevy_app::{App, AppExit, First, Last, Plugin};
use bevy_ecs::error::{BevyError, ErrorContext, ErrorHandler, FallbackErrorHandler, Severity};
use bevy_ecs::prelude::*;
use bevy_window::{AppLifecycle, WindowFocused};
use duckpanel::{Client, Options, PerformanceKind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

pub use duckpanel::{Rect, Regions};
use duckpanel::{ScreenshotRequest, encode_screenshot};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, OnceLock},
};

/// Prevent screenshots while any entity carries this component.
#[derive(Component)]
pub struct DuckpanelNoCapture;

/// Black out this UI node or world entity in screenshots.
#[derive(Component)]
pub struct DuckpanelMask;

#[derive(Default)]
struct Pending {
    wanted: AtomicBool,
    request: Mutex<Option<ScreenshotRequest>>,
}

static PREVIOUS: OnceLock<ErrorHandler> = OnceLock::new();

fn install_handler(world: &mut World) {
    let previous = world.fallback_error_handler();
    // The wrapper has no world access, so it can only chain one handler.
    if std::ptr::fn_addr_eq(previous, *PREVIOUS.get_or_init(|| previous)) {
        world.insert_resource(FallbackErrorHandler(report));
    }
}

fn report(mut error: BevyError, context: ErrorContext) {
    if let Some(payload) = error.take_payload() {
        error = error.with_payload(payload);
    } else if matches!(error.severity(), Severity::Error | Severity::Warning) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Some(client) = duckpanel::current(|_| {}) {
                client.capture_unhandled_with(
                    "BevyError",
                    &error.to_string(),
                    vec![],
                    [("bevy".into(), context.to_string().into())]
                        .into_iter()
                        .collect(),
                );
            }
        }));
    }
    if let Some(previous) = PREVIOUS.get() {
        previous(error, context);
    }
}

fn check_capture(dp: Res<Duckpanel>, markers: Query<(), With<DuckpanelNoCapture>>) {
    dp.set_no_capture(!markers.is_empty());
}

pub struct DuckpanelPlugin {
    pub key: String,
    pub options: Options,
}

#[derive(Resource)]
pub struct Duckpanel {
    client: Arc<Client>,
    active_start: Arc<AtomicU64>,
    pending: Arc<Pending>,
    screen_changed: AtomicBool,
}

/// A timed HTTP call. Dropping it without calling [`HttpCall::end`] skips it.
pub struct HttpCall(duckpanel::CallTimer);

impl HttpCall {
    /// Finish timing with the response status, or `None` if no response arrived.
    pub fn end(self, status: Option<u16>) {
        self.0.end(status);
    }
}

impl Duckpanel {
    fn install_screenshot_source(&self) {
        let slot = self.pending.clone();
        self.client
            .set_screenshot_source(Some(Arc::new(move |request| {
                let mut parked = slot.request.lock().unwrap_or_else(|e| e.into_inner());
                *parked = Some(request);
                slot.wanted.store(true, Relaxed);
            })));
    }

    /// Whether the game has a screenshot request to service.
    pub fn screenshot_wanted(&self) -> bool {
        self.pending.wanted.load(Relaxed)
    }

    /// Hand off a tightly packed RGBA frame for masking and encoding off the game thread.
    pub fn supply_screenshot(&self, rgba: Vec<u8>, width: u32, height: u32, regions: Regions) {
        if !self.screenshot_wanted() {
            return;
        }
        if let Some(request) = self.take_request() {
            Self::encode(request, rgba, width, height, regions, false);
        }
    }
    fn take_request(&self) -> Option<ScreenshotRequest> {
        let mut slot = self
            .pending
            .request
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.pending.wanted.store(false, Relaxed);
        slot.take()
    }
    fn encode(
        request: ScreenshotRequest,
        mut rgba: Vec<u8>,
        width: u32,
        height: u32,
        regions: Regions,
        bgra: bool,
    ) {
        // If thread creation fails, dropping the closure declines the request.
        struct Reply(Option<ScreenshotRequest>);
        impl Drop for Reply {
            fn drop(&mut self) {
                if let Some(request) = self.0.take() {
                    request.complete(None)
                }
            }
        }
        let mut reply = Reply(Some(request));
        let _ = std::thread::Builder::new().spawn(move || {
            if let Some(request) = reply.0.take() {
                let mask = request.mask();
                let shot = catch_unwind(move || {
                    if bgra {
                        for pixel in rgba.as_chunks_mut::<4>().0 {
                            pixel.swap(0, 2);
                        }
                    }
                    encode_screenshot(&rgba, width, height, &regions, mask)
                })
                .ok()
                .flatten();
                request.complete(shot);
            }
        });
    }

    /// Bevy has no HTTP client of its own. Start timing before calling any client,
    /// then pass the status to [`HttpCall::end`]. By default, only the URL's host,
    /// non-default port and path are recorded, with IDs replaced by `*`.
    pub fn request(&self, method: &str, url: &str) -> HttpCall {
        HttpCall(self.client.start_call(method, url))
    }

    /// Set the current screen and measure its load through the next frame.
    pub fn screen(&self, name: &str) {
        self.client.screen(name);
        if !name.is_empty() && self.measures(PerformanceKind::ScreenLoad) {
            self.screen_changed.store(true, Relaxed);
        }
    }
}

pub trait DuckpanelAppExt {
    /// Set the screen when a resource (such as a Bevy state) is added or changed.
    fn duckpanel_screen<R: Resource>(
        &mut self,
        name: impl Fn(&R) -> String + Send + Sync + 'static,
    ) -> &mut Self;
}

impl DuckpanelAppExt for App {
    fn duckpanel_screen<R: Resource>(
        &mut self,
        name: impl Fn(&R) -> String + Send + Sync + 'static,
    ) -> &mut Self {
        self.add_systems(
            Last,
            move |dp: Option<Res<Duckpanel>>, resource: Option<Res<R>>| {
                if let (Some(dp), Some(r)) = (dp, resource)
                    && r.is_changed()
                {
                    dp.screen(&name(&r));
                }
            },
        )
    }
}

impl std::ops::Deref for Duckpanel {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.client
    }
}

impl Plugin for DuckpanelPlugin {
    fn build(&self, app: &mut App) {
        let mut options = self.options.clone();
        if options.capture_errors && options.native_crashes.is_none() {
            options.native_crashes = Some(true);
        }
        options.sdk_name = Some("bevy");
        let Some(client) = duckpanel::init(&self.key, options) else {
            return;
        };
        let client = Arc::new(client);
        client.watch_frames();
        let active_start = Arc::new(AtomicU64::new(IDLE));
        if client.hang_errors_on() {
            // Match the core's minimum hang threshold and error delay.
            let threshold = self
                .options
                .hang_threshold
                .max(std::time::Duration::from_millis(250));
            watch_hangs(
                &client,
                active_start.clone(),
                self.options.hang_error.max(threshold),
            );
        }
        if self.options.capture_errors {
            app.add_systems(bevy_app::PreStartup, install_handler);
        }
        let pending = Arc::new(Pending::default());
        if self.options.attach_screenshot {
            app.add_systems(Last, check_capture);
        }
        app.init_resource::<Frame>()
            .insert_resource(Duckpanel {
                client,
                active_start,
                pending,
                screen_changed: AtomicBool::new(false),
            })
            .add_message::<WindowFocused>()
            .add_message::<AppLifecycle>()
            .add_systems(First, start_frame)
            .add_systems(Last, end_frame);
        #[cfg(not(feature = "screenshot"))]
        if self.options.attach_screenshot {
            app.world()
                .resource::<Duckpanel>()
                .install_screenshot_source();
        }
    }

    #[cfg(feature = "screenshot")]
    fn finish(&self, app: &mut App) {
        if !self.options.attach_screenshot || app.get_sub_app(bevy_render::RenderApp).is_none() {
            return;
        }
        let world = app.world_mut();
        if world
            .query::<&bevy_window::PrimaryWindow>()
            .iter(world)
            .next()
            .is_some()
            && let Some(dp) = world.get_resource::<Duckpanel>()
        {
            dp.install_screenshot_source();
            capture::install(app, &self.options);
        }
    }
}

const IDLE: u64 = f64::NAN.to_bits();

fn watch_hangs(client: &Arc<Client>, start: Arc<AtomicU64>, threshold: std::time::Duration) {
    let handle = duckpanel::ThreadHandle::current();
    let weak = Arc::downgrade(client);
    let _ = std::thread::Builder::new()
        .name("duckpanel-hang-watchdog".into())
        .spawn(move || {
            let mut sampled = IDLE;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let Some(client) = weak.upgrade() else { break };
                let bits = start.load(Relaxed);
                if bits == IDLE {
                    sampled = IDLE;
                } else if bits != sampled
                    && client.monotonic_ms() - f64::from_bits(bits)
                        >= threshold.as_secs_f64() * 1000.
                {
                    sampled = bits;
                    // Read before sampling: if the frame ends meanwhile, its
                    // `record_hang` moves the epoch and the stack is dropped.
                    let epoch = client.hang_epoch();
                    if let Some(stack) = duckpanel::sample(&handle)
                        && start.load(Relaxed) == bits
                    {
                        client.hang_stack(stack, epoch);
                    }
                }
            }
        });
}

#[derive(Resource, Default)]
struct Frame {
    updates: u8,
    resumed: Option<f64>,
    start: f64,
    last: Option<f64>,
    unfocused: bool,
    suspended: bool,
}

impl Frame {
    fn active_start(&self) -> Option<f64> {
        (!self.unfocused && !self.suspended).then_some(self.start)
    }

    fn previous_start(&self) -> Option<f64> {
        self.active_start().and(self.last)
    }

    fn start(&mut self, dp: &Duckpanel) {
        self.start = dp.monotonic_ms();
        if self.previous_start().is_some() {
            dp.active_start.store(self.start.to_bits(), Relaxed);
        }
        self.updates = self.updates.saturating_add(1);
        if self.updates == 2 {
            dp.record_app_start(self.start, false);
        }
        if let Some(resumed) = self.resumed.take() {
            dp.record_app_start(self.start - resumed, true);
        }
        if dp.screen_changed.swap(false, Relaxed)
            && let Some(last) = self.last
        {
            dp.record_screen_load(self.start - last);
        }
    }

    fn end(&mut self, client: &Client) {
        let last = self.previous_start();
        self.last = self.active_start();
        let Some(last) = last else {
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
    dp.active_start.store(IDLE, Relaxed);
    let mut background = false;
    for event in focus.read() {
        frame.unfocused = !event.focused;
        background |= frame.unfocused;
    }
    for event in lifecycle.read() {
        match event {
            AppLifecycle::WillSuspend | AppLifecycle::Suspended => {
                frame.suspended = true;
                frame.resumed = None;
                background = true;
            }
            AppLifecycle::WillResume => {
                frame.suspended = false;
                if dp.measures(PerformanceKind::AppStart) {
                    frame.resumed = Some(frame.start);
                }
            }
            AppLifecycle::Running => frame.suspended = false,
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

    fn measure(steps: usize, attach_screenshot: bool) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../target/frame-cost-{}", std::process::id()));
        let plugin = DuckpanelPlugin {
            key: "test".into(),
            options: Options {
                attach_screenshot,
                capture_errors: true,
                endpoint: "http://127.0.0.1:0".into(),
                storage_directory: Some(dir.clone()),
                monotonic_clock: Some(std::sync::Arc::new(|| 16.)),
                ..Default::default()
            },
        };
        let mut bare = App::new();
        let mut app = App::new();
        #[derive(Resource)]
        struct Level;
        app.add_plugins(plugin)
            .insert_resource(Level)
            .duckpanel_screen::<Level>(|_| "Game".into());
        #[cfg(feature = "screenshot")]
        if attach_screenshot {
            app.insert_sub_app(bevy_render::RenderApp, bevy_app::SubApp::new());
            app.world_mut()
                .spawn((bevy_window::Window::default(), bevy_window::PrimaryWindow));
            app.finish();
            app.cleanup();
        }
        let mut baseline = 0;
        for (name, a) in [("bare", &mut bare), ("plugin", &mut app)] {
            // The example's `bevy` dev-dependency turns on the multi-threaded
            // executor, whose per-schedule bookkeeping would hide the plugin's cost.
            let mut schedules = a.world_mut().resource_mut::<Schedules>();
            for (_, schedule) in schedules.iter_mut() {
                schedule.set_executor(bevy_ecs::schedule::SingleThreadedExecutor::default());
            }
            a.update();
            a.update();
            COUNT.set(0);
            a.update();
            let count = COUNT.get();
            println!("{name}: {count} allocations per update");
            if name == "bare" {
                baseline = count;
            } else {
                assert!(count <= baseline);
            }
        }
        let client = app.world().resource::<Duckpanel>();
        let mut state = Frame::default();
        let mut step = || {
            state.start(client);
            state.end(client);
        };
        step();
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
        measure(100_000, false);
        measure(100_000, true);
    }
    #[test]
    #[ignore]
    fn frame_cost() {
        measure(1_000_000, false);
    }
}
