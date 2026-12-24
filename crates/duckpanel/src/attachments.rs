use super::*;
use serde_json::json;
use std::{collections::HashMap, fs, io::Read};
use std::{
    io::{self, Write},
    sync::OnceLock,
};

const MAX_LINES: usize = 500;
const LINE_BYTES: usize = 2048;
pub(super) const MAX_HELD: usize = 10;
const MAX_BYTES: usize = 5 * 1024 * 1024;

/// Exception reports eligible for attachments.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum AttachOn {
    /// Unhandled or fatal exceptions.
    #[default]
    Unhandled,
    /// Include handled exceptions.
    All,
}

/// The content offered for review.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AttachmentKind {
    /// A screen image.
    Screenshot,
    /// Recent application output.
    Log,
}

/// Attachment and report details passed to the review callback.
pub struct AttachmentInfo {
    /// Content being considered.
    pub kind: AttachmentKind,
    /// Screen recorded on the report.
    pub screen_name: Option<String>,
    /// Final reported error type.
    pub error_type: String,
    /// Whether the application handled the error.
    pub handled: bool,
    /// Whether the error was fatal.
    pub fatal: bool,
    /// Editable log lines. Set to None to discard the log.
    pub lines: Option<Vec<String>>,
}
/// Return true to retain the attachment.
pub type BeforeAttachment = Arc<dyn Fn(&mut AttachmentInfo) -> bool + Send + Sync>;

/// A cloneable application log sink. Each line ends a record.
/// An unfinished line is recorded on flush or when the writer is dropped.
#[derive(Default)]
pub struct LogWriter {
    binding: Arc<OnceLock<Weak<Handle>>>,
    pub(super) tail: Vec<u8>,
}
impl Clone for LogWriter {
    fn clone(&self) -> Self {
        Self {
            binding: self.binding.clone(),
            tail: Vec::new(),
        }
    }
}
impl Drop for LogWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}
impl LogWriter {
    /// Create an unbound writer. Writes are discarded until client initialization.
    pub fn new() -> Self {
        Self::default()
    }
    pub(super) fn bind(&self, c: &Client) {
        let _ = self.binding.set(Arc::downgrade(&c.0));
    }
}
impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Some(handle) = self.binding.get().and_then(Weak::upgrade) else {
            return Ok(buf.len());
        };
        let client = Client(handle);
        let shared = client.shared();
        if !shared.options.attach_logs || shared.opted_out.load(Ordering::Acquire) {
            self.tail.clear();
            return Ok(buf.len());
        }
        for part in buf.split_inclusive(|b| *b == b'\n') {
            // Match record_bytes' lookahead for a scalar crossing the cut.
            let remaining = LINE_BYTES + 3 - self.tail.len();
            self.tail
                .extend_from_slice(&part[..remaining.min(part.len())]);
            if part.ends_with(b"\n") {
                client.record_bytes(&self.tail);
                self.tail.clear();
            }
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        if !self.tail.is_empty() {
            if let Some(handle) = self.binding.get().and_then(Weak::upgrade) {
                Client(handle).record_bytes(&self.tail);
            }
            self.tail.clear();
        }
        Ok(())
    }
}
impl Client {
    /// A writer bound to this client. It discards output when logs are disabled.
    pub fn log_writer(&self) -> LogWriter {
        let writer = LogWriter::new();
        writer.bind(self);
        writer
    }
    /// Record application output, split at newlines.
    #[doc(hidden)]
    pub fn record_log(&self, text: &str) {
        self.record_bytes(text.as_bytes());
    }
    fn record_bytes(&self, buf: &[u8]) {
        let shared = self.shared();
        if !shared.options.attach_logs || buf.is_empty() || shared.opted_out.load(Ordering::Acquire)
        {
            return;
        }
        let lines: Vec<_> = buf
            .split_inclusive(|b| *b == b'\n')
            .rev()
            .take(MAX_LINES)
            .map(|part| {
                let raw = match part.strip_suffix(b"\n") {
                    Some(line) => line.strip_suffix(b"\r").unwrap_or(line),
                    None => part,
                };
                // Include enough bytes to decode a scalar crossing the cut.
                let mut line =
                    String::from_utf8_lossy(raw.get(..LINE_BYTES + 3).unwrap_or(raw)).into_owned();
                errors::cut(&mut line, LINE_BYTES);
                line
            })
            .collect();
        let mut ring = shared.logs.lock().unwrap_or_else(|e| e.into_inner());
        if !shared.opted_out.load(Ordering::Acquire) {
            let excess = (ring.len() + lines.len()).saturating_sub(MAX_LINES);
            ring.drain(..excess);
            ring.extend(lines.into_iter().rev());
        }
    }
}

