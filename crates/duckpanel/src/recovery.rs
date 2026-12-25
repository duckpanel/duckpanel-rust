use super::*;
use crate::{
    native::{self, ModuleInfo, NativeStack},
    stack,
};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
};

// What the handler copies into a crash record: the newest whole crumbs that
// fit in the buffer; a crumb keeps its data only if it is at most 512 bytes.
fn context(mut p: Properties, trail: &std::collections::VecDeque<Value>) -> Vec<u8> {
    p.insert("$trail".into(), json!([]));
    let mut bytes = size(&p);
    if bytes > native::LIMIT {
        return vec![];
    }
    let mut crumbs = Vec::new();
    for c in trail.iter().rev() {
        let mut c = c.clone();
        if size(&c) > 512 {
            if let Some(obj) = c.as_object_mut() {
                obj.remove("data");
            }
        }
        bytes += size(&c) + usize::from(!crumbs.is_empty());
        if bytes > native::LIMIT {
            break;
        }
        crumbs.push(c)
    }
    crumbs.reverse();
    p.insert("$trail".into(), Value::Array(crumbs));
    serde_json::to_vec(&p).unwrap_or_default()
}

impl Shared {
    fn native_context(&self, s: &State) -> Vec<u8> {
        let mut p = Properties::from_iter([("$session_id".into(), json!(s.session.id))]);
        s.queue.add_groups(&mut p);
        if let Some(name) = &self.perf.lock().unwrap_or_else(|e| e.into_inner()).screen {
            p.insert("$screen_name".into(), json!(name));
        }
        if let Some(v) = self.auto.get("$app_version") {
            p.insert("$app_version".into(), v.clone());
        }
        if let Some(v) = self.options.release.as_deref().filter(|v| !v.is_empty()) {
            p.insert("$release".into(), json!(v));
        }
        p.insert(
            "$environment".into(),
            json!(self.options.environment.as_deref().unwrap_or("production")),
        );
        context(p, &s.trail)
    }
    pub(in crate::client) fn publish_native(&self, s: &State) {
        if s.native.is_some() {
            native::publish(&self.native_context(s))
        }
    }
    pub(in crate::client) fn stop_native(&self, s: &mut State, erase: bool) {
        let owned = s.native.take().is_some();
        if let Some(store) = &self.store {
            let path = store.sidecar("native");
            if erase || (owned && path.metadata().is_ok_and(|m| m.len() == 0)) {
                let _ = fs::remove_file(path);
            }
            if erase {
                let _ = fs::remove_file(store.sidecar("hang"));
            }
        }
        if erase {
            s.hang = None;
        }
    }
    fn start_native(&self, s: &mut State) -> Result<(), &'static str> {
        if !s.opted_out && self.options.native_crashes == Some(true) {
            let store = self
                .store
                .as_ref()
                .ok_or("duckpanel: cannot open the native crash record; not installed")?;
            s.native = Some(native::install(
                &store.sidecar("native"),
                &self.native_context(s),
            )?);
        }
        Ok(())
    }
    /// Opt-out, opt-in and reset: delete both files, then install again if
    /// allowed (`any`) or if this client owned the handler.
    pub(in crate::client) fn restart_native(
        &self,
        s: &mut State,
        any: bool,
    ) -> Result<(), &'static str> {
        let owned = s.native.is_some();
        self.stop_native(s, true);
        if any || owned {
            return self.start_native(s);
        }
        Ok(())
    }
    /// The previous run's crash record becomes one report; then this run
    /// installs the handler if asked to. Runs after the journal is loaded.
    pub(in crate::client) fn recover_native(&self) {
        let mut s = self.state.lock().unwrap();
        if let Some(store) = &self.store {
            let path = store.sidecar("native");
            let crash = (!s.opted_out)
                .then(|| read_file(&path, 32769))
                .flatten()
                .and_then(|bytes| parse(&bytes));
            let crashed = crash.is_some();
            if let Some((time, p)) = crash {
                drop(s);
                let report = self
                    .native_report(time, p, "signal", true)
                    .map(|(_, event)| event);
                s = self.state.lock().unwrap();
                if let Some(event) = report.filter(|_| !s.opted_out) {
                    self.enqueue_error(&mut s, event);
                    if s.snapshot_deadline.is_none() {
                        self.save(&mut s);
                    }
                }
            }
            // One death, one report: a crash wins over a saved hang. A hang
            // seen under a debugger may be a break: never sent.
            let hang_path = store.sidecar("hang");
            let hang = (!crashed && !s.opted_out && !native::debugger_attached())
                .then(|| read_file(&hang_path, 1 << 20))
                .flatten()
                .and_then(|bytes| parse_hang(&bytes));
            if let Some((time, p)) = hang {
                drop(s);
                let report = self
                    .native_report(time, p, "hang", true)
                    .map(|(_, event)| event);
                s = self.state.lock().unwrap();
                if let Some(event) = report.filter(|_| !s.opted_out) {
                    self.enqueue_error(&mut s, event);
                    if s.snapshot_deadline.is_none() {
                        self.save(&mut s);
                    }
                }
            }
            let _ = fs::remove_file(hang_path);
            let _ = fs::remove_file(path);
        }
        let result = self.start_native(&mut s);
        drop(s);
        if let Err(msg) = result {
            (self.options.logger)(msg)
        }
    }
    /// Native frames through the unhandled path: before_send, the rate
    /// limiter, the size limits and the `$modules` caps. No attachments.
    /// `p` brings its run's release, environment, app version and session;
    /// none is added.
    /// Keep the session locked until a live hang is queued so another event
    /// cannot claim the same mark between validation and enqueue.
    pub(in crate::client) fn native_report(
        &self,
        time: i64,
        mut p: Properties,
        mechanism: &str,
        fatal: bool,
    ) -> Option<(std::sync::MutexGuard<'_, State>, Event)> {
        let o = &self.options;
        // A record saved by an older version has no environment: left out.
        let required = p.contains_key("$environment");
        normalize(&mut p, required)?;
        trim(&mut p);
        if let Some(hook) = &o.before_send {
            match guarded(|| hook(p)) {
                Some(edited) => p = edited?,
                None => {
                    (o.logger)("duckpanel: error formatting or before_send failed; report dropped");
                    return None;
                }
            }
        }
        let key = normalize(&mut p, required)?;
        let repeats = self.journal.lock().ok()?.limiter.admit(key, now())?;
        p.insert("$repeats".into(), json!(repeats));
        p.insert("$fatal".into(), json!(fatal));
        p.insert("$handled".into(), json!(false));
        p.insert("$mechanism".into(), json!(mechanism));
        let s = self.state.lock().ok()?;
        // Release, environment, app version and session come only from `p`:
        // a report about an earlier run carries that run's or none (C-ERR-6).
        let mut props = self.auto.clone();
        props.remove("$app_version");
        props.extend(p);
        props.remove("$session_start");
        if !fatal {
            s.session.add_mark(&mut props);
        }
        trim(&mut props);
        compact(&mut props);
        if size(&props) > MAX || props.len() > 255 {
            return None;
        }
        let mut merged = s.queue.registered.clone();
        merged.extend(props.clone());
        if size(&merged) <= MAX && merged.len() <= 255 {
            props = merged
        }
        let event = Event {
            event: "$error".into(),
            time,
            props,
            distinct_id: s.queue.distinct_id.clone(),
            ttl_days: self.ttl.map(|t| t.event_days(time)),
            log_id: None,
        };
        Some((s, event))
    }
}

