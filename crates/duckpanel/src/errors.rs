use super::*;
use serde_json::json;
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
};

#[derive(Default)]
struct Window {
    admitted: Vec<i64>,
    repeats: u64,
    seen: u64,
}

#[derive(Default)]
pub(super) struct Limiter {
    keys: HashMap<String, Window>,
    sequence: u64,
}

impl Limiter {
    pub(super) fn admit(&mut self, key: String, time: i64) -> Option<u64> {
        let active = |t: &i64| time.saturating_sub(*t) < 60_000;
        if self.keys.len() >= 1000 && !self.keys.contains_key(&key) {
            self.keys
                .retain(|_, w| w.admitted.last().is_some_and(active));
            if self.keys.len() >= 1000 {
                if let Some(old) = self
                    .keys
                    .iter()
                    .min_by_key(|(_, w)| w.seen)
                    .map(|(k, _)| k.clone())
                {
                    self.keys.remove(&old);
                }
            }
        }
        let w = self.keys.entry(key).or_default();
        self.sequence = self.sequence.wrapping_add(1);
        w.seen = self.sequence;
        w.admitted.retain(active);
        if w.admitted.len() >= 5 {
            w.repeats = w.repeats.saturating_add(1);
            return None;
        }
        w.admitted.push(time);
        Some(std::mem::take(&mut w.repeats))
    }
}

pub(super) fn size(v: &impl serde::Serialize) -> usize {
    serde_json::to_vec(v).map_or(usize::MAX, |b| b.len())
}
pub(super) fn cut(s: &mut String, mut limit: usize) {
    if s.len() > limit {
        while !s.is_char_boundary(limit) {
            limit -= 1;
        }
        s.truncate(limit);
    }
}
pub(super) fn fit_crumb(c: &mut Value) {
    if size(c) <= 2048 {
        return;
    }
    if let Some(obj) = c.as_object_mut() {
        obj.remove("data");
    }
    while size(c) > 2048 {
        let Some(Value::String(s)) = c.get_mut("message") else {
            break;
        };
        if s.is_empty() {
            break;
        }
        cut(s, s.len() * 9 / 10);
    }
}

pub(super) const MAX: usize = 65536;
pub(super) fn trim(p: &mut Properties) {
    let mut bytes = size(p);
    for field in ["$trail", "$frames"] {
        if let Some(Value::Array(list)) = p.get_mut(field) {
            while bytes > MAX && !list.is_empty() {
                let index = if field == "$trail" { 0 } else { list.len() - 1 };
                bytes -= size(&list.remove(index)) + usize::from(!list.is_empty());
            }
        }
    }
    if bytes > MAX {
        p.remove("$context");
    }
}

// A report about an earlier run may lack `$environment` (`required` false).
fn normalize(p: &mut Properties, required: bool) -> Option<String> {
    for field in [
        "$error_type",
        "$error_message",
        "$release",
        "$environment",
        "$debug_id",
        "$update_id",
    ] {
        if let Some(Value::String(s)) = p.get_mut(field) {
            cut(
                s,
                if field == "$error_message" {
                    8192
                } else {
                    1024
                },
            );
        }
    }
    let frames = p.get_mut("$frames")?.as_array_mut()?;
    frames.truncate(100);
    for frame in frames.iter_mut() {
        for value in frame.as_object_mut()?.values_mut() {
            if let Value::String(s) = value {
                cut(s, 1024);
            }
        }
    }
    let top = frames
        .iter()
        .find(|f| f["in_app"] == true)
        .unwrap_or(&Value::Null);
    let location = json!([top["function"], top["file"], top["line"]]);
    let trail = p.get_mut("$trail")?.as_array_mut()?;
    trail.drain(..trail.len().saturating_sub(100));
    for crumb in trail {
        fit_crumb(crumb);
        if size(crumb) > 2048 {
            return None;
        }
    }
    let kind = p.get("$error_type")?.as_str()?;
    let message = p.get("$error_message")?.as_str()?;
    if !p.get("$environment").map_or(!required, Value::is_string) {
        return None;
    }
    if p.get("$context").is_some_and(|c| !c.is_object()) {
        return None;
    }
    Some(json!([kind, message, location]).to_string())
}

thread_local! {static CAPTURING:std::cell::Cell<bool>=const {std::cell::Cell::new(false)};}

