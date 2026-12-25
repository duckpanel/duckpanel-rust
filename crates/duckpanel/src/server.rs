use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone)]
pub struct ServerOptions {
    pub endpoint: String,
    pub flush_at: usize,
    pub flush_interval: Duration,
    pub max_queued_events: usize,
    pub ttl: Option<Value>,
    pub capture_errors: bool,
    pub environment: Option<String>,
    pub before_send: Option<BeforeSend>,
    pub release: Option<String>,
    pub logger: Logger,
    pub request_timeout: Duration,
    pub default_props: Properties,
    /// Monotonic milliseconds for tests.
    #[doc(hidden)]
    pub monotonic_clock: Option<MonotonicClock>,
    pub shutdown_timeout_ms: i64,
}
impl Default for ServerOptions {
    fn default() -> Self {
        let o = Options::default();
        Self {
            endpoint: o.endpoint,
            flush_at: o.flush_at,
            flush_interval: o.flush_interval,
            max_queued_events: o.max_queued_events,
            ttl: None,
            capture_errors: false,
            environment: None,
            before_send: None,
            release: None,
            logger: o.logger,
            request_timeout: o.request_timeout,
            default_props: Properties::new(),
            monotonic_clock: None,
            shutdown_timeout_ms: 5000,
        }
    }
}
#[derive(Default, Clone)]
pub struct TrackOptions {
    pub groups: Option<std::collections::BTreeMap<String, String>>,
    pub time: Option<i64>,
    pub ttl: Option<Value>,
}
#[derive(Debug, Clone, Copy)]
pub struct ShutdownReport {
    pub undelivered: usize,
}

struct State {
    queue: Queue,
    deadline: Option<Instant>,
    limiter: errors::Limiter,
    closing: bool,
    stopped: bool,
}
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    opts: Options,
    clock: MonotonicClock,
    defaults: Properties,
    auto: Properties,
    ttl: Option<Ttl>,
    timeout: Duration,
}
struct Handle(Arc<Shared>);
#[derive(Clone)]
pub struct ServerClient(Arc<Handle>);
#[derive(Clone)]
pub struct ServerContext {
    client: ServerClient,
    id: Value,
    props: Properties,
}

pub struct ServerTimer {
    client: ServerClient,
    distinct_id: String,
    name: String,
    start: f64,
    ended: AtomicBool,
}

impl ServerTimer {
    pub fn end(&self, mut props: Properties) {
        let s = self.client.shared();
        if self.ended.swap(true, Ordering::Relaxed) {
            return (s.opts.logger)("duckpanel: timer already ended");
        }
        let duration = ((s.clock)() - self.start).round();
        if duration.is_sign_negative() || !(0.0..=86_400_000.0).contains(&duration) {
            return (s.opts.logger)("duckpanel: duration outside 0 to 24 hours; timing dropped");
        }
        if props.keys().any(|key| key.starts_with('$')) {
            return (s.opts.logger)(
                "duckpanel: timing property names starting with $ are reserved",
            );
        }
        props.extend(s.auto.clone());
        props.insert("$name".into(), self.name.clone().into());
        props.insert("$duration_ms".into(), (duration as u64).into());
        if let Err(w) = crate::validation::validate_event("$timing", &props) {
            s.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .queue
                .record_drop();
            return (s.opts.logger)(w);
        }
        let time = now();
        s.enqueue(
            Event {
                log_id: None,
                event: "$timing".into(),
                distinct_id: self.distinct_id.clone(),
                time,
                props,
                ttl_days: s.ttl.map(|ttl| ttl.event_days(time)),
            },
            None,
        );
    }
}

static FIRST: Mutex<Weak<Handle>> = Mutex::new(Weak::new());
impl ServerClient {
    pub fn current(warn: impl FnOnce(&str)) -> Option<Self> {
        let client = FIRST.lock().unwrap().upgrade().map(Self);
        if client.is_none() {
            warn("duckpanel: call init first");
        }
        client
    }
    pub fn init(key: &str, options: ServerOptions) -> Option<Self> {
        let mut slot = FIRST.lock().unwrap();
        if let Some(first) = slot.upgrade() {
            drop(slot);
            (first.0.opts.logger)("duckpanel: already initialized; ignoring second init");
            return Some(Self(first));
        }
        let client = Self::new(key, options)?;
        *slot = Arc::downgrade(&client.0);
        Some(client)
    }