pub(super) struct Held {
    pub(super) bytes: Vec<u8>,
    pub(super) content_type: &'static str,
    pub(super) captured: SystemTime,
    file: Option<PathBuf>,
    attempts: u32,
    wanted: Option<(String, Instant)>,
}

fn cap(lines: &mut Vec<String>) {
    lines.drain(..lines.len().saturating_sub(MAX_LINES));
    let mut remaining = 262144 + 1;
    let mut keep = 0;
    for line in lines.iter_mut().rev() {
        errors::cut(line, LINE_BYTES);
        if line.len() + 1 > remaining {
            break;
        }
        remaining -= line.len() + 1;
        keep += 1;
    }
    lines.drain(..lines.len() - keep);
    // A single blank line has no bytes after joining.
    if matches!(lines.as_slice(), [line] if line.is_empty()) {
        lines.clear();
    }
}

impl Shared {
    pub(super) fn clear_attachments(&self) {
        self.log_epoch.fetch_add(1, Ordering::AcqRel);
        if self.options.attach_logs && self.options.capture_errors {
            self.journal
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .log_ids
                .resize_with(MAX_HELD, || Uuid::new_v4().to_string());
        }
        if let Some(store) = &self.store {
            store.prune_logs(|_| false);
        }
        self.logs.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.held.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    pub(super) fn log_info(&self, p: &Properties) -> Option<AttachmentInfo> {
        if !self.options.attach_logs || p.get("$mechanism")? != "exception" {
            return None;
        }
        let handled = p.get("$handled")?.as_bool()?;
        let fatal = p.get("$fatal")?.as_bool()?;
        if (handled && !fatal && self.options.attach_on != AttachOn::All)
            || self.held.lock().ok()?.len() >= MAX_HELD
        {
            return None;
        }
        log_info(
            p,
            handled,
            fatal,
            self.logs.lock().ok()?.iter().cloned().collect(),
        )
    }
}
fn log_info(
    p: &Properties,
    handled: bool,
    fatal: bool,
    mut lines: Vec<String>,
) -> Option<AttachmentInfo> {
    cap(&mut lines);
    if lines.is_empty() {
        return None;
    }
    Some(AttachmentInfo {
        kind: AttachmentKind::Log,
        handled,
        fatal,
        screen_name: p
            .get("$screen_name")
            .and_then(Value::as_str)
            .map(str::to_owned),
        error_type: p.get("$error_type")?.as_str()?.into(),
        lines: Some(lines),
    })
}
impl Shared {
    pub(super) fn compress_log(&self, info: AttachmentInfo) -> Option<Vec<u8>> {
        encode(self.review(info)?)
    }
    fn review(&self, mut info: AttachmentInfo) -> Option<AttachmentInfo> {
        if let Some(hook) = &self.options.before_attachment {
            match errors::guarded(|| hook(&mut info)) {
                Some(true) => (),
                Some(false) => return None,
                None => {
                    if !self.warned_review.swap(true, Ordering::Relaxed) {
                        errors::guarded(|| {
                            (self.options.logger)("duckpanel: before_attachment failed")
                        });
                    }
                    return None;
                }
            }
        }
        Some(info)
    }
}
fn encode(info: AttachmentInfo) -> Option<Vec<u8>> {
    let mut lines = info.lines?;
    cap(&mut lines);
    if lines.is_empty() {
        return None;
    }
    crate::queue::gzip(lines.join("\n").as_bytes()).ok()
}
impl Held {
    fn delete_file(&self) {
        if let Some(path) = &self.file {
            let _ = fs::remove_file(path);
        }
    }
}

pub(super) fn restore(
    store: Option<&Store>,
    queue: &mut Queue,
    enabled: bool,
) -> HashMap<String, Held> {
    let mut held = HashMap::new();
    let Some(store) = store else { return held };
    let load = |id: &str, time: i64, held: &HashMap<String, Held>| -> Option<Held> {
        if !enabled || held.len() >= MAX_HELD || held.contains_key(id) {
            return None;
        }
        let uuid = Uuid::parse_str(id).ok()?;
        if uuid.to_string() != id || uuid.get_version_num() != 4 {
            return None;
        }
        let captured = UNIX_EPOCH.checked_add(Duration::from_millis(time.try_into().ok()?))?;
        if captured.elapsed().unwrap_or_default() >= LIFETIME {
            return None;
        }
        let path = store.log_path(uuid);
        let limit =
            (MAX_BYTES - held.values().map(|h| h.bytes.len()).sum::<usize>()).min(262144) as u64;
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > limit {
            return None;
        }
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .ok()?
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.is_empty() || bytes.len() as u64 > limit {
            return None;
        }
        Some(Held {
            bytes,
            captured,
            content_type: "text/plain",
            file: Some(path),
            attempts: 0,
            wanted: None,
        })
    };
    // Retries must keep their exact wire bytes. Reconnect the local upload state.
    for batch in &mut queue.outbox {
        for (id, time) in &batch.panic_logs {
            if let Some(item) = load(id, *time, &held) {
                batch.attachment_ids.push(id.clone());
                held.insert(id.clone(), item);
            }
        }
    }
    for event in &mut queue.pending {
        let Some(id) = event.log_id.as_ref() else {
            continue;
        };
        event.props.remove("$attachments");
        let Some(item) = load(id, event.time, &held) else {
            continue;
        };
        event.props.insert(
            "$attachments".into(),
            json!([{"id":id,"kind":"log","bytes":item.bytes.len()}]),
        );
        if event.props.len() > 255 || errors::size(&event.props) > errors::MAX {
            event.props.remove("$attachments");
            continue;
        }
        held.insert(id.clone(), item);
    }
    store.prune_logs(|id| held.contains_key(id));
    held
}

impl Shared {
    pub(super) fn save_panic_log(
        &self,
        store: &Store,
        id: &str,
        p: &Properties,
        epoch: u64,
    ) -> Option<()> {
        let info = self
            .logs
            .try_lock()
            .ok()
            .and_then(|ring| log_info(p, false, true, ring.iter().cloned().collect()));
        let hook = self.options.before_attachment.clone();
        // Keep both application code and compression off the panicking thread.
        let (bytes, replacement) = thread::Builder::new()
            .spawn(move || {
                let bytes = errors::guarded(|| {
                    let mut info = info?;
                    if hook.is_some_and(|review| !review(&mut info)) {
                        return None;
                    }
                    encode(info)
                })
                .flatten();
                // A skipped log must not consume a slot. Its old ID is already journalled.
                let replacement = bytes
                    .is_none()
                    .then(|| errors::guarded(|| Uuid::new_v4().to_string()))
                    .flatten();
                (bytes, replacement)
            })
            .ok()?
            .join()
            .ok()?;
        if let Some(next) = replacement {
            let mut journal = self.journal.try_lock().ok()?;
            if journal.log_ids.len() < MAX_HELD {
                journal.log_ids.push(next);
            }
        }
        let bytes = bytes?;
        let path = store.log_path(Uuid::parse_str(id).ok()?);
        let tmp = path.with_extension("tmp");
        if fs::File::create_new(&tmp)
            .and_then(|mut f| f.write_all(&bytes))
            .and_then(|_| fs::rename(&tmp, &path))
            .is_err()
        {
            let _ = fs::remove_file(tmp);
        }
        if self.log_epoch.load(Ordering::Acquire) != epoch || self.opted_out.load(Ordering::Acquire)
        {
            let _ = fs::remove_file(path);
        }
        Some(())
    }
    pub(super) fn queue_with_log<T>(
        &self,
        mut p: Properties,
        log: Option<Vec<u8>>,
        queue: impl FnOnce(Properties) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let item =
            log.and_then(|bytes| self.prepare_attachment(&mut p, bytes, "text/plain", "log"));
        let result = queue(p)?;
        if let Some((id, item)) = item {
            self.held
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, item);
        }
        Ok(result)
    }
    // State serializes admission. Only retain bytes if the updated props fit.
    fn prepare_attachment(
        &self,
        p: &mut Properties,
        bytes: Vec<u8>,
        content_type: &'static str,
        kind: &str,
    ) -> Option<(String, Held)> {
        let held = self.held.lock().ok()?;
        if held.len() >= MAX_HELD
            || held.values().map(|h| h.bytes.len()).sum::<usize>() + bytes.len() > MAX_BYTES
        {
            return None;
        }
        drop(held);
        let id = Uuid::new_v4().to_string();
        let mut list = vec![json!({"id":id,"kind":kind,"bytes":bytes.len()})];
        if kind == "screenshot" {
            if let Some(Value::Array(log)) = p.get("$attachments") {
                list.extend_from_slice(log);
            }
        }
        let previous = p.insert("$attachments".into(), Value::Array(list));
        if p.len() > 255 || errors::size(p) > errors::MAX {
            p.remove("$attachments");
            if let Some(value) = previous {
                p.insert("$attachments".into(), value);
            }
            return None;
        }
        Some((
            id,
            Held {
                bytes,
                content_type,
                captured: SystemTime::now(),
                file: None,
                attempts: 0,
                wanted: None,
            },
        ))
    }
}