/// A source location with a 1-based line and a 0-based column. Frames without a function or file are ignored.
#[derive(Debug, Clone, serde::Serialize)]
#[non_exhaustive]
pub struct StackFrame {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    pub in_app: bool,
}
impl StackFrame {
    pub fn new(
        function: Option<String>,
        file: Option<String>,
        line: Option<u32>,
        column: Option<u32>,
        in_app: bool,
    ) -> Self {
        Self {
            function,
            file,
            line,
            column,
            in_app,
        }
    }
}
impl Client {
    /// Reports a handled error. The capture_errors option only controls automatic hooks.
    /// Rust's erased Error exposes neither a concrete type name nor structured frames.
    pub fn capture_error(&self, error: &dyn std::error::Error, context: Properties) {
        self.report_error(
            "Error",
            || {
                let mut message = error.to_string();
                if let Some(source) = error.source() {
                    message.push_str(&format!(" (cause: {source})"));
                }
                message
            },
            Vec::new(),
            context,
            true,
        );
    }

    /// Reports a handled error with caller-supplied frames, most recent first.
    pub fn capture_error_with(
        &self,
        name: &str,
        message: &str,
        frames: Vec<StackFrame>,
        context: Properties,
    ) {
        self.report_error(name, || message.to_owned(), frames, context, true);
    }

    /// Report an unhandled, non-fatal exception from an integration.
    #[doc(hidden)]
    pub fn capture_unhandled_with(
        &self,
        name: &str,
        message: &str,
        frames: Vec<StackFrame>,
        context: Properties,
    ) {
        self.report_error(name, || message.to_owned(), frames, context, false);
    }

    // Delay user formatting until inside the recursion and unwind guards.
    fn report_error(
        &self,
        name: &str,
        format_message: impl FnOnce() -> String,
        frames: Vec<StackFrame>,
        context: Properties,
        handled: bool,
    ) {
        let shared = self.shared();
        let opts = &shared.options;
        let (trail, screen, epoch) = {
            let state = shared.state.lock().unwrap();
            if state.opted_out {
                return;
            }
            let screen = shared
                .perf
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .screen
                .clone();
            (state.trail.clone(), screen, state.trail_epoch)
        };
        let Some((mut p, key)) = build_report(
            opts,
            name,
            format_message,
            frames,
            context,
            (trail, screen),
            (handled, false),
        ) else {
            return;
        };
        let state = shared.state.lock().unwrap();
        if state.opted_out || state.trail_epoch != epoch {
            return;
        }
        let time = now();
        let Some(repeats) = shared.journal.lock().unwrap().limiter.admit(key, time) else {
            return;
        };
        p.insert("$repeats".into(), json!(repeats));
        p.insert("$handled".into(), handled.into());
        p.insert("$fatal".into(), false.into());
        let mut state = state;
        let mut log = None;
        if let Some(info) = shared.log_info(&p) {
            drop(state);
            log = shared.compress_log(info);
            state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.opted_out || state.trail_epoch != epoch {
                return;
            }
        }
        state.session.touch(time);
        let mut base = shared.auto.clone();
        base.insert("$session_id".into(), state.session.id.clone().into());
        base.extend(p);
        base.remove("$groups");
        state.queue.add_groups(&mut base);
        base.remove("$session_start");
        state.session.add_mark(&mut base);
        let mut p = base;
        trim(&mut p);
        if size(&p) > MAX || p.len() > 255 {
            drop(state);
            (opts.logger)("duckpanel: error report too large; dropped");
            return;
        }
        let mut merged = state.queue.registered.clone();
        merged.extend(p.clone());
        if merged.len() <= 255 && size(&merged) <= MAX {
            p = merged;
        }

        let Ok(props) = shared.queue_with_log(p, log, Ok) else {
            return;
        };
        let event = Event {
            event: "$error".into(),
            time,
            props,
            distinct_id: state.queue.distinct_id.clone(),
            ttl_days: shared.ttl.map(|t| t.event_days(time)),
            log_id: None,
        };

        if opts.attach_screenshot {
            // Screenshot review can re-enter the client before the request is parked.
            state.session.set_mark_for(&event, true);
            let attachment_epoch = shared.log_epoch.load(Ordering::Acquire);
            drop(state);
            let candidate = shared.picture_source(&event.props);
            state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.opted_out || shared.log_epoch.load(Ordering::Acquire) != attachment_epoch {
                state.session.set_mark_for(&event, false);
                return;
            }
            if let Some((source, ms)) =
                candidate.filter(|(_, ms)| shared.picture_allowed(&state, *ms))
            {
                let id = shared.wait_for_picture(&mut state, event, ms);
                shared.changed.notify_all();
                drop(state);
                self.request_picture(source, id);
                return;
            }
        }
        self.update(state, Snapshot::Coalesce, |s| {
            shared.enqueue_error(s, event);
            Ok(())
        });
    }
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;

pub(super) fn network_name(callback: impl FnOnce() -> Option<String>) -> Option<String> {
    guarded(callback).flatten()
}
pub(super) fn guarded<T>(callback: impl FnOnce() -> T) -> Option<T> {
    CAPTURING
        .try_with(|flag| {
            let previous = flag.replace(true);
            let result = catch_unwind(AssertUnwindSafe(callback));
            flag.set(previous);
            result.ok()
        })
        .ok()
        .flatten()
}

// Device and server hooks must each chain the hook installed by the other.
pub(super) static PANIC_HOOK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) fn install(shared: &Arc<Shared>) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let weak = Arc::downgrade(shared);
        let _guard = PANIC_HOOK_LOCK.lock().unwrap();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // A panic that cannot unwind aborts right after this hook: the
            // native handler must not report that SIGABRT as a second crash.
            #[cfg(duckpanel_native)]
            crate::native::note_panic();
            if CAPTURING
                .try_with(|flag| !flag.replace(true))
                .unwrap_or(false)
            {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    if let Some(shared) = weak.upgrade() {
                        capture_panic(&shared, info);
                    }
                }));
                let _ = CAPTURING.try_with(|flag| flag.set(false));
            }
            previous(info);
            #[cfg(duckpanel_native)]
            crate::native::note_panic();
        }));
    });
}