    fn shared(&self) -> &Shared {
        &self.0.0
    }
    pub fn new(key: &str, mut o: ServerOptions) -> Option<Self> {
        crate::validation::drop_reserved(&mut o.default_props, o.logger.as_ref());
        let mut opts = Options {
            endpoint: o.endpoint,
            flush_at: o.flush_at,
            flush_interval: o.flush_interval,
            max_queued_events: o.max_queued_events,
            ttl: o.ttl,
            capture_errors: o.capture_errors,
            environment: o.environment,
            before_send: o.before_send,
            release: o.release,
            logger: o.logger,
            request_timeout: o.request_timeout,
            ..Default::default()
        };
        opts.resolve_endpoint()?;
        opts.normalize();
        let ms = o.shutdown_timeout_ms.clamp(0, 60000);
        if ms != o.shutdown_timeout_ms {
            (opts.logger)("duckpanel: shutdown_timeout_ms out of range; clamped");
        }
        let ttl = opts.lifetime(opts.ttl.as_ref(), now());
        let mut auto = Properties::from_iter([
            ("$platform".into(), "server".into()),
            ("$runtime".into(), "rust".into()),
        ]);
        opts.add_release_props(&mut auto);
        if let Some(v) = option_env!("DUCKPANEL_RUST_VERSION") {
            auto.insert("$runtime_version".into(), v.into());
        }
        let transport = Transport::new(&opts.endpoint, key, opts.request_timeout);
        let shared = Arc::new(Shared {
            opts,
            clock: o.monotonic_clock.unwrap_or_else(|| {
                let start = Instant::now();
                Arc::new(move || start.elapsed().as_secs_f64() * 1000.0)
            }),
            defaults: o.default_props,
            auto,
            ttl,
            timeout: Duration::from_millis(ms as u64),
            changed: Condvar::new(),
            state: Mutex::new(State {
                queue: Queue::empty(),
                deadline: None,
                closing: false,
                stopped: false,
                limiter: Default::default(),
            }),
        });
        let worker = shared.clone();
        thread::spawn(move || worker.run(transport));
        let handle = Arc::new(Handle(shared));
        if handle.0.opts.capture_errors {
            install(&handle);
        }
        Some(Self(handle))
    }
    pub fn context(&self, id: impl Into<Value>, mut props: Properties) -> ServerContext {
        crate::validation::drop_reserved(&mut props, self.shared().opts.logger.as_ref());
        ServerContext {
            client: self.clone(),
            id: id.into(),
            props,
        }
    }
    fn request(&self, id: impl Into<Value>) -> ServerContext {
        self.context(id, Properties::new())
    }
    pub fn time(&self, distinct_id: impl Into<Value>, name: &str) -> Option<ServerTimer> {
        self.request(distinct_id).time(name)
    }
    pub fn track(
        &self,
        id: impl Into<Value>,
        event: &str,
        props: Properties,
        options: TrackOptions,
    ) {
        self.request(id).track(event, props, options)
    }
    pub fn group(
        &self,
        distinct_id: impl Into<Value>,
        kind: &str,
        id: &str,
        props: Option<Properties>,
    ) {
        self.request(distinct_id).group(kind, id, props)
    }
    pub fn set_user_properties(&self, id: impl Into<Value>, props: Properties) {
        self.request(id).set_user_properties(props)
    }
    pub fn set_once(&self, id: impl Into<Value>, props: Properties) {
        self.request(id).set_once(props)
    }
    pub fn increment(&self, id: impl Into<Value>, name: &str, by: Option<f64>) {
        self.request(id).increment(name, by)
    }
    #[track_caller]
    pub fn capture_error(
        &self,
        id: Option<Value>,
        error: &dyn std::error::Error,
        context: Properties,
    ) {
        self.request(id.unwrap_or_else(|| SERVER_ID.into()))
            .capture_error(error, context)
    }
    pub fn flush(&self) -> bool {
        self.shared().flush()
    }
    pub fn shutdown(&self) -> ShutdownReport {
        self.shared().shutdown(true)
    }
}