const LIFETIME: Duration = Duration::from_secs(86400);
impl Held {
    fn remaining(&self) -> Duration {
        LIFETIME.saturating_sub(self.captured.elapsed().unwrap_or_default())
    }
}
impl Shared {
    pub(super) fn resolve(&self, ids: &[String], answer: Option<&Value>) {
        if ids.is_empty() {
            return;
        }
        let requests = answer
            .and_then(|v| v.get("attachments"))
            .and_then(Value::as_array);
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        for id in ids {
            let token = requests.into_iter().flatten().find_map(|item| {
                if item.get("id")?.as_str()? != id {
                    return None;
                }
                let t = item.get("token")?.as_str()?;
                (!t.is_empty() && !t.chars().any(char::is_control)).then_some(t)
            });
            if let Some(token) = token {
                if let Some(log) = held.get_mut(id) {
                    log.wanted = Some((token.into(), Instant::now()));
                }
            } else if let Some(h) = held.remove(id) {
                h.delete_file();
            }
        }
    }
    pub(super) fn next_attachment(&self, now: Instant) -> Option<Instant> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.retain(|_, h| {
            if h.remaining().is_zero() {
                h.delete_file();
                false
            } else {
                true
            }
        });
        held.values()
            .map(|h| {
                let expires = now + h.remaining();
                h.wanted
                    .as_ref()
                    .map_or(expires, |(_, due)| expires.min(*due))
            })
            .min()
    }
    pub(super) fn upload(&self, transport: &Transport) {
        let job = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find_map(|(id, h)| {
                let (token, due) = h.wanted.as_ref()?;
                (*due <= Instant::now() && !h.remaining().is_zero())
                    .then(|| (id.clone(), token.clone(), h.content_type, h.bytes.clone()))
            });
        let Some((id, token, content_type, bytes)) = job else {
            return;
        };
        if self.opted_out.load(Ordering::Acquire) {
            return;
        }
        let retry = transport.upload_retry(&id, &token, content_type, &bytes);
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = held.get_mut(&id) else { return };
        h.attempts += 1;
        if retry && h.attempts < 5 && !h.remaining().is_zero() {
            h.wanted = Some((
                token,
                Instant::now() + crate::transport::backoff(h.attempts - 1),
            ));
        } else {
            h.delete_file();
            held.remove(&id);
        }
    }
}