fn panic_frames(info: &std::panic::PanicHookInfo<'_>) -> Vec<Value> {
    let Some(site) = info.location() else {
        return vec![];
    };
    // A panic originating in the SDK has no reliable application site.
    let source = std::path::Path::new(site.file());
    if source.parent() == std::path::Path::new(file!()).parent()
        && !(cfg!(test) && site.file().ends_with("_tests.rs"))
    {
        return vec![];
    }
    let trace = std::backtrace::Backtrace::force_capture().to_string();
    parse_frames(&trace, site.file(), site.line(), site.column())
}

pub(super) fn parse_frames(
    trace: &str,
    site_file: &str,
    site_line: u32,
    site_column: u32,
) -> Vec<Value> {
    let mut frames = Vec::new();
    let mut function = "";
    for line in trace.lines().map(str::trim) {
        if let Some(path) = line.strip_prefix("at ") {
            let Some((prefix, last)) = path.rsplit_once(':') else {
                continue;
            };
            let Ok(number) = last.parse::<u32>() else {
                continue;
            };
            let (file, line, column) = match prefix
                .rsplit_once(':')
                .and_then(|(file, row)| row.parse::<u32>().ok().map(|line| (file, line)))
            {
                Some((file, line)) => (file, line, number.checked_sub(1)),
                None => (prefix, number, None),
            };
            if frames.is_empty() && (!file.ends_with(site_file) || line != site_line) {
                continue;
            }
            let in_app = !file.contains("/rustc/") && !file.contains("/.cargo/");
            frames.push(json!(StackFrame::new(
                Some(function.into()),
                Some(file.into()),
                Some(line),
                column,
                in_app
            )));
            if frames.len() == 100 {
                break;
            }
        } else if let Some((_, name)) = line.split_once(": ") {
            function = name;
        }
    }
    if frames.is_empty() {
        frames.push(json!(StackFrame::new(
            Some(String::new()),
            Some(site_file.into()),
            Some(site_line),
            site_column.checked_sub(1),
            true
        )));
    }
    frames
}

