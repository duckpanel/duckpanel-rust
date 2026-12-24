use std::{
    ffi::CStr,
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::*},
    },
};

#[cfg(target_os = "macos")]
mod apple;
#[cfg(target_os = "linux")]
mod linux;

#[derive(Clone)]
pub(crate) struct ModuleInfo {
    pub name: String,
    pub base: u64,
    pub debug_id: Option<String>,
    pub arch: &'static str,
    pub in_app: bool,
}

struct Details {
    name: [u8; 64],
    name_len: usize,
    id: [u8; 32],
    id_len: usize,
    arm64: bool,
    in_app: bool,
}
// name, id, name_len, id_len, in_app, arm64
const DETAILS: usize = 64 + 32 + 4;

// The signal handler reads slots without a lock. Details are plain bytes
// under the table's generation (a seqlock); they are atomics only so that a
// read racing a rewrite, which the generation check then discards, is not a
// data race. A zero end marks a dead image.
struct Slot {
    base: AtomicU64,
    end: AtomicU64,
    details: [AtomicU8; DETAILS],
}
#[cfg(any(target_os = "linux", test))]
pub(crate) mod elf;
struct Table {
    // Serialises writers (normal context only); readers never take it.
    writer: Mutex<()>,
    slots: [Slot; 1024],
    count: AtomicUsize,
    version: AtomicUsize,
}
static TABLE: Table = Table::new();
impl Table {
    const fn new() -> Self {
        Self {
            writer: Mutex::new(()),
            slots: [const {
                Slot {
                    base: AtomicU64::new(0),
                    end: AtomicU64::new(0),
                    details: [const { AtomicU8::new(0) }; DETAILS],
                }
            }; 1024],
            count: AtomicUsize::new(0),
            version: AtomicUsize::new(0),
        }
    }
}
static EXE: OnceLock<std::path::PathBuf> = OnceLock::new();

pub(crate) fn start() {
    EXE.get_or_init(|| std::env::current_exe().unwrap_or_default());
    #[cfg(target_os = "macos")]
    apple::register();
    refresh();
}
pub(crate) fn refresh() {
    #[cfg(target_os = "linux")]
    linux::refresh();
}