#[cfg(test)]
impl Shared {
    pub(super) fn advance_upload(&self, id: &str, attempt: u32) -> Instant {
        let (state, timeout) = self
            .changed
            .wait_timeout_while(self.state.lock().unwrap(), Duration::from_secs(3), |_| {
                self.held
                    .lock()
                    .unwrap()
                    .get(id)
                    .is_some_and(|h| h.attempts < attempt)
            })
            .unwrap();
        drop(state);
        assert!(!timeout.timed_out(), "retry was not scheduled");
        let mut held = self.held.lock().unwrap();
        let log = held.get_mut(id).unwrap();
        assert_eq!(log.attempts, attempt);
        let (_, due) = log.wanted.as_mut().unwrap();
        std::mem::replace(due, Instant::now())
    }
}

const IMAGE_LIMIT: usize = 307_200;

/// An encoded JPEG, PNG or WebP image.
#[doc(hidden)]
pub struct Screenshot {
    /// Encoded file contents.
    pub bytes: Vec<u8>,
    /// MIME type of the encoded file.
    pub content_type: &'static str,
}

/// Retry an oversized image once at lower quality.
#[doc(hidden)]
pub fn fit_screenshot(mut encode: impl FnMut(u8) -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    errors::guarded(|| {
        let mut bytes = encode(0)?;
        if bytes.len() > IMAGE_LIMIT {
            bytes = encode(1)?;
        }
        (bytes.len() <= IMAGE_LIMIT).then_some(bytes)
    })
    .flatten()
}

