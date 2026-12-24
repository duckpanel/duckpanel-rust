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

/// A cloneable application log sink. Each write ends a record.
#[derive(Clone, Default)]
pub struct LogWriter(Arc<OnceLock<Weak<Handle>>>);
impl LogWriter {
    /// Create an unbound writer. Writes are discarded until client initialization.
    pub fn new() -> Self {
        Self::default()
    }
    pub(super) fn bind(&self, c: &Client) {
        let _ = self.0.set(Arc::downgrade(&c.0));
    }
}
impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(handle) = self.0.get().and_then(Weak::upgrade) {
            Client(handle).record_bytes(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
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
    pub(super) fn compress_log(&self, mut info: AttachmentInfo) -> Option<Vec<u8>> {
        if let Some(hook) = &self.options.before_attachment {
            match errors::guarded(|| hook(&mut info)) {
                Some(true) => (),
                Some(false) => return None,
                None => {
                    errors::guarded(|| {
                        (self.options.logger)("duckpanel: before_attachment failed")
                    });
                    return None;
                }
            }
        }
        encode(info)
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
    pub(super) fn queue_with_log(
        &self,
        mut p: Properties,
        log: Option<Vec<u8>>,
        queue: impl FnOnce(Properties) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let Some(bytes) = log else { return queue(p) };
        // The caller holds state through admission and enqueue. Release the
        // attachment lock before journal I/O.
        let fits = self.held.lock().is_ok_and(|held| {
            held.len() < MAX_HELD
                && held.values().map(|h| h.bytes.len()).sum::<usize>() + bytes.len() <= MAX_BYTES
        });
        if !fits {
            return queue(p);
        }
        let id = Uuid::new_v4().to_string();
        let previous = p.insert(
            "$attachments".into(),
            json!([{"id":id,"kind":"log","bytes":bytes.len()}]),
        );
        if p.len() > 255 || errors::size(&p) > errors::MAX {
            p.remove("$attachments");
            if let Some(value) = previous {
                p.insert("$attachments".into(), value);
            }
            return queue(p);
        }
        let captured = SystemTime::now();
        queue(p)?;
        self.held.lock().unwrap_or_else(|e| e.into_inner()).insert(
            id,
            Held {
                bytes,
                content_type: "text/plain",
                captured,
                file: None,
                attempts: 0,
                wanted: None,
            },
        );
        Ok(())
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