fn capture_panic(shared: &Shared, info: &std::panic::PanicHookInfo<'_>) -> Option<()> {
    let store = shared.store.as_ref()?;
    let opts = &shared.options;
    let frames = panic_frames(info);
    let distinct_id = shared.journal.try_lock().ok()?.identity.clone()?;
    let mut props = Properties::new();
    let mut registered = Properties::new();
    let mut trail = std::collections::VecDeque::new();
    if let Ok(state) = shared.state.try_lock() {
        if state.opted_out {
            return None;
        }
        props = shared.auto.clone();
        state.queue.add_groups(&mut props);
        props.insert("$session_id".into(), json!(state.session.id));
        trail = state.trail.clone();
        registered = state.queue.registered.clone();
    }
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
        .unwrap_or("panic");
    let Value::Object(mut p) = json!({
        "$mechanism":"exception","$error_type":"panic","$error_message":message,"$handled":false,"$fatal":true,
        "$frames":frames,"$trail":trail,"$repeats":0,
        "$environment":opts.environment.as_deref().unwrap_or("production")
    }) else {
        return None;
    };
    if let Some(r) = opts.release.as_ref().filter(|s| !s.is_empty()) {
        p.insert("$release".into(), json!(r));
    }
    if let Some(screen) = shared
        .perf
        .try_lock()
        .ok()
        .and_then(|perf| perf.screen.clone())
    {
        p.insert("$screen_name".into(), Value::String(screen));
    }
    normalize(&mut p, true)?;
    trim(&mut p);
    if let Some(hook) = opts.before_send.clone() {
        // A nested panic on the panicking thread aborts before catch_unwind.
        // Join synchronously so edits and vetoes precede admission and storage.
        p = thread::Builder::new()
            .spawn(move || {
                CAPTURING.with(|flag| flag.set(true));
                catch_unwind(AssertUnwindSafe(|| hook(p))).ok().flatten()
            })
            .ok()?
            .join()
            .ok()??;
    }
    let key = normalize(&mut p, true)?;
    let time = now();
    let mut journal = shared.journal.try_lock().ok()?;
    if journal.identity.as_ref() != Some(&distinct_id) {
        return None;
    }
    let repeats = journal.limiter.admit(key, time)?;
    p.insert("$repeats".into(), json!(repeats));
    p.insert("$handled".into(), false.into());
    p.insert("$fatal".into(), true.into());
    // Keep before_send from overriding the groups captured with the panic.
    p.remove("$groups");
    props.extend(p);
    props.remove("$session_start");
    trim(&mut props);
    if size(&props) > MAX || props.len() > 255 {
        return None;
    }
    registered.extend(props.clone());
    if registered.len() <= 255 && size(&registered) <= MAX {
        props = registered
    }
    let epoch = shared.log_epoch.load(Ordering::Acquire);
    let log_id = journal.log_ids.pop();
    let event = Event {
        log_id: log_id.clone(),
        event: "$error".into(),
        time,
        distinct_id,
        props,
        ttl_days: shared.ttl.map(|t| t.event_days(time)),
    };
    store.append(shared.next_seq(), &event).ok()?;
    let _ = std::fs::remove_file(store.sidecar("hang"));
    journal.fatal.push_back(event);
    if journal.fatal.len() > opts.max_queued_events {
        journal.fatal.pop_front();
    }
    let log_props = log_id.and_then(|id| Some((id, journal.fatal.back()?.props.clone())));
    drop(journal);
    if let Some((id, props)) = log_props {
        shared.save_panic_log(store, &id, &props, epoch);
    }
    Some(())
}

pub(super) fn build_report(
    opts: &Options,
    name: &str,
    format_message: impl FnOnce() -> String,
    frames: Vec<StackFrame>,
    context: Properties,
    (trail, screen): (std::collections::VecDeque<Value>, Option<String>),
    (handled, fatal): (bool, bool),
) -> Option<(Properties, String)> {
    if CAPTURING.with(|v| v.replace(true)) {
        return None;
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut message = format_message();
        let frames: Vec<_> = frames
            .into_iter()
            .filter(|f| f.function.is_some() || f.file.is_some())
            .take(100)
            .collect();
        cut(&mut message, 8192);
        let Value::Object(mut p) = json!({
            "$mechanism":"exception","$error_type":name,"$error_message":message,"$handled":handled,"$fatal":fatal,
            "$frames":frames,"$trail":trail,"$repeats":0,
            "$environment":opts.environment.as_deref().unwrap_or("production")
        }) else {
            return None;
        };
        if let Some(r) = opts.release.as_ref().filter(|s| !s.is_empty()) {
            p.insert("$release".into(), json!(r));
        }
        if let Some(screen) = screen {
            p.insert("$screen_name".into(), Value::String(screen));
        }
        if !context.is_empty() {
            p.insert("$context".into(), Value::Object(context));
        }
        normalize(&mut p, true)?;
        trim(&mut p);
        match &opts.before_send {
            Some(hook) => hook(p),
            None => Some(p),
        }
    }));
    CAPTURING.with(|v| v.set(false));
    let mut p = match result {
        Ok(Some(p)) => p,
        Ok(None) => return None,
        Err(_) => {
            (opts.logger)("duckpanel: error formatting or before_send failed; report dropped");
            return None;
        }
    };
    let Some(key) = normalize(&mut p, true) else {
        (opts.logger)("duckpanel: invalid error report; dropped");
        return None;
    };
    Some((p, key))
}

#[cfg(duckpanel_native)]
#[path = "recovery.rs"]
mod recovery;