pub(super) type Source = Arc<dyn Fn(ScreenshotRequest) + Send + Sync>;
pub(super) struct Waiting {
    pub(super) deadline: Instant,
    pub(super) event: Event,
    id: Uuid,
}

/// A single-use request that can be completed from any thread.
#[doc(hidden)]
pub struct ScreenshotRequest {
    client: Weak<Handle>,
    id: Uuid,
    mask: bool,
}
impl ScreenshotRequest {
    /// Whether the source must mask sensitive regions.
    pub fn mask(&self) -> bool {
        self.mask
    }
    /// Supply an image or decline. Late responses are ignored.
    pub fn complete(self, shot: Option<Screenshot>) {
        if let Some(handle) = self.client.upgrade() {
            Client(handle).complete_picture(self.id, shot)
        }
    }
}
impl Client {
    /// Install or remove the application's screenshot callback.
    #[doc(hidden)]
    pub fn set_screenshot_source(&self, source: Option<Source>) {
        let old = std::mem::replace(
            &mut *self
                .shared()
                .source
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            source,
        );
        drop(old);
    }
    /// Mark a view that forbids capture as visible or hidden.
    #[doc(hidden)]
    pub fn set_no_capture(&self, on: bool) {
        self.shared().no_capture.store(on, Ordering::Release)
    }
    fn complete_picture(&self, id: Uuid, shot: Option<Screenshot>) {
        let shared = self.shared();
        let state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.waiting.as_ref().is_some_and(|w| w.id == id) {
            self.update(state, Snapshot::Coalesce, |s| {
                shared.finish_picture(s, shot);
                Ok(())
            });
        }
    }
    pub(super) fn request_picture(&self, source: Source, id: Uuid) {
        let request = ScreenshotRequest {
            client: Arc::downgrade(&self.0),
            id,
            mask: self.shared().options.mask,
        };
        if errors::guarded(|| source(request)).is_none() {
            self.complete_picture(id, None)
        }
    }
}