impl Shared {
    pub(in crate::client) fn hang_errors_on(&self) -> bool {
        let o = &self.options;
        !o.hang_error.is_zero()
            && o.performance.hangs
            && o.capture_errors
            // Before the sampler: a debugged process installs no handler.
            && !native::debugger_attached()
            && native::sampler_ready(|m| (o.logger)(m))
    }
    /// Holds the hang's report and saves it as the fatal report the next
    /// launch sends if this run dies during the hang. A stack sampled at
    /// `epoch` is dropped if a hang has ended since.
    pub(in crate::client) fn hang_stack(&self, stack: NativeStack, epoch: u64) {
        if !self.hang_errors_on() {
            return;
        }
        native::start();
        let (frames, modules) = stack::build(stack.addresses());
        let mut s = self.state.lock().unwrap();
        // `record_hang` bumps the epoch before `take_hang` takes this lock,
        // so a hang that ended before this point is seen here, and one that
        // ends after it takes what is saved below.
        if s.opted_out || self.hang_epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        let message = format!(
            "Main thread blocked for at least {} ms",
            self.options.hang_error.as_millis()
        );
        let Value::Object(mut p) = json!({
            "$error_type":"Hang","$error_message":message,"$mechanism":"hang","$handled":false,
            "$fatal":true,"$frames":frames,"$modules":modules,"$trail":s.trail,
            "$session_id":s.session.id,"$repeats":0
        }) else {
            return;
        };
        s.queue.add_groups(&mut p);
        if let Some(name) = &self.perf.lock().unwrap_or_else(|e| e.into_inner()).screen {
            p.insert("$screen_name".into(), json!(name));
        }
        if let Some(v) = self.auto.get("$app_version") {
            p.insert("$app_version".into(), v.clone());
        }
        if let Some(r) = self.options.release.as_ref().filter(|r| !r.is_empty()) {
            p.insert("$release".into(), json!(r));
        }
        p.insert(
            "$environment".into(),
            json!(self.options.environment.as_deref().unwrap_or("production")),
        );
        let time = now();
        if let Some(store) = &self.store {
            let temp = store.sidecar("hang-temp");
            let body = json!({"v":1,"time":time,"props":p}).to_string();
            let write = || {
                fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&temp)?
                    .write_all(body.as_bytes())
            };
            if write()
                .and_then(|_| fs::rename(&temp, store.sidecar("hang")))
                .is_err()
            {
                let _ = fs::remove_file(temp);
            }
        }
        s.hang = Some((time, p));
    }
    /// Takes the held hang, if any, and deletes its saved file.
    pub(in crate::client) fn take_hang(&self) -> Option<(i64, Properties)> {
        let mut s = self.state.lock().unwrap();
        let held = s.hang.take();
        // Under the lock, so the next hang's file is never the one deleted.
        if let Some(store) = held.as_ref().and(self.store.as_ref()) {
            let _ = fs::remove_file(store.sidecar("hang"));
        }
        drop(s);
        held
    }
}
// A saved hang: `{"v":1,"time":<ms>,"props":{...}}` with the fields a Hang
// report needs; anything else is discarded.
fn parse_hang(bytes: &[u8]) -> Option<(i64, Properties)> {
    let mut v: Value = serde_json::from_slice(bytes).ok()?;
    if v["v"] != json!(1) {
        return None;
    }
    let time = v["time"].as_i64()?;
    let Value::Object(p) = v.get_mut("props")?.take() else {
        return None;
    };
    let valid = p.get("$error_type")? == "Hang"
        && p.get("$error_message")?.is_string()
        && p.get("$frames")?.is_array()
        && p.get("$modules")?.is_array()
        && p.get("$trail")?.is_array();
    valid.then_some((time, p))
}