impl ServerContext {
    pub fn with_id(&self, id: impl Into<Value>) -> Self {
        Self {
            id: id.into(),
            ..self.clone()
        }
    }
    fn valid(&self) -> Option<(&Shared, String)> {
        let s = self.client.shared();
        if s.state.lock().unwrap().closing {
            (s.opts.logger)(CLOSED);
            return None;
        }
        let Some(id) = self.id.as_str().filter(|id| !id.is_empty()) else {
            (s.opts.logger)(BAD_ID);
            return None;
        };
        Some((s, id.into()))
    }
    pub fn time(&self, name: &str) -> Option<ServerTimer> {
        let (s, distinct_id) = self.valid()?;
        if name.is_empty() || name.chars().nth(255).is_some() {
            (s.opts.logger)("duckpanel: timer name must contain 1 to 255 characters");
            return None;
        }
        Some(ServerTimer {
            client: self.client.clone(),
            distinct_id,
            name: name.into(),
            start: (s.clock)(),
            ended: AtomicBool::new(false),
        })
    }
    fn merged_props(&self, props: Properties) -> Properties {
        let s = self.client.shared();
        let mut merged = s.defaults.clone();
        merged.extend(s.auto.clone());
        merged.extend(self.props.clone());
        merged.extend(props);
        merged
    }
    pub fn track(&self, event: &str, mut props: Properties, options: TrackOptions) {
        let Some((s, distinct_id)) = self.valid() else {
            return;
        };
        crate::validation::drop_reserved(&mut props, s.opts.logger.as_ref());
        if let Some(groups) = &options.groups {
            if groups.len() <= 5
                && groups
                    .iter()
                    .all(|(kind, id)| valid_group_type(kind) && valid_group_id(id))
            {
                props.insert("$groups".into(), json!(groups));
            } else {
                (s.opts.logger)("duckpanel: invalid groups option");
            }
        }
        let merged = self.merged_props(props);
        if let Err(w) = validate_track(event, &merged) {
            s.state.lock().unwrap().queue.record_drop();
            return (s.opts.logger)(w);
        }
        self.enqueue_event(distinct_id, event, merged, options)
    }
    pub fn group(&self, kind: &str, id: &str, props: Option<Properties>) {
        let Some((s, distinct_id)) = self.valid() else {
            return;
        };
        if !valid_group_type(kind) || !valid_group_id(id) {
            return (s.opts.logger)("duckpanel: invalid group type or id");
        }
        let Some(props) = props else { return };
        if let Err(w) = validate_event("$group_set", &props) {
            return (s.opts.logger)(w);
        }
        let merged = self.merged_props(Properties::from_iter([
            ("$group_type".into(), kind.into()),
            ("$group_id".into(), id.into()),
            ("$set".into(), props.into()),
        ]));
        if let Err(w) = validate_event("$group_set", &merged) {
            return (s.opts.logger)(w);
        }
        self.enqueue_event(distinct_id, "$group_set", merged, Default::default())
    }
    fn enqueue_event(
        &self,
        distinct_id: String,
        event: &str,
        merged: Properties,
        options: TrackOptions,
    ) {
        let s = self.client.shared();
        let time = options.time.unwrap_or_else(now);
        let ttl = if event.starts_with('$') {
            None
        } else {
            s.opts.lifetime(options.ttl.as_ref(), time)
        };
        let ttl_days = s
            .ttl
            .into_iter()
            .chain(ttl)
            .map(|t| t.event_days(time))
            .min();
        s.enqueue(
            Event {
                log_id: None,
                event: event.into(),
                distinct_id,
                time,
                props: merged,
                ttl_days,
            },
            None,
        )
    }
    fn update(&self, key: &str, p: Properties) {
        self.track(
            key,
            Properties::from_iter([(key.into(), p.into())]),
            Default::default(),
        )
    }
    pub fn set_user_properties(&self, p: Properties) {
        self.update("$set", p)
    }
    pub fn set_once(&self, p: Properties) {
        self.update("$set_once", p)
    }
    pub fn increment(&self, name: &str, by: Option<f64>) {
        let amount = match by {
            None => 1.into(),
            Some(n) if n.is_finite() => Value::from(n),
            _ => {
                if let Some((s, _)) = self.valid() {
                    (s.opts.logger)("duckpanel: increment needs a finite number, ignored");
                }
                return;
            }
        };
        self.update("$add", Properties::from_iter([(name.into(), amount)]))
    }
    #[track_caller]
    pub fn capture_error(&self, error: &dyn std::error::Error, context: Properties) {
        let Some((s, distinct_id)) = self.valid() else {
            return;
        };
        let loc = std::panic::Location::caller();
        let frame = StackFrame::new(
            None,
            Some(loc.file().into()),
            Some(loc.line()),
            loc.column().checked_sub(1),
            true,
        );
        if let Some(report) = errors::build_report(
            &s.opts,
            "Error",
            || error.to_string(),
            vec![frame],
            context,
            Default::default(),
            (true, false),
        ) {
            self.report(distinct_id, report, true);
        }
    }
    fn report(&self, distinct_id: String, (mut p, key): (Properties, String), handled: bool) {
        let s = self.client.shared();
        p.insert("$trail".into(), json!([]));
        p.insert("$handled".into(), handled.into());
        p.insert("$fatal".into(), (!handled && cfg!(panic = "abort")).into());
        p.insert("$repeats".into(), json!(u64::MAX));
        let mut props = self.merged_props(p.clone());
        if props.len() > 255 || errors::size(&props) > errors::MAX {
            // Preserve the report and automatic fields when optional properties do not fit.
            props = s.auto.clone();
            props.extend(p);
            errors::trim(&mut props);
            if props.len() > 255 || errors::size(&props) > errors::MAX {
                return (s.opts.logger)("duckpanel: error report too large; dropped");
            }
        }
        let time = now();
        s.enqueue(
            Event {
                log_id: None,
                event: "$error".into(),
                distinct_id,
                time,
                props,
                ttl_days: s.ttl.map(|t| t.event_days(time)),
            },
            Some(key),
        )
    }
}
const CLOSED: &str = "duckpanel: client shut down; call ignored";
const BAD_ID: &str = "duckpanel: distinct_id must be a nonempty string; call ignored";