fn append(base: u64, end: u64, path: &Path, id: &[u8], arch: &'static str, main: bool) {
    TABLE.append(base, end, Details::new(path, id, arch, main))
}
impl Details {
    fn new(path: &Path, id: &[u8], arch: &'static str, main: bool) -> Self {
        let in_app = main
            || EXE.get().is_some_and(|exe| {
                let Some(dir) = exe.parent() else {
                    return false;
                };
                path.starts_with(dir)
                    || (cfg!(target_os = "macos")
                        && dir.ends_with("Contents/MacOS")
                        && dir.ancestors().nth(2).is_some_and(|bundle| {
                            bundle.extension().is_some_and(|e| e == "app")
                                && path.starts_with(bundle)
                        }))
            });
        let name = path
            .as_os_str()
            .as_bytes()
            .rsplit(|b| matches!(b, b'/' | b'\\'))
            .next()
            .unwrap_or_default();
        let mut d = Details {
            name: [0; 64],
            name_len: name.len().min(63),
            id: [0; 32],
            id_len: if id.len() <= 32 { id.len() } else { 0 },
            in_app,
            arm64: arch == "arm64",
        };
        d.name[..d.name_len].copy_from_slice(&name[..d.name_len]);
        d.id[..d.id_len].copy_from_slice(&id[..d.id_len]);
        d
    }
    fn arch(&self) -> &'static str {
        if self.arm64 { "arm64" } else { "x86_64" }
    }
}
impl Table {
    #[cfg(target_os = "macos")]
    fn remove(&self, base: u64) {
        let _writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        for slot in self.slots.iter().take(self.count.load(Acquire)) {
            if slot.base.load(Acquire) == base {
                slot.end.store(0, SeqCst);
            }
        }
    }
    fn append(&self, base: u64, end: u64, d: Details) {
        let _writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let count = self.count.load(Acquire);
        #[cfg(target_os = "macos")]
        let index = self.slots[..count]
            .iter()
            .position(|s| s.end.load(SeqCst) == 0)
            .unwrap_or(count);
        #[cfg(not(target_os = "macos"))]
        let index = count;
        let Some(slot) = self.slots.get(index) else {
            return;
        };
        // A slot below count is rewritten under an odd generation, so readers
        // discard what they copy meanwhile. A new slot is invisible until
        // count is raised after it is complete.
        if index < count {
            self.version.fetch_add(1, SeqCst);
        }
        let bytes = d.name.into_iter().chain(d.id).chain([
            d.name_len as u8,
            d.id_len as u8,
            d.in_app as u8,
            d.arm64 as u8,
        ]);
        for (dst, b) in slot.details.iter().zip(bytes) {
            dst.store(b, SeqCst);
        }
        slot.base.store(base, SeqCst);
        slot.end.store(end, SeqCst);
        if index < count {
            self.version.fetch_add(1, SeqCst);
        } else {
            self.count.store(index + 1, SeqCst);
        }
    }
    fn find(&self, addr: u64) -> Option<usize> {
        let version = self.version.load(SeqCst);
        let found = self
            .slots
            .iter()
            .take(self.count.load(SeqCst))
            .position(|s| s.base.load(SeqCst) <= addr && addr < s.end.load(SeqCst));
        if version % 2 != 0 || version != self.version.load(SeqCst) {
            return None;
        }
        found
    }
    // Lock-free and allocation-free: safe inside the signal handler.
    fn details(&self, index: usize) -> Option<(u64, Details)> {
        let version = self.version.load(SeqCst);
        if index >= self.count.load(SeqCst) {
            return None;
        }
        let s = self.slots.get(index)?;
        let mut bytes = [0u8; DETAILS];
        for (dst, src) in bytes.iter_mut().zip(&s.details) {
            *dst = src.load(SeqCst);
        }
        let base = s.base.load(SeqCst);
        let alive = s.end.load(SeqCst) != 0;
        if !alive || version % 2 != 0 || version != self.version.load(SeqCst) {
            return None;
        }
        let (name, rest) = bytes.split_first_chunk::<64>()?;
        let (id, rest) = rest.split_first_chunk::<32>()?;
        let &[name_len, id_len, in_app, arm64] = rest else {
            return None;
        };
        let d = Details {
            name: *name,
            name_len: usize::from(name_len).min(63),
            id: *id,
            id_len: usize::from(id_len).min(32),
            in_app: in_app != 0,
            arm64: arm64 != 0,
        };
        Some((base, d))
    }
}
pub(crate) fn generation() -> usize {
    TABLE.version.load(SeqCst)
}
pub(crate) fn find(addr: u64) -> Option<usize> {
    TABLE.find(addr)
}
fn details(index: usize) -> Option<(u64, Details)> {
    TABLE.details(index)
}
pub(crate) fn module(index: usize) -> Option<ModuleInfo> {
    let (base, d) = details(index)?;
    let mut name = String::from_utf8_lossy(&d.name[..d.name_len]).into_owned();
    while name.len() > 63 {
        name.pop();
    }
    Some(ModuleInfo {
        name,
        base,
        debug_id: format_id(&d.id[..d.id_len], cfg!(target_os = "macos")),
        arch: d.arch(),
        in_app: d.in_app,
    })
}

pub(crate) fn format_id(id: &[u8], uuid: bool) -> Option<String> {
    use std::fmt::Write;
    if id.is_empty() {
        return None;
    }
    let mut text = String::new();
    for (i, b) in id.iter().enumerate() {
        if uuid && matches!(i, 4 | 6 | 8 | 10) {
            text.push('-')
        }
        let _ = write!(text, "{b:02x}");
    }
    Some(text)
}