fn compact(p: &mut Properties) {
    let old = p.remove("$modules").unwrap_or_default();
    let mut used = Vec::new();
    let mut modules = Vec::new();
    let mut bytes = 2;
    if let Some(Value::Array(frames)) = p.get_mut("$frames") {
        frames.retain_mut(|f| {
            let Some(i) = f["module"].as_u64().and_then(|v| usize::try_from(v).ok()) else {
                return false;
            };
            let Some(m) = old.get(i).filter(|m| m.is_object()) else {
                return false;
            };
            let index = if let Some(j) = used.iter().position(|n| *n == i) {
                j
            } else {
                let len = size(m);
                let next = bytes + len + usize::from(!used.is_empty());
                if len > 512 || next > 16384 || used.len() == 50 {
                    return false;
                }
                bytes = next;
                used.push(i);
                modules.push(m.clone());
                used.len() - 1
            };
            f["module"] = json!(index);
            true
        });
    }
    p.insert("$modules".into(), Value::Array(modules));
}
fn read_file(path: &std::path::Path, limit: u64) -> Option<Vec<u8>> {
    // Never follow a link or wait on a FIFO planted at the path.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}
fn num(s: &str) -> Option<u64> {
    u64::from_str_radix(s, 16).ok()
}
fn decode(s: &str, max: usize) -> Option<Vec<u8>> {
    if s.len() > max * 2 || s.len() % 2 != 0 {
        return None;
    }
    s.as_bytes()
        .chunks_exact(2)
        .map(|b| u8::from_str_radix(std::str::from_utf8(b).ok()?, 16).ok())
        .collect()
}
// F and M lines; every frame must name a module listed so far.
fn read_lines<'a>(
    lines: impl Iterator<Item = &'a str>,
    frames: &mut Vec<(u64, usize)>,
    modules: &mut HashMap<usize, ModuleInfo>,
) -> Option<()> {
    for line in lines {
        let (tag, rest) = line.split_at_checked(1)?;
        let mut fields = rest.split_ascii_whitespace();
        let a = num(fields.next()?)?;
        let b = num(fields.next()?)?;
        match tag {
            "F" if frames.len() < 100 && b < 1024 => frames.push((a, b as usize)),
            "M" if modules.len() < 50 && a < 1024 => {
                let app = num(fields.next()?)?;
                let arch = match num(fields.next()?)? {
                    1 => "arm64",
                    0 => "x86_64",
                    _ => return None,
                };
                let (name, id) = fields.next()?.split_once(':')?;
                let mut name = String::from_utf8_lossy(&decode(name, 63)?).into_owned();
                if name.contains(['/', '\\', '\0']) || app > 1 {
                    return None;
                }
                while name.len() > 63 {
                    name.pop();
                }
                let id = decode(id, 32)?;
                if cfg!(target_os = "macos") && !id.is_empty() && id.len() != 16 {
                    return None;
                }
                if modules
                    .insert(
                        a as usize,
                        ModuleInfo {
                            name,
                            debug_id: native::format_id(&id, cfg!(target_os = "macos")),
                            arch,
                            in_app: app != 0,
                            base: b,
                        },
                    )
                    .is_some()
                {
                    return None;
                }
            }
            _ => return None,
        }
        if fields.next().is_some() {
            return None;
        }
    }
    for (addr, i) in frames.iter() {
        if *addr < modules.get(i)?.base {
            return None;
        }
    }
    Some(())
}
fn parse(bytes: &[u8]) -> Option<(i64, Properties)> {
    if bytes.len() > 32768 {
        return None;
    }
    // The first write must be whole; the second is used only if it is too.
    let (first, second) = std::str::from_utf8(bytes)
        .ok()?
        .strip_prefix(native::MAGIC)?
        .split_once("\n.\n")?;
    let mut lines = first.split('\n');
    let mut header = lines.next()?.split_ascii_whitespace();
    let (kind, message) = match i32::try_from(num(header.next()?)?).ok()? {
        libc::SIGSEGV => ("SIGSEGV", "Invalid memory access"),
        libc::SIGBUS => ("SIGBUS", "Bus error"),
        libc::SIGILL => ("SIGILL", "Illegal instruction"),
        libc::SIGFPE => ("SIGFPE", "Arithmetic exception"),
        libc::SIGABRT => ("SIGABRT", "Abort"),
        libc::SIGTRAP => ("SIGTRAP", "Trace or breakpoint trap"),
        libc::SIGSYS => ("SIGSYS", "Bad system call"),
        _ => return None,
    };
    num(header.next()?)?;
    num(header.next()?)?;
    let time = i64::try_from(num(header.next()?)?).ok()?;
    let message = match num(header.next()?)? {
        0 => message,
        1 => "Stack overflow",
        _ => return None,
    };
    if header.next().is_some() {
        return None;
    }
    let context: Value = serde_json::from_str(lines.next()?).unwrap_or_default();
    let mut frames = Vec::new();
    let mut modules = HashMap::new();
    read_lines(lines, &mut frames, &mut modules)?;
    if let Some(rest) = second.strip_suffix(".\n") {
        let (mut more, mut known) = (frames.clone(), modules.clone());
        if read_lines(rest.split_terminator('\n'), &mut more, &mut known).is_some() {
            (frames, modules) = (more, known);
        }
    }
    native::start();
    let addresses: Vec<_> = frames.iter().map(|f| f.0).collect();
    let (frames, modules) = stack::build_resolved(
        &addresses,
        |addr| {
            let slot = frames.iter().find(|f| f.0 == addr)?.1;
            Some((slot, modules.get(&slot)?.clone()))
        },
        |addr, m| {
            let id = m.debug_id.as_ref()?;
            let loaded = (0..1024)
                .filter_map(native::module)
                .find(|n| n.debug_id.as_ref() == Some(id))?;
            let current = loaded.base.checked_add(addr.checked_sub(m.base)?)?;
            if native::module(native::find(current)?)?.base != loaded.base {
                return None;
            }
            native::function_name(current)
        },
    );
    let Value::Object(mut p) = json!({"$error_type":kind,"$error_message":message,"$mechanism":"signal","$fatal":true,"$handled":false,"$trail":[],"$frames":frames,"$modules":modules,"$repeats":0})
    else {
        return None;
    };
    for key in [
        "$session_id",
        "$app_version",
        "$release",
        "$environment",
        "$screen_name",
    ] {
        if context[key].is_string() {
            p.insert(key.into(), context[key].clone());
        }
    }
    if context["$groups"].is_object() {
        p.insert("$groups".into(), context["$groups"].clone());
    }
    if context["$trail"]
        .as_array()
        .is_some_and(|a| a.iter().all(Value::is_object))
    {
        p.insert("$trail".into(), context["$trail"].clone());
    }
    Some((time, p))
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
