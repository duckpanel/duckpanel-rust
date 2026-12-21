use crate::{queue::Queue, wire::Event};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(serde::Serialize, serde::Deserialize)]
struct Entry<T> {
    seq: u64,
    event: T,
}
use std::{env, fs, io, path::PathBuf};

fn data_dir() -> Option<PathBuf> {
    let home = || env::var_os("HOME").map(PathBuf::from);
    if cfg!(windows) {
        env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        Some(home()?.join("Library/Application Support"))
    } else {
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| Some(home()?.join(".local/share")))
    }
}
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Writes {
    pub snapshots: std::sync::Mutex<Vec<(std::thread::ThreadId, u64)>>,
    pub appends: std::sync::atomic::AtomicUsize,
}
pub struct Store(PathBuf, AtomicBool, #[cfg(test)] pub(crate) Writes);
impl Store {
    pub fn open(directory: Option<PathBuf>, key: &str) -> io::Result<Self> {
        let dir = directory
            .or_else(|| data_dir().map(|d| d.join("duckpanel")))
            .ok_or_else(|| io::Error::other("no data directory"))?;
        fs::create_dir_all(&dir)?;
        // FNV-1a 64 over UTF-8. Keep this filename stable forever across Rust versions
        // so upgrades can still find persisted consent, identity and queued events.
        let hash = key.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
        Ok(Self(
            dir.join(format!("{hash:016x}.json")),
            AtomicBool::new(false),
            #[cfg(test)]
            Writes::default(),
        ))
    }
    pub fn load(&self, warn: &dyn Fn(&str)) -> io::Result<Queue> {
        let mut q: Queue = match fs::read(&self.0) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Queue::default(),
            Err(e) => return Err(e),
        };
        let bytes = match fs::read(self.0.with_extension("journal")) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(q),
            Err(_) => {
                warn("duckpanel: unreadable journal");
                return Ok(q);
            }
        };
        let end = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let tail = &bytes[end..];
        if !tail.is_empty() {
            let path = self.0.with_extension("journal");
            // Keep a complete entry if only its newline was lost.
            let repair = if serde_json::from_slice::<serde::de::IgnoredAny>(tail).is_ok() {
                fs::OpenOptions::new()
                    .append(true)
                    .open(path)
                    .and_then(|mut f| f.write_all(b"\n"))
            } else {
                fs::OpenOptions::new()
                    .write(true)
                    .open(path)
                    .and_then(|f| f.set_len(end as u64))
            };
            if repair.is_err() {
                self.1.store(true, Ordering::Relaxed);
                warn("duckpanel: could not repair journal; journaling disabled");
            }
        }
        for line in bytes.split(|b| *b == b'\n') {
            match serde_json::from_slice::<Entry<Event>>(line) {
                Ok(entry) if entry.seq > q.journal_seq => {
                    q.journal_seq = entry.seq;
                    q.pending.push_back(entry.event);
                }
                Err(_) if serde_json::from_slice::<serde::de::IgnoredAny>(line).is_ok() => {
                    warn("duckpanel: unreadable journal entry")
                }
                _ => {}
            }
        }
        Ok(q)
    }
    pub fn journal_disabled(&self) -> bool {
        self.1.load(Ordering::Relaxed)
    }
    pub fn append(&self, seq: u64, event: &Event) -> io::Result<()> {
        if self.journal_disabled() {
            return Err(io::Error::other("journaling disabled"));
        }
        let mut line = serde_json::to_vec(&Entry { seq, event })?;
        line.push(b'\n');
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.0.with_extension("journal"))?
            .write_all(&line)?;
        #[cfg(test)]
        self.2
            .appends
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub fn save(&self, q: &Queue) -> io::Result<()> {
        let tmp = self.0.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(q)?)?;
        fs::rename(tmp, &self.0)?;
        #[cfg(test)]
        self.2
            .snapshots
            .lock()
            .unwrap()
            .push((std::thread::current().id(), q.journal_seq));
        fs::write(self.0.with_extension("journal"), [])
    }
}

#[test]
fn stable_state_filename() {
    let dir = std::env::temp_dir();
    let path = |key| Store::open(Some(dir.clone()), key).unwrap().0;
    assert_eq!(path("hello"), dir.join("a430d84680aabd0b.json"));
    assert_eq!(path("hello"), path("hello"));
    assert_ne!(path("hello"), path("Hello"));
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod journal_tests;