impl Shared {
    fn can_capture_panic(&self) -> bool {
        // The worker may briefly hold state at startup. Bound retries because
        // the panicking thread itself might hold the lock.
        for attempt in 0..=20 {
            match self.state.try_lock() {
                Ok(st) => return !st.closing,
                Err(std::sync::TryLockError::WouldBlock) if attempt < 20 => {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return false,
            }
        }
        false
    }
    fn build(&self, state: &mut State) {
        state.queue.build(self.opts.flush_at, crate::SDK_NAME);
        state.deadline = None;
    }
    fn enqueue(&self, mut event: Event, key: Option<String>) {
        let mut st = self.state.lock().unwrap();
        if st.closing {
            drop(st);
            return (self.opts.logger)(CLOSED);
        }
        if let Some(key) = key {
            let Some(n) = st.limiter.admit(key, event.time) else {
                return;
            };
            event.props.insert("$repeats".into(), n.into());
        }
        st.queue.pending.push_back(event);
        st.queue.limit(self.opts.max_queued_events);
        st.deadline
            .get_or_insert_with(|| Instant::now() + self.opts.flush_interval);
        if st.queue.pending.len() >= self.opts.flush_at {
            self.build(&mut st);
        }
        self.changed.notify_all();
    }
    fn run(&self, transport: Transport) {
        let mut st = self.state.lock().unwrap();
        while !st.stopped {
            let now = Instant::now();
            if st.deadline.is_some_and(|t| t <= now) {
                self.build(&mut st);
            }
            if let Some(b) = st.queue.outbox.iter().find(|b| b.due <= now) {
                let body = b.body.clone();
                drop(st);
                let retry = transport.should_retry(&body.bytes);
                st = self.state.lock().unwrap();
                if !st.stopped {
                    st.queue.complete(&body, retry);
                    self.changed.notify_all();
                }
                continue;
            }
            let next = st
                .queue
                .outbox
                .iter()
                .map(|b| b.due)
                .chain(st.deadline)
                .min();
            st = match next {
                Some(t) => {
                    self.changed
                        .wait_timeout(st, t.saturating_duration_since(Instant::now()))
                        .unwrap()
                        .0
                }
                None => self.changed.wait(st).unwrap(),
            };
        }
    }
    fn flush(&self) -> bool {
        let mut st = self.state.lock().unwrap();
        if st.closing {
            drop(st);
            (self.opts.logger)(CLOSED);
            return false;
        }
        self.build(&mut st);
        let cutoff = Instant::now();
        self.changed.notify_all();
        let due = |s: &State| s.queue.outbox.iter().any(|b| b.due <= cutoff);
        let (st, _) = self
            .changed
            .wait_timeout_while(st, Duration::from_secs(5), |s| !s.stopped && due(s))
            .unwrap();
        !due(&st)
    }
    fn shutdown(&self, explicit: bool) -> ShutdownReport {
        let start = Instant::now();
        let mut st = self.state.lock().unwrap();
        if st.closing {
            let undelivered = st.queue.len();
            drop(st);
            if explicit {
                (self.opts.logger)(CLOSED);
            }
            return ShutdownReport { undelivered };
        }
        st.closing = true;
        if !self.timeout.is_zero() {
            self.build(&mut st);
        }
        self.changed.notify_all();
        let (mut st, _) = self
            .changed
            .wait_timeout_while(st, self.timeout.saturating_sub(start.elapsed()), |s| {
                !s.queue.outbox.is_empty()
            })
            .unwrap();
        st.stopped = true;
        self.changed.notify_all();
        let undelivered = st.queue.len();
        drop(st);
        if undelivered > 0 {
            (self.opts.logger)(&format!(
                "duckpanel: {undelivered} undelivered events at shutdown"
            ));
        }
        ShutdownReport { undelivered }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.0.shutdown(false);
    }
}

const SERVER_ID: &str = "$server";
fn install(handle: &Arc<Handle>) {
    static CLIENTS: Mutex<Vec<Weak<Handle>>> = Mutex::new(Vec::new());
    static ONCE: std::sync::Once = std::sync::Once::new();
    {
        let mut clients = CLIENTS.lock().unwrap();
        clients.retain(|c| c.strong_count() > 0);
        clients.push(Arc::downgrade(handle));
    }
    ONCE.call_once(|| {
        let _guard = errors::PANIC_HOOK_LOCK.lock().unwrap();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let clients = CLIENTS.try_lock().map(|c| c.clone()).unwrap_or_default();
            for client in clients
                .into_iter()
                .filter_map(|c| c.upgrade())
                .map(ServerClient)
            {
                let s = client.shared();
                if !s.can_capture_panic() {
                    continue;
                }
                let frames = info
                    .location()
                    .map(|loc| {
                        StackFrame::new(
                            None,
                            Some(loc.file().into()),
                            Some(loc.line()),
                            loc.column().checked_sub(1),
                            true,
                        )
                    })
                    .into_iter()
                    .collect();
                let message = || {
                    info.payload()
                        .downcast_ref::<&str>()
                        .copied()
                        .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                        .unwrap_or("panic")
                        .to_owned()
                };
                if let Some(report) = errors::build_report(
                    &s.opts,
                    "Panic",
                    message,
                    frames,
                    Properties::new(),
                    Default::default(),
                    // Fatal only when the build aborts; with unwind the panic may be caught.
                    (false, cfg!(panic = "abort")),
                ) {
                    client
                        .request(SERVER_ID)
                        .report(SERVER_ID.into(), report, false);
                    client.flush();
                }
            }
            previous(info);
        }));
    });
}
#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
