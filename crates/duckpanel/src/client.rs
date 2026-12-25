use crate::{
    auto,
    queue::Queue,
    storage::Store,
    transport::Transport,
    ttl::Ttl,
    validation::{validate_event, validate_track},
    wire::Event,
};
use serde_json::{Map, Value};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum PerformanceKind {
    AppStart,
    ScreenLoad,
    WebVitals,
    Hangs,
    Frames,
    Network,
}
use std::{
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, Weak},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub type Properties = Map<String, Value>;
type Logger = Arc<dyn Fn(&str) + Send + Sync>;
type NetworkName = Arc<dyn Fn(&str, &str, &str) -> Option<String> + Send + Sync>;
type BeforeSend = Arc<dyn Fn(Properties) -> Option<Properties> + Send + Sync>;
pub type MonotonicClock = Arc<dyn Fn() -> f64 + Send + Sync>;

#[derive(Clone)]
pub struct PerformanceOptions {
    pub app_start: bool,
    pub screen_load: bool,
    pub web_vitals: bool,
    pub hangs: bool,
    pub frames: bool,
    pub network: bool,
}
impl Default for PerformanceOptions {
    fn default() -> Self {
        Self {
            app_start: true,
            screen_load: true,
            web_vitals: true,
            hangs: true,
            frames: true,
            network: true,
        }
    }
}

#[derive(Clone)]
pub struct Options {
    /// Allow screenshots on eligible reports.
    pub attach_screenshot: bool,
    /// Keep recent application log lines for eligible reports.
    pub attach_logs: bool,
    /// Which exception reports may carry attachments.
    pub attach_on: AttachOn,
    /// Screen patterns on which screenshots are disabled.
    pub no_screenshot_on: Vec<String>,
    /// Mask sensitive screenshot regions by default.
    pub mask: bool,
    /// Review or reject each attachment before capture.
    pub before_attachment: Option<BeforeAttachment>,
    /// Bind this writer to the first client created with it.
    pub log_writer: Option<LogWriter>,
    #[doc(hidden)]
    pub sdk_name: Option<&'static str>,
    /// Set this to the server base URL.
    pub endpoint: String,
    pub flush_at: usize,
    pub flush_interval: Duration,
    pub max_queued_events: usize,
    pub opt_out_by_default: bool,
    pub ttl: Option<Value>,
    pub performance: PerformanceOptions,
    pub hang_threshold: Duration,
    /// A hang this long or longer is also sent as a `Hang` error with the main
    /// thread's stack, where a plugin watches the main thread (macOS, Linux).
    /// `Duration::ZERO` turns hang errors off; a value below `hang_threshold`
    /// is raised to it.
    pub hang_error: Duration,
    pub performance_sample_rate: f64,
    /// Monotonic milliseconds for tests.
    #[doc(hidden)]
    pub monotonic_clock: Option<MonotonicClock>,
    pub capture_errors: bool,
    /// Catch native crashes (bad memory access, abort, illegal instruction,
    /// stack overflow) with a process-wide signal handler and send each one on
    /// the next launch. `None` and `Some(false)` install nothing. Only the first
    /// client in a process installs it. macOS and Linux.
    pub native_crashes: Option<bool>,
    pub environment: Option<String>,
    /// Receives the URL, method and default endpoint name. Return None to omit the call.
    pub network_name: Option<NetworkName>,
    pub before_send: Option<BeforeSend>,
    pub release: Option<String>,
    pub app_version: Option<String>,
    pub storage_directory: Option<PathBuf>,
    pub logger: Logger,
    #[doc(hidden)]
    pub request_timeout: Duration,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            sdk_name: Some(crate::SDK_NAME),
            flush_at: 50,
            flush_interval: Duration::from_secs(10),
            max_queued_events: 10000,
            opt_out_by_default: false,
            ttl: None,
            performance: PerformanceOptions::default(),
            hang_threshold: Duration::from_millis(500),
            hang_error: Duration::from_secs(2),
            performance_sample_rate: 1.0,
            monotonic_clock: None,
            attach_screenshot: false,
            attach_logs: false,
            attach_on: AttachOn::default(),
            no_screenshot_on: Vec::new(),
            mask: true,
            before_attachment: None,
            log_writer: None,
            capture_errors: false,
            native_crashes: None,
            environment: None,
            network_name: None,
            before_send: None,
            release: None,
            app_version: None,
            storage_directory: None,
            logger: Arc::new(|line| {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "{line}");
            }),
            request_timeout: Duration::from_secs(30),
        }
    }
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
impl Options {
    fn add_release_props(&self, props: &mut Properties) {
        if let Some(r) = self.release.as_ref().filter(|r| !r.is_empty()) {
            props.insert("$release".into(), r.clone().into());
        }
        if let Some(env) = self.environment.as_deref().filter(|&e| e != "production") {
            props.insert("$environment".into(), env.into());
        }
    }

    fn lifetime(&self, input: Option<&Value>, time: i64) -> Option<Ttl> {
        match Ttl::validate(input?, time) {
            Ok(t) => Some(t),
            Err(w) => {
                (self.logger)(w);
                None
            }
        }
    }
    fn resolve_endpoint(&mut self) -> Option<()> {
        let value = Value::String(std::mem::take(&mut self.endpoint));
        self.endpoint = crate::resolve_endpoint(Some(&value))
            .inspect_err(|message| (self.logger)(message))
            .ok()?
            .to_owned();
        Some(())
    }
    fn normalize(&mut self) {
        for (name, n, min, max) in [
            ("flush_at", &mut self.flush_at, 1, 500),
            (
                "max_queued_events",
                &mut self.max_queued_events,
                100,
                100000,
            ),
        ] {
            let value = (*n).clamp(min, max);
            if *n != value {
                (self.logger)(&format!("duckpanel: {name} out of range; using {value}"));
                *n = value;
            }
        }
        let interval = self
            .flush_interval
            .clamp(Duration::from_secs(1), Duration::from_secs(600));
        if interval != self.flush_interval {
            (self.logger)(&format!(
                "duckpanel: flush_interval out of range; using {interval:?}"
            ));
            self.flush_interval = interval;
        }
    }
}
use uuid::Uuid;
#[derive(Clone)]
struct Session {
    marked: bool,
    id: String,
    last: i64,
}
impl Session {
    fn new(time: i64) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            last: time,
            marked: false,
        }
    }
    fn add_mark(&self, props: &mut Properties) {
        if !self.marked && props.get("$session_id").and_then(Value::as_str) == Some(&self.id) {
            props.insert("$session_start".into(), true.into());
        }
    }
    fn set_mark_for(&mut self, event: &Event, marked: bool) {
        if event.props.get("$session_start") == Some(&Value::Bool(true))
            && event.props.get("$session_id").and_then(Value::as_str) == Some(&self.id)
        {
            self.marked = marked;
        }
    }
    /// True when the session was renewed.
    fn touch(&mut self, time: i64) -> bool {
        let renew = time.saturating_sub(self.last) > 30 * 60 * 1000;
        if renew {
            *self = Self::new(time);
        }
        self.last = time;
        renew
    }
}
enum Snapshot {
    Immediate,
    Coalesce,
}