pub(crate) fn function_name(addr: u64) -> Option<String> {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: dladdr treats addr as a lookup key and initializes info on success.
    unsafe {
        if libc::dladdr(addr as *const _, info.as_mut_ptr()) == 0 {
            return None;
        }
        let name = info.assume_init().dli_sname;
        if name.is_null() {
            return None;
        }
        Some(CStr::from_ptr(name).to_string_lossy().into_owned())
    }
}

#[cfg(test)]
pub(crate) fn load_test_library(path: &CStr) {
    // SAFETY: path is NUL-terminated. Keep the handle open for the test process.
    assert!(!unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) }.is_null());
}

#[cfg(test)]
#[path = "../table_tests.rs"]
mod table_tests;

#[cfg(target_os = "macos")]
use apple as platform;
#[cfg(target_os = "linux")]
use linux as platform;
mod signal;
#[cfg(debug_assertions)]
pub use signal::fault_between_writes;
pub use signal::trigger_crash;
pub(crate) use signal::{LIMIT, MAGIC, Owner, install, note_panic, publish};
#[cfg(test)]
pub(crate) fn strip(addr: u64) -> u64 {
    signal::strip(addr)
}

// The interrupted thread's registers and stack bounds, read in the handler.
#[derive(Default)]
struct Registers {
    pc: u64,
    lr: u64,
    fp: u64,
    low: u64,
    high: u64,
    // macOS: the fault address is in the guard area below the stack.
    overflow: bool,
}

/// A thread to sample later from another thread, taken on that thread.
#[doc(hidden)]
pub struct ThreadHandle(platform::Thread);
impl ThreadHandle {
    pub fn current() -> Self {
        Self(platform::Thread::current())
    }
}
/// Return addresses of a sampled thread, most recent first.
#[doc(hidden)]
pub struct NativeStack(Vec<u64>);
impl NativeStack {
    pub(crate) fn addresses(&self) -> &[u64] {
        &self.0
    }
    #[cfg(test)]
    pub(crate) fn for_test(addresses: Vec<u64>) -> Self {
        Self(addresses)
    }
}

/// The thread's stack, or None: while a crash is handled, for the calling
/// thread, under a debugger, or where the platform cannot sample.
#[doc(hidden)]
pub fn sample(thread: &ThreadHandle) -> Option<NativeStack> {
    if signal::GATE.load(SeqCst) != 0
        || test_on(CRASHING)
        || thread.0.is_current()
        || debugger_attached()
    {
        return None;
    }
    let mut buf = [0u64; 100];
    let len = platform::sample(&thread.0, &mut buf)?;
    Some(NativeStack(buf.get(..len)?.to_vec()))
}
/// Whether this process can sample another thread. Linux reports a reason
/// the first time it cannot.
pub(crate) fn sampler_ready(warn: impl FnOnce(&str)) -> bool {
    platform::sampler_ready(warn)
}
pub(crate) fn debugger_attached() -> bool {
    test_on(DEBUGGER) || platform::traced()
}

// Test-only switches, per thread so parallel tests do not see them.
// Used by the macOS sampler only.
#[cfg(all(test, target_os = "macos"))]
pub(crate) const FAIL_STATE: u8 = 1;
#[cfg(all(test, target_os = "macos"))]
pub(crate) const BAD_FRAME: u8 = 2;
#[cfg(test)]
pub(crate) const CRASHING: u8 = 4;
#[cfg(test)]
pub(crate) const DEBUGGER: u8 = 8;
#[cfg(test)]
thread_local! {
    static SWITCHES: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
pub(crate) fn test_switch(switch: u8, on: bool) {
    SWITCHES.with(|s| {
        s.set(if on {
            s.get() | switch
        } else {
            s.get() & !switch
        })
    })
}
#[cfg(test)]
fn test_on(switch: u8) -> bool {
    SWITCHES.with(|s| s.get() & switch != 0)
}
#[cfg(not(test))]
fn test_on(_: u8) -> bool {
    false
}
#[cfg(not(test))]
const CRASHING: u8 = 0;
#[cfg(not(test))]
const DEBUGGER: u8 = 0;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use apple::suspend_count;