fn matches_screen(pattern: &str, name: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(mut remaining) = name.strip_prefix(prefix) else {
        return false;
    };
    let mut parts = rest.split('*');
    let suffix = parts.next_back().unwrap_or_default();
    for part in parts {
        let Some((_, tail)) = remaining.split_once(part) else {
            return false;
        };
        remaining = tail;
    }
    remaining.ends_with(suffix)
}
impl Shared {
    pub(super) fn picture_allowed(&self, state: &State, ms: f64) -> bool {
        ms.is_finite()
            && state.last_shot.is_none_or(|last| ms - last >= 2000.)
            && state.waiting.is_none()
            && !state.opted_out
            && !self.no_capture.load(Ordering::Acquire)
            && (self.options.no_screenshot_on.is_empty()
                || self.perf.lock().is_ok_and(|perf| {
                    perf.screen.as_deref().is_some_and(|name| {
                        !self
                            .options
                            .no_screenshot_on
                            .iter()
                            .any(|pattern| matches_screen(pattern, name))
                    })
                }))
            && self.held.lock().is_ok_and(|h| h.len() < MAX_HELD)
    }
    pub(super) fn picture_source(&self, p: &Properties) -> Option<(Source, f64)> {
        let handled = p.get("$handled")?.as_bool()?;
        if p.get("$mechanism")? != "exception"
            || p.get("$fatal")? == true
            || (handled && self.options.attach_on != AttachOn::All)
        {
            return None;
        }
        let Some(source) = self.source.lock().ok()?.clone() else {
            if !self.warned_source.swap(true, Ordering::Relaxed) {
                errors::guarded(|| {
                    (self.options.logger)("duckpanel: screenshots are not available here")
                });
            }
            return None;
        };
        let ms = errors::guarded(|| (self.clock)())?;
        if !self.picture_allowed(&*self.state.lock().ok()?, ms) {
            return None;
        }
        self.review(AttachmentInfo {
            kind: AttachmentKind::Screenshot,
            lines: None,
            handled,
            fatal: false,
            screen_name: p
                .get("$screen_name")
                .and_then(Value::as_str)
                .map(str::to_owned),
            error_type: p.get("$error_type")?.as_str()?.into(),
        })?;
        Some((source, errors::guarded(|| (self.clock)())?))
    }
    pub(super) fn wait_for_picture(&self, state: &mut State, event: Event, ms: f64) -> Uuid {
        let id = Uuid::new_v4();
        state.last_shot = Some(ms);
        state.waiting = Some(Waiting {
            id,
            event,
            deadline: Instant::now() + Duration::from_secs(1),
        });
        id
    }
    pub(super) fn finish_picture(&self, state: &mut State, shot: Option<Screenshot>) {
        let Some(mut w) = state.waiting.take() else {
            return;
        };
        if let Some(shot) = shot.filter(|_| Instant::now() < w.deadline) {
            self.attach_picture(&mut w.event.props, shot);
        }
        self.enqueue_error(state, w.event);
    }
    pub(super) fn enqueue_error(&self, state: &mut State, event: Event) {
        let mut crumb = json!({"t":event.time,"kind":"event","message":"$error","data":{}});
        errors::fit_crumb(&mut crumb);
        state.push_crumb(crumb);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        self.publish_native(state);
        self.enqueue(state, event);
    }
    fn attach_picture(&self, p: &mut Properties, shot: Screenshot) {
        let size = shot.bytes.len();
        if !(1..=IMAGE_LIMIT).contains(&size)
            || !matches!(shot.content_type, "image/png" | "image/webp" | "image/jpeg")
        {
            return;
        }
        if let Some((id, item)) =
            self.prepare_attachment(p, shot.bytes, shot.content_type, "screenshot")
        {
            self.held
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, item);
        }
    }
}