struct State {
    #[cfg(duckpanel_native)]
    native: Option<crate::native::Owner>,
    // The current hang's error report and time, saved as `<store>.hang`.
    #[cfg(duckpanel_native)]
    hang: Option<(i64, Properties)>,
    waiting: Option<attachments::Waiting>,
    last_shot: Option<f64>,
    watch_frames: bool,
    summary_deadline: Option<Instant>,
    timers: Vec<(String, f64)>,
    session: Session,
    trail_epoch: u64,
    trail: std::collections::VecDeque<Value>,
    opted_out: bool,
    queue: Queue,
    deadline: Option<Instant>,
    snapshot_deadline: Option<Instant>,
    #[cfg(test)]
    worker_held: bool,
    stopped: bool,
    save_failed: bool,
}
impl State {
    fn push_crumb(&mut self, crumb: Value) {
        self.trail.push_back(crumb);
        if self.trail.len() > 100 {
            self.trail.pop_front();
        }
    }
}

#[derive(Default)]
struct Perf {
    screen_loads: std::collections::VecDeque<f64>,
    last_hang: Option<f64>,
    window: summaries::Window,
    screen: Option<String>,
}

struct Journal {
    log_ids: Vec<String>,
    fatal: std::collections::VecDeque<Event>,
    limiter: errors::Limiter,
    identity: Option<String>,
}
fn summary_deadline(start: u64, now: f64) -> Instant {
    let remaining = (60000. - (now - f64::from_bits(start))).clamp(0., 60000.);
    Instant::now() + Duration::try_from_secs_f64(remaining / 1000.).unwrap_or_default()
}

const NO_WINDOW: u64 = u64::MAX;
#[path = "attachments.rs"]
mod attachments;
pub use attachments::{
    AttachOn, AttachmentInfo, AttachmentKind, BeforeAttachment, LogWriter, Screenshot,
    ScreenshotRequest, fit_screenshot,
};

struct Shared {
    logs: Mutex<std::collections::VecDeque<String>>,
    log_epoch: AtomicU64,
    source: Mutex<Option<attachments::Source>>,
    no_capture: AtomicBool,
    warned_source: AtomicBool,
    warned_review: AtomicBool,
    held: Mutex<std::collections::HashMap<String, attachments::Held>>,
    window_start: AtomicU64,
    // Bumped by every `record_hang`; a stack sampled before then is stale.
    hang_epoch: AtomicU64,
    frame_counts: [AtomicU32; 16],
    opted_out: AtomicBool,
    sampled: bool,
    clock: MonotonicClock,
    seq: std::sync::atomic::AtomicU64,
    journal: Mutex<Journal>,
    auto: Properties,
    state: Mutex<State>,
    perf: Mutex<Perf>,
    changed: Condvar,
    options: Options,
    ttl: Option<Ttl>,
    store: Option<Store>,
}
struct Handle(Arc<Shared>);
#[derive(Clone)]
pub struct Client(Arc<Handle>);

#[doc(hidden)]
pub struct CallTimer {
    client: Client,
    method: String,
    url: String,
    start: f64,
}

impl CallTimer {
    pub fn end(self, status: Option<u16>) {
        let ms = self.client.monotonic_ms() - self.start;
        self.client
            .record_request(&self.url, &self.method, ms, status);
    }
}

static FIRST: Mutex<Weak<Handle>> = Mutex::new(Weak::new());

/// Look up the shared client, warning through the supplied logger before init.
pub fn current(warn: impl FnOnce(&str)) -> Option<Client> {
    let client = FIRST.lock().unwrap().upgrade().map(Client);
    if client.is_none() {
        warn("duckpanel: call init first");
    }
    client
}

pub fn init(key: &str, options: Options) -> Option<Client> {
    let mut slot = FIRST.lock().unwrap();
    if let Some(first) = slot.upgrade() {
        drop(slot);
        (first.0.options.logger)("duckpanel: already initialized; ignoring second init");
        return Some(Client(first));
    }
    let client = Client::new(key, options)?;
    *slot = Arc::downgrade(&client.0);
    Some(client)
}
#[cfg(test)]
thread_local! {
    // A client created on this thread starts with its worker held, before it
    // can batch what the journal or recovery queued at launch.
    pub(crate) static HOLD_NEW_WORKERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
fn valid_group_type(kind: &str) -> bool {
    (1..=40).contains(&kind.len())
        && kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn valid_group_id(id: &str) -> bool {
    !id.is_empty() && id.chars().nth(255).is_none()
}

impl Client {
    #[cfg(test)]
    pub(crate) fn hold_worker(&self, on: bool) {
        let shared = self.shared();
        shared.state.lock().unwrap().worker_held = on;
        if !on {
            shared.changed.notify_all();
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_for_empty_outbox(&self) {
        let shared = self.shared();
        let (_state, timeout) = shared
            .changed
            .wait_timeout_while(shared.state.lock().unwrap(), Duration::from_secs(5), |s| {
                !s.queue.outbox.is_empty()
            })
            .unwrap();
        assert!(!timeout.timed_out(), "outbox did not drain");
    }

    fn shared(&self) -> &Shared {
        &self.0.0
    }
    /// Create an independent client, separate from the shared init handle.
    pub fn new(key: &str, mut options: Options) -> Option<Self> {
        options.resolve_endpoint()?;
        options.normalize();
        if options.hang_threshold < Duration::from_millis(250) {
            options.hang_threshold = Duration::from_millis(250);
            (options.logger)("duckpanel: hang_threshold below minimum; using 250 ms");
        }
        if !options.hang_error.is_zero() && options.hang_error < options.hang_threshold {
            options.hang_error = options.hang_threshold;
            (options.logger)(&format!(
                "duckpanel: hang_error below hang_threshold; using {} ms",
                options.hang_threshold.as_millis()
            ));
        }
        let rate = options.performance_sample_rate;
        if !(0.0..=1.0).contains(&rate) {
            let value = if rate.is_finite() {
                rate.clamp(0.0, 1.0)
            } else {
                1.0
            };
            (options.logger)(&format!(
                "duckpanel: performance_sample_rate out of range; using {value}"
            ));
            options.performance_sample_rate = value;
        }
        let ttl = options.lifetime(options.ttl.as_ref(), now());
        let store = Store::open(options.storage_directory.clone(), key).ok();
        let mut queue = match store.as_ref().map(|s| s.load(options.logger.as_ref())) {
            Some(Ok(q)) => q,
            Some(Err(_)) => {
                (options.logger)("duckpanel: unreadable state; starting empty");
                Queue::default()
            }
            None => {
                (options.logger)("duckpanel: storage unavailable; using memory");
                Queue::default()
            }
        };
        crate::validation::drop_reserved(&mut queue.registered, options.logger.as_ref());
        if queue.anon_id.is_empty() {
            queue.anon_id = queue.distinct_id.clone();
        }
        let opted_out = queue.consent_out.unwrap_or(options.opt_out_by_default);
        if opted_out {
            queue.clear_work();
        }
        queue.limit(options.max_queued_events);
        let held = attachments::restore(
            store.as_ref(),
            &mut queue,
            options.attach_logs && !opted_out,
        );
        let deadline = (!queue.pending.is_empty()).then(Instant::now);
        let transport = Transport::new(&options.endpoint, key, options.request_timeout);
        let clock = options.monotonic_clock.take().unwrap_or_else(|| {
            let start = Instant::now();
            Arc::new(move || start.elapsed().as_secs_f64() * 1000.0)
        });
        let shared = Arc::new(Shared {
            logs: Default::default(),
            log_epoch: AtomicU64::new(0),
            held: Mutex::new(held),
            source: Mutex::default(),
            no_capture: AtomicBool::default(),
            warned_source: AtomicBool::default(),
            warned_review: AtomicBool::default(),
            opted_out: AtomicBool::new(opted_out),
            sampled: queue.sample < options.performance_sample_rate,
            clock,
            seq: std::sync::atomic::AtomicU64::new(queue.journal_seq),
            journal: Mutex::new(Journal {
                // Reserve randomness outside the panic hook.
                log_ids: if options.attach_logs && options.capture_errors {
                    (0..attachments::MAX_HELD)
                        .map(|_| Uuid::new_v4().to_string())
                        .collect()
                } else {
                    Vec::new()
                },
                fatal: Default::default(),
                limiter: Default::default(),
                identity: (!opted_out).then(|| queue.distinct_id.clone()),
            }),
            auto: auto::properties(options.app_version.as_deref()),
            window_start: AtomicU64::new(NO_WINDOW),
            hang_epoch: AtomicU64::new(0),
            frame_counts: Default::default(),
            perf: Mutex::default(),
            state: Mutex::new(State {
                waiting: None,
                last_shot: None,
                watch_frames: false,
                summary_deadline: None,
                timers: Vec::new(),
                #[cfg(duckpanel_native)]
                native: None,
                #[cfg(duckpanel_native)]
                hang: None,
                session: Session::new(now()),
                trail_epoch: 0,
                trail: Default::default(),
                opted_out,
                queue,
                deadline,
                snapshot_deadline: None,
                #[cfg(test)]
                worker_held: HOLD_NEW_WORKERS.get(),
                stopped: false,
                save_failed: store.as_ref().is_some_and(Store::journal_disabled),
            }),
            changed: Condvar::new(),
            options,
            ttl,
            store,
        });
        if shared.save(&mut shared.state.lock().unwrap()) {
            shared.warn_storage();
        }
        if shared.options.capture_errors {
            errors::install(&shared);
        }
        #[cfg(duckpanel_native)]
        shared.recover_native();
        #[cfg(not(duckpanel_native))]
        if shared.options.native_crashes == Some(true) {
            (shared.options.logger)(
                "duckpanel: native crash capture is not available on this platform",
            );
        }
        let worker = shared.clone();
        if thread::Builder::new()
            .spawn(move || worker.run(transport))
            .is_err()
        {
            shared.state.lock().unwrap().stopped = true;
            (shared.options.logger)("duckpanel: unable to start delivery thread");
        }
        let client = Self(Arc::new(Handle(shared)));
        if let Some(writer) = &client.shared().options.log_writer {
            writer.bind(&client);
        }
        Some(client)
    }
    pub fn distinct_id(&self) -> String {
        self.shared()
            .state
            .lock()
            .unwrap()
            .queue
            .distinct_id
            .clone()
    }
    #[doc(hidden)]
    pub fn measures(&self, kind: PerformanceKind) -> bool {
        let shared = self.shared();
        if shared.opted_out.load(Ordering::Relaxed) {
            return false;
        }
        let switches = &shared.options.performance;
        match kind {
            PerformanceKind::AppStart => switches.app_start,
            PerformanceKind::ScreenLoad => switches.screen_load && shared.sampled,
            PerformanceKind::WebVitals => switches.web_vitals,
            PerformanceKind::Hangs => switches.hangs,
            PerformanceKind::Frames => switches.frames && shared.sampled,
            PerformanceKind::Network => switches.network && shared.sampled,
        }
    }

    #[doc(hidden)]
    pub fn monotonic_ms(&self) -> f64 {
        (self.shared().clock)()
    }
    #[doc(hidden)]
    pub fn record_app_start(&self, ms: f64, warm: bool) {
        if !self.measures(PerformanceKind::AppStart)
            || !self.shared().valid_duration(ms)
            || ms.round() > 60_000.
        {
            return;
        }
        let kind = if warm { "warm" } else { "cold" };
        self.record_duration("$app_start", ms, Some(("$start_kind", kind.into())));
    }
    #[doc(hidden)]
    pub fn record_screen_load(&self, ms: f64) {
        if !self.measures(PerformanceKind::ScreenLoad)
            || !self.shared().valid_duration(ms)
            || ms.round() > 60_000.
        {
            return;
        }
        let mut perf = self.shared().perf.lock().unwrap_or_else(|e| e.into_inner());
        let Some(screen) = perf.screen.clone() else {
            return;
        };
        let now = self.monotonic_ms();
        while perf
            .screen_loads
            .front()
            .is_some_and(|t| now - t >= 60_000.)
        {
            perf.screen_loads.pop_front();
        }
        if perf.screen_loads.len() >= 60 {
            return;
        }
        perf.screen_loads.push_back(now);
        drop(perf);
        self.record_duration("$screen_load", ms, Some(("$screen_name", screen)));
    }
    #[doc(hidden)]
    pub fn record_hang(&self, ms: f64) {
        // Before any early return, so a stack sampled during this hang is
        // never saved after it; `take_hang` below runs after the bump.
        self.shared().hang_epoch.fetch_add(1, Ordering::SeqCst);
        if !self.measures(PerformanceKind::Hangs)
            || !self.shared().valid_duration(ms)
            || ms.round() / 1000. < self.shared().options.hang_threshold.as_secs_f64()
        {
            return;
        }
        #[cfg(duckpanel_native)]
        let held = self.shared().take_hang();
        // A debugger break is not a hang.
        #[cfg(duckpanel_native)]
        if crate::native::debugger_attached() {
            return;
        }
        let mut perf = self.shared().perf.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.monotonic_ms();
        let spaced = !perf.last_hang.is_some_and(|t| now - t < 10_000.);
        let screen = perf.screen.clone();
        if spaced {
            perf.last_hang = Some(now);
        }
        drop(perf);
        if spaced {
            self.record_duration("$hang", ms, screen.map(|name| ("$screen_name", name)));
        }
        #[cfg(duckpanel_native)]
        if let Some((time, p)) =
            held.filter(|_| ms.round() >= self.shared().options.hang_error.as_millis() as f64)
        {
            let shared = self.shared();
            if let Some((state, event)) = shared.native_report(time, p, "hang", false) {
                self.update(state, Snapshot::Coalesce, |s| {
                    if !s.opted_out {
                        shared.enqueue_error(s, event);
                    }
                    Ok(())
                });
            }
        }
    }
    /// Whether a watchdog should sample the main thread when it hangs.
    #[doc(hidden)]
    pub fn hang_errors_on(&self) -> bool {
        #[cfg(duckpanel_native)]
        return self.shared().hang_errors_on();
        #[cfg(not(duckpanel_native))]
        false
    }
    /// The main thread's stack, once per hang that passes `hang_error`; it is
    /// sent when the hang ends, or on the next launch if the app dies first.
    /// `epoch` is `hang_epoch()` read before sampling: a stack sampled for a
    /// hang that has since ended is dropped.
    #[doc(hidden)]
    pub fn hang_stack(&self, stack: crate::NativeStack, epoch: u64) {
        #[cfg(duckpanel_native)]
        self.shared().hang_stack(stack, epoch);
        #[cfg(not(duckpanel_native))]
        let _ = (stack, epoch);
    }
    /// Read by a watchdog before it samples, then passed to `hang_stack`.
    #[doc(hidden)]
    pub fn hang_epoch(&self) -> u64 {
        self.shared().hang_epoch.load(Ordering::SeqCst)
    }
    fn record_duration(&self, event: &str, ms: f64, extra: Option<(&str, String)>) {
        self.active(Snapshot::Coalesce, |state| {
            let mut fields =
                Properties::from_iter([("$duration_ms".into(), (ms.round() as u64).into())]);
            if let Some((key, value)) = extra {
                fields.insert(key.into(), value.into());
            }
            self.shared()
                .queue_performance(state, event, fields, Properties::new(), false)
        })
    }

    #[doc(hidden)]
    pub fn record_frame(&self, ms: f64) {
        if self.measures(PerformanceKind::Frames) {
            let shared = self.shared();
            if !shared.valid_duration(ms) {
                return;
            }
            shared.frame_counts[summaries::frame_bucket(ms)].fetch_add(1, Ordering::Relaxed);
            shared.open_window();
        }
    }
    #[doc(hidden)]
    pub fn watch_frames(&self) {
        let shared = self.shared();
        shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watch_frames = true;
        shared.changed.notify_all();
    }
    #[doc(hidden)]
    pub fn start_call(&self, method: &str, url: &str) -> CallTimer {
        CallTimer {
            client: self.clone(),
            method: method.into(),
            url: url.into(),
            start: self.monotonic_ms(),
        }
    }

    #[doc(hidden)]
    pub fn record_request(&self, url: &str, method: &str, ms: f64, status: Option<u16>) {
        if !self.measures(PerformanceKind::Network) {
            return;
        }
        let options = &self.shared().options;
        let Ok(request) = url::Url::parse(url) else {
            return;
        };
        let Ok(base) = url::Url::parse(&options.endpoint) else {
            return;
        };
        if request.origin() == base.origin()
            && request
                .path()
                .strip_prefix(base.path().trim_end_matches('/'))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        {
            return;
        }
        let Some(mut name) = crate::naming::parsed_endpoint_name(&request) else {
            return;
        };
        if let Some(callback) = &options.network_name {
            let Some(custom) = errors::network_name(|| callback(url, method, &name)) else {
                return;
            };
            if custom.is_empty() {
                (options.logger)("duckpanel: empty network_name result; using default");
            } else {
                name = custom;
            }
        }
        self.record_call(&name, method, ms, status);
    }

    #[doc(hidden)]
    pub fn record_call(&self, endpoint: &str, method: &str, ms: f64, status: Option<u16>) {
        if !self.measures(PerformanceKind::Network) {
            return;
        }
        if endpoint.is_empty() || method.is_empty() || endpoint.len() > 8192 || method.len() > 8192
        {
            (self.shared().options.logger)("duckpanel: invalid endpoint or method; call dropped");
            return;
        }
        let method = method.to_uppercase();
        if [endpoint, &method]
            .iter()
            .any(|v| serde_json::to_vec(v).map_or(true, |b| b.len() > 8192))
        {
            (self.shared().options.logger)("duckpanel: endpoint or method too long; call dropped");
            return;
        }
        let shared = self.shared();
        if !shared.valid_duration(ms) {
            return;
        }
        let mut perf = shared.perf.lock().unwrap_or_else(|e| e.into_inner());
        if shared.opted_out.load(Ordering::Relaxed) {
            return;
        }
        shared.open_window();
        perf.window.call((endpoint.into(), method), ms, status);
        drop(perf);
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.summary_deadline.is_none() {
            shared.arm_summary(&mut state);
            shared.changed.notify_all();
        }
    }
    #[cfg(test)]
    fn summary_deadline(&self) -> Option<Instant> {
        self.shared().state.lock().unwrap().summary_deadline
    }
    #[doc(hidden)]
    pub fn run_due(&self) {
        self.shared().run_due();
    }
    #[doc(hidden)]
    pub fn background(&self) {
        let shared = self.shared();
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let warnings = shared.end_window(&mut state, None).unwrap_or_default();
        let warn = shared.start_flush(&mut state);
        drop(state);
        shared.report_summary(warnings, warn);
    }
    pub fn has_opted_out(&self) -> bool {
        self.shared().state.lock().unwrap().opted_out
    }
    fn update(
        &self,
        mut state: std::sync::MutexGuard<'_, State>,
        snapshot: Snapshot,
        change: impl FnOnce(&mut State) -> Result<(), &'static str>,
    ) {
        let shared = self.shared();
        let result = change(&mut state);
        let warn = (matches!(snapshot, Snapshot::Immediate) || state.snapshot_deadline.is_none())
            && shared.save(&mut state);
        drop(state);
        shared.changed.notify_all();
        if warn {
            shared.warn_storage()
        }
        if let Err(msg) = result {
            (shared.options.logger)(msg)
        }
    }
    pub fn opt_out(&self) {
        self.consent(true)
    }
    pub fn opt_in(&self) {
        self.consent(false)
    }
    fn consent(&self, out: bool) {
        self.update(
            self.shared().state.lock().unwrap(),
            Snapshot::Immediate,
            |s| {
                let shared = self.shared();
                if out || s.opted_out {
                    let mut perf = shared.perf.lock().unwrap_or_else(|e| e.into_inner());
                    shared.opted_out.store(true, Ordering::Relaxed);
                    shared.window_start.store(NO_WINDOW, Ordering::Relaxed);
                    for count in &shared.frame_counts {
                        count.store(0, Ordering::Relaxed);
                    }
                    perf.window = Default::default();
                    s.summary_deadline = None;
                }
                #[cfg(duckpanel_native)]
                let changed = s.opted_out != out;
                s.opted_out = out;
                shared.opted_out.store(out, Ordering::Release);
                s.queue.consent_out = Some(out);
                s.trail.clear();
                s.trail_epoch = s.trail_epoch.wrapping_add(1);
                if out {
                    if let Some(waiting) = s.waiting.take() {
                        s.session.set_mark_for(&waiting.event, false);
                    }
                    shared.clear_attachments();
                    s.timers.clear();
                    s.queue.clear_work();
                    s.deadline = None;
                }
                #[cfg(duckpanel_native)]
                if changed || out {
                    return shared.restart_native(s, true);
                }
                Ok(())
            },
        )
    }
    pub fn reset(&self) {
        self.update(
            self.shared().state.lock().unwrap(),
            Snapshot::Immediate,
            |s| {
                self.shared().finish_picture(s, None);
                self.shared().clear_attachments();
                s.queue.anon_id = Uuid::new_v4().to_string();
                s.queue.distinct_id = s.queue.anon_id.clone();
                s.queue.registered.clear();
                s.queue.groups.clear();
                s.session = Session::new(now());
                s.trail.clear();
                s.trail_epoch = s.trail_epoch.wrapping_add(1);
                #[cfg(duckpanel_native)]
                return self.shared().restart_native(s, false);
                #[cfg(not(duckpanel_native))]
                Ok(())
            },
        )
    }
    /// Sets the current screen. Names are sent as given, up to 200 characters.
    /// Keep IDs out of names. For path-based routes, use [crate::route_name].
    pub fn screen(&self, name: &str) {
        let shared = self.shared();
        if name.is_empty() {
            (shared.options.logger)("duckpanel: empty screen name, ignored");
            return;
        }
        let name = if let Some((end, _)) = name.char_indices().nth(200) {
            (shared.options.logger)("duckpanel: screen name truncated to 200 characters");
            &name[..end]
        } else {
            name
        };
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut perf = shared.perf.lock().unwrap_or_else(|e| e.into_inner());
        shared.drain_frames(&mut perf);
        perf.screen = Some(name.to_owned());
        drop(perf);
        if !state.opted_out {
            state.push_crumb(serde_json::json!({"t":now(),"kind":"screen","message":name}));
            #[cfg(duckpanel_native)]
            shared.publish_native(&state);
        }
    }

    pub fn register(&self, props: Properties) {
        self.active_props(Snapshot::Immediate, props, |s, props| {
            s.queue.registered.extend(props);
            Ok(())
        })
    }
    pub fn identify(&self, user_id: &str) {
        self.active(Snapshot::Immediate, |s| {
            if user_id.is_empty() {
                return Err("duckpanel: identify() needs a user id, ignored");
            }
            if user_id == s.queue.distinct_id {
                return Ok(());
            }
            s.queue.distinct_id = user_id.into();
            let p = Properties::from_iter([(
                "$anon_distinct_id".into(),
                Value::String(s.queue.anon_id.clone()),
            )]);
            self.enqueue(s, "$identify", p, None)
        })
    }
    pub fn set_user_properties(&self, props: Properties) {
        self.user_update("$set", props)
    }
    pub fn set_once(&self, props: Properties) {
        self.user_update("$set_once", props)
    }
    pub fn increment(&self, name: &str, by: Option<f64>) {
        let amount = match by {
            None => Value::from(1),
            Some(n) if n.is_finite() => Value::from(n),
            _ => {
                self.active(Snapshot::Immediate, |_| {
                    Err("duckpanel: increment needs a finite number, ignored")
                });
                return;
            }
        };
        self.user_update("$add", Properties::from_iter([(name.into(), amount)]))
    }
    fn user_update(&self, key: &str, props: Properties) {
        self.track(
            key,
            Properties::from_iter([(key.into(), Value::Object(props))]),
            None,
        )
    }
    fn active_props(
        &self,
        snapshot: Snapshot,
        mut props: Properties,
        change: impl FnOnce(&mut State, Properties) -> Result<(), &'static str>,
    ) {
        let mut warning = None;
        self.active(snapshot, |state| {
            warning = crate::validation::remove_reserved(&mut props);
            change(state, props)
        });
        if let Some(message) = warning {
            (self.shared().options.logger)(message);
        }
    }

    fn active(&self, snapshot: Snapshot, f: impl FnOnce(&mut State) -> Result<(), &'static str>) {
        let state = self.shared().state.lock().unwrap();
        if !state.opted_out {
            self.update(state, snapshot, f)
        }
    }
    /// Starts a named timer, restarting it if already running. Up to 100 can run at once.
    pub fn time(&self, name: &str) {
        let shared = self.shared();
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.opted_out {
            return;
        }
        let warning = if name.is_empty() || name.chars().nth(255).is_some() {
            "duckpanel: timer name must contain 1 to 255 characters"
        } else if let Some((_, start)) = state.timers.iter_mut().find(|(key, _)| key == name) {
            *start = (shared.clock)();
            "duckpanel: timer already running; restarted"
        } else if state.timers.len() >= 100 {
            "duckpanel: 100 timers already running"
        } else {
            state.timers.push((name.into(), (shared.clock)()));
            return;
        };
        drop(state);
        (shared.options.logger)(warning);
    }

    /// Stops a timer and reports its duration in milliseconds. Property names starting
    /// with `$` are reserved. Timings over 24 hours are discarded.
    pub fn time_end(&self, name: &str, props: Properties) {
        self.active(Snapshot::Coalesce, |state| {
            let index = state
                .timers
                .iter()
                .position(|(key, _)| key == name)
                .ok_or("duckpanel: timer not running")?;
            let (name, start) = state.timers.remove(index);
            let duration = ((self.shared().clock)() - start).round();
            if !(0.0..=86_400_000.0).contains(&duration) {
                return Err("duckpanel: duration outside 0 to 24 hours; timing dropped");
            }
            let fields = Properties::from_iter([
                ("$name".into(), name.into()),
                ("$duration_ms".into(), (duration as u64).into()),
            ]);
            self.shared()
                .queue_performance(state, "$timing", fields, props, false)
        })
    }

    /// Remember an account for subsequent events across launches. Pass `None` as
    /// the id to forget it. With an id and properties, also queue a `$group_set`.
    /// Up to five types (1–40 lowercase ASCII letters, digits or underscores)
    /// can be remembered. IDs must contain 1–255 Unicode characters.
    pub fn group(&self, kind: &str, id: Option<&str>, props: Option<Properties>) {
        self.group_value(kind, &Value::from(id), props.map(Value::Object).as_ref())
    }

    #[doc(hidden)]
    pub fn group_value(&self, kind: &str, id: &Value, props: Option<&Value>) {
        self.active(Snapshot::Immediate, |s| {
            if !valid_group_type(kind) {
                return Err("duckpanel: invalid group type");
            }
            if let Some(p) = props {
                validate_event(
                    "$group_set",
                    p.as_object()
                        .ok_or("duckpanel: group properties must be an object")?,
                )?;
            }
            if id.is_null() {
                s.queue.groups.remove(kind);
            } else {
                let id = id
                    .as_str()
                    .filter(|v| valid_group_id(v))
                    .ok_or("duckpanel: invalid group id")?;
                if s.queue.groups.len() >= 5 && !s.queue.groups.contains_key(kind) {
                    return Err("duckpanel: at most five group types");
                }
                let previous = s.queue.groups.insert(kind.into(), id.into());
                if let Some(p) = props {
                    let fields = Properties::from_iter([
                        ("$group_type".into(), kind.into()),
                        ("$group_id".into(), id.into()),
                        ("$set".into(), p.clone()),
                    ]);
                    if let Err(w) = self.enqueue(s, "$group_set", fields, None) {
                        if let Some(old) = previous {
                            s.queue.groups.insert(kind.into(), old);
                        } else {
                            s.queue.groups.remove(kind);
                        }
                        return Err(w);
                    }
                    return Ok(());
                }
            }
            #[cfg(duckpanel_native)]
            self.shared().publish_native(s);
            Ok(())
        })
    }

    pub fn track(&self, event: &str, props: Properties, ttl: Option<Value>) {
        self.active_props(Snapshot::Coalesce, props, |s, props| {
            if let Err(w) = crate::validation::check_reserved_event(event) {
                s.queue.record_drop();
                return Err(w);
            }
            self.enqueue(s, event, props, ttl)
        })
    }
    fn enqueue(
        &self,
        state: &mut State,
        event: &str,
        caller: Properties,
        ttl: Option<Value>,
    ) -> Result<(), &'static str> {
        let shared = self.shared();
        let time = now();
        let mut props = state.queue.registered.clone();
        props.extend(shared.auto.clone());
        shared.options.add_release_props(&mut props);
        if let Some(screen) = &shared.perf.lock().unwrap_or_else(|e| e.into_inner()).screen {
            props.insert("$screen_name".into(), screen.clone().into());
        }
        // A rejected track must not extend or renew the session.
        let mut session = state.session.clone();
        session.touch(time);
        props.insert("$session_id".into(), session.id.clone().into());
        props.extend(caller.clone());
        state.queue.add_groups(&mut props);
        session.add_mark(&mut props);
        if let Err(w) = validate_event(event, &props) {
            if event != "$group_set" {
                state.queue.record_drop();
            }
            return Err(w);
        }
        state.session = session;
        self.queue_event(state, event, props, caller, ttl, time)
    }

    fn queue_event(
        &self,
        state: &mut State,
        event: &str,
        props: Properties,
        caller: Properties,
        ttl: Option<Value>,
        time: i64,
    ) -> Result<(), &'static str> {
        let mut crumb = serde_json::json!({"t":time,"kind":"event","message":event});
        crumb["data"] = Value::Object(caller);
        errors::fit_crumb(&mut crumb);
        state.push_crumb(crumb);
        #[cfg(duckpanel_native)]
        self.shared().publish_native(state);
        self.shared().deliver_event(state, event, props, ttl, time)
    }

    #[doc(hidden)]
    pub fn start_flush(&self) {
        let shared = self.shared();
        let mut state = shared.state.lock().unwrap();
        let warn = shared.start_flush(&mut state);
        drop(state);
        if warn {
            shared.warn_storage();
        }
    }

    /// Wait up to five seconds for currently due attempts. Retries continue in the background.
    pub fn flush(&self) -> bool {
        self.shared().flush(false)
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        #[cfg(duckpanel_native)]
        self.0.stop_native(
            &mut self.0.state.lock().unwrap_or_else(|e| e.into_inner()),
            false,
        );
        self.0.flush(true);
    }
}
impl Shared {
    fn queue_performance(
        &self,
        state: &mut State,
        event: &str,
        fields: Properties,
        caller: Properties,
        summary: bool,
    ) -> Result<(), &'static str> {
        if state.opted_out {
            return Ok(());
        }
        if caller.keys().any(|key| key.starts_with('$')) {
            return Err("duckpanel: reserved property starting with $; performance event dropped");
        }
        let time = now();
        let mut props = Properties::new();
        for key in [
            "$platform",
            "$os",
            "$os_version",
            "$app_version",
            "$device_model",
        ] {
            if let Some(value) = self.auto.get(key) {
                props.insert(key.into(), value.clone());
            }
        }
        self.options.add_release_props(&mut props);
        let session = (!summary).then(|| {
            let mut session = state.session.clone();
            session.touch(time);
            props.insert("$session_id".into(), session.id.clone().into());
            session.add_mark(&mut props);
            session
        });
        props.extend(caller);
        props.extend(fields);
        crate::validation::validate_event(event, &props)?;
        if let Some(session) = session {
            #[cfg(duckpanel_native)]
            let renewed = session.id != state.session.id;
            state.session = session;
            #[cfg(duckpanel_native)]
            if renewed {
                self.publish_native(state);
            }
        }
        self.deliver_event(state, event, props, None, time)
    }

    fn deliver_event(
        &self,
        state: &mut State,
        event: &str,
        props: Properties,
        ttl: Option<Value>,
        time: i64,
    ) -> Result<(), &'static str> {
        let shared = self;
        let per_call = ttl
            .filter(|_| !event.starts_with('$'))
            .map(|v| Ttl::validate(&v, time))
            .transpose();
        let ttl_days = shared
            .ttl
            .into_iter()
            .chain(per_call.ok().flatten())
            .map(|t| t.event_days(time))
            .min();
        let distinct_id = state.queue.distinct_id.clone();
        let event = Event {
            log_id: None,
            event: event.into(),
            time,
            props,
            distinct_id,
            ttl_days,
        };
        self.enqueue(state, event);
        per_call.map(|_| ())
    }
    fn enqueue(&self, state: &mut State, event: Event) {
        let shared = self;
        let opts = &self.options;
        if let Some(store) = &shared.store {
            let _journal = shared.journal.lock().unwrap();
            state.queue.journal_seq = shared.next_seq();
            if store.append(state.queue.journal_seq, &event).is_ok() {
                state
                    .snapshot_deadline
                    .get_or_insert_with(|| Instant::now() + Duration::from_millis(100));
            } else {
                // Fall back to a synchronous snapshot if journaling fails.
                state.snapshot_deadline = None;
            }
        }
        state.session.set_mark_for(&event, true);
        state.queue.pending.push_back(event);
        shared.resolve(&state.queue.limit(opts.max_queued_events), None);
        state
            .deadline
            .get_or_insert_with(|| Instant::now() + opts.flush_interval);
        if state.queue.pending.len() >= opts.flush_at {
            shared.build(state);
            state.snapshot_deadline = None;
        }
    }

    fn valid_duration(&self, ms: f64) -> bool {
        if ms.is_finite() && ms >= 0. {
            return true;
        }
        (self.options.logger)("duckpanel: invalid duration; measurement dropped");
        false
    }
    fn open_window(&self) -> bool {
        self.window_start.load(Ordering::Acquire) == NO_WINDOW
            && self
                .window_start
                .compare_exchange(
                    NO_WINDOW,
                    (self.clock)().to_bits(),
                    Ordering::Release,
                    Ordering::Relaxed,
                )
                .is_ok()
    }
    fn drain_frames(&self, perf: &mut Perf) {
        let counts = self
            .frame_counts
            .each_ref()
            .map(|c| u64::from(c.swap(0, Ordering::Relaxed)));
        perf.window
            .frames(perf.screen.as_deref().unwrap_or("unknown"), counts);
    }
    fn arm_summary(&self, state: &mut State) {
        let start = self.window_start.load(Ordering::Acquire);
        if state.summary_deadline.is_none() && start != NO_WINDOW {
            state.summary_deadline = Some(summary_deadline(start, (self.clock)()));
        }
    }
    fn end_window(&self, state: &mut State, now: Option<f64>) -> Option<Vec<&'static str>> {
        let mut perf = self.perf.lock().unwrap_or_else(|e| e.into_inner());
        state.summary_deadline = None;
        let start = self.window_start.load(Ordering::Acquire);
        if start == NO_WINDOW {
            return None;
        }
        if let Some(now) = now {
            if now - f64::from_bits(start) < 60000. {
                state.summary_deadline = Some(summary_deadline(start, now));
                return None;
            }
        }
        self.window_start.store(NO_WINDOW, Ordering::Release);
        self.drain_frames(&mut perf);
        let window = std::mem::take(&mut perf.window);
        drop(perf);
        Some(
            window
                .events()
                .filter_map(|(event, fields)| {
                    self.queue_performance(state, event, fields, Properties::new(), true)
                        .err()
                })
                .collect(),
        )
    }
    fn report_summary(&self, warnings: Vec<&'static str>, warn: bool) {
        if warn {
            self.warn_storage();
        }
        for msg in warnings {
            (self.options.logger)(msg);
        }
    }
    fn run_due(&self) {
        let now = (self.clock)();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(warnings) = self.end_window(&mut state, Some(now)) else {
            self.changed.notify_all();
            return;
        };
        let warn = state.snapshot_deadline.is_none() && self.save(&mut state);
        drop(state);
        self.changed.notify_all();
        self.report_summary(warnings, warn);
    }

    fn next_seq(&self) -> u64 {
        self.seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .wrapping_add(1)
    }
    fn build(&self, state: &mut State) {
        state.queue.build(
            self.options.flush_at,
            self.options.sdk_name.unwrap_or(crate::SDK_NAME),
        );
        state.deadline = None;
    }
    fn warn_storage(&self) {
        (self.options.logger)("duckpanel: could not save state")
    }
    fn save(&self, state: &mut State) -> bool {
        state.snapshot_deadline = None;
        // Include fatal reports in every snapshot (including Drop), but keep them
        // out of the live worker's queue until the next launch.
        let mut journal = self.journal.lock().unwrap();
        journal.identity = (!state.opted_out).then(|| state.queue.distinct_id.clone());
        if state.opted_out {
            journal.fatal.clear();
        }
        state.queue.journal_seq = self.seq.load(std::sync::atomic::Ordering::Relaxed);
        let pending = state.queue.pending.len();
        state.queue.pending.extend(journal.fatal.iter().cloned());
        let failed = self
            .store
            .as_ref()
            .is_some_and(|s| s.save(&state.queue).is_err());
        state.queue.pending.truncate(pending);
        let warn = failed && !state.save_failed;
        state.save_failed = failed;
        warn
    }
    fn start_flush(&self, state: &mut State) -> bool {
        self.finish_picture(state, None);
        self.build(state);
        let warn = self.save(state);
        self.changed.notify_all();
        warn
    }
    fn flush(&self, closing: bool) -> bool {
        let start = Instant::now();
        let mut state = self.state.lock().unwrap();
        let warnings = if closing {
            self.end_window(&mut state, None).unwrap_or_default()
        } else {
            Vec::new()
        };
        let warn = self.start_flush(&mut state);
        let cutoff = Instant::now();
        let due = |s: &State| s.queue.outbox.iter().any(|b| b.due <= cutoff);
        let (mut state, _) = self
            .changed
            .wait_timeout_while(
                state,
                Duration::from_secs(5).saturating_sub(start.elapsed()),
                |s| !s.stopped && due(s),
            )
            .unwrap();
        let done = !due(&state);
        if closing {
            state.stopped = true;
            self.changed.notify_all();
        }
        drop(state);
        self.report_summary(warnings, warn);
        done
    }
    fn run(&self, transport: Transport) {
        let mut state = self.state.lock().unwrap();
        #[cfg(all(duckpanel_native, target_os = "linux"))]
        let mut refresh = Instant::now();
        let mut prefer_upload = false;
        while !state.stopped {
            #[cfg(test)]
            if state.worker_held {
                state = self.changed.wait(state).unwrap();
                continue;
            }
            self.arm_summary(&mut state);
            let now = Instant::now();
            if state.summary_deadline.is_some_and(|t| t <= now) {
                drop(state);
                self.run_due();
                state = self.state.lock().unwrap();
                continue;
            }
            // Linux has no load callback: rescan the loaded modules at most
            // once a second while the crash handler is installed.
            #[cfg(all(duckpanel_native, target_os = "linux"))]
            if state.native.is_some() && now >= refresh {
                refresh = now + Duration::from_secs(1);
                drop(state);
                crate::native::refresh();
                state = self.state.lock().unwrap();
                continue;
            }
            #[cfg(all(duckpanel_native, target_os = "linux"))]
            let scan = state.native.as_ref().map(|_| refresh);
            #[cfg(not(all(duckpanel_native, target_os = "linux")))]
            let scan: Option<Instant> = None;
            let picture = state.waiting.as_ref().map(|w| w.deadline);
            if picture.is_some_and(|t| t <= now) {
                self.finish_picture(&mut state, None);
                self.changed.notify_all();
                if state.snapshot_deadline.is_none() && self.save(&mut state) {
                    drop(state);
                    self.warn_storage();
                    state = self.state.lock().unwrap();
                }
                continue;
            }
            let flush_due = state.deadline.is_some_and(|t| t <= now);
            if flush_due || state.snapshot_deadline.is_some_and(|t| t <= now) {
                if flush_due {
                    self.build(&mut state);
                }
                if self.save(&mut state) {
                    drop(state);
                    self.warn_storage();
                    state = self.state.lock().unwrap();
                }
                continue;
            }
            let attachment = self.next_attachment(now);
            let batch = state.queue.outbox.iter().find(|b| b.due <= now);
            if !state.opted_out
                && attachment.is_some_and(|t| t <= now)
                && (prefer_upload || batch.is_none())
            {
                drop(state);
                self.upload(&transport);
                state = self.state.lock().unwrap();
                self.changed.notify_all();
                prefer_upload = false;
                continue;
            }
            if let Some(batch) = batch {
                prefer_upload = true;
                let ids = batch.attachment_ids.clone();
                let body = batch.body.clone();
                drop(state);
                use crate::transport::Answer;
                let result = transport.batch(&body.bytes);
                let retry = matches!(result, Answer::Retry);
                let answer = match result {
                    Answer::Success(bytes) if !ids.is_empty() => {
                        serde_json::from_slice(&bytes).ok()
                    }
                    _ => None,
                };
                state = self.state.lock().unwrap();
                if state.stopped {
                    break;
                }
                // The in-flight batch may have been evicted or cleared while HTTP ran.
                if state.queue.complete(&body, retry) {
                    if !retry {
                        self.resolve(&ids, answer.as_ref());
                    }
                    let warn = self.save(&mut state);
                    self.changed.notify_all();
                    if warn {
                        drop(state);
                        self.warn_storage();
                        state = self.state.lock().unwrap();
                    }
                }
                continue;
            }
            let poll_frames = state.watch_frames
                && !state.opted_out
                && self.sampled
                && self.options.performance.frames
                && state.summary_deadline.is_none();
            let next = state
                .queue
                .outbox
                .iter()
                .map(|b| b.due)
                .chain(attachment)
                .chain(picture)
                .chain(scan)
                .chain(poll_frames.then(|| now + Duration::from_secs(1)))
                .chain(state.summary_deadline)
                .chain(state.deadline)
                .chain(state.snapshot_deadline)
                .min();
            state = match next {
                Some(t) => {
                    self.changed
                        .wait_timeout(state, t.saturating_duration_since(Instant::now()))
                        .unwrap()
                        .0
                }
                None => self.changed.wait(state).unwrap(),
            };
        }
    }
}

#[path = "errors.rs"]
mod errors;
pub use errors::StackFrame;
#[cfg(test)]
#[path = "identity_tests.rs"]
mod identity_tests;

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod snapshot_tests;

#[cfg(test)]
impl Client {
    pub(crate) fn panic_test(&self, locked: bool) {
        let mut state = self.shared().state.lock().unwrap();
        state
            .trail
            .push_back(serde_json::json!({"message":"before"}));
        if locked {
            panic!("failure");
        }
    }
}

#[path = "server.rs"]
pub mod server;

#[cfg(test)]
#[path = "performance_tests.rs"]
mod performance_tests;

#[path = "summaries.rs"]
mod summaries;

#[cfg(test)]
#[path = "attachments_tests.rs"]
mod attachments_tests;
