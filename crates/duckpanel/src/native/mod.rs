use std::{
    ffi::CStr,
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering::*},
    },
};

#[cfg(target_os = "macos")]
mod apple;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use apple::load_test_library;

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
    arch: &'static str,
    in_app: bool,
}

// Only the atomic range is needed by the signal handler. A zero end marks a dead image.
struct Slot {
    base: AtomicU64,
    end: AtomicU64,
    details: Mutex<Option<Details>>,
}
static TABLE: [Slot; 1024] = [const {
    Slot {
        base: AtomicU64::new(0),
        end: AtomicU64::new(0),
        details: Mutex::new(None),
    }
}; 1024];
static COUNT: AtomicUsize = AtomicUsize::new(0);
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
    let index = COUNT.load(Acquire);
    let Some(slot) = TABLE.get(index) else { return };
    let in_app = main
        || EXE.get().is_some_and(|exe| {
            let Some(dir) = exe.parent() else {
                return false;
            };
            path.starts_with(dir)
                || (cfg!(target_os = "macos")
                    && dir.ends_with("Contents/MacOS")
                    && dir.ancestors().nth(2).is_some_and(|bundle| {
                        bundle.extension().is_some_and(|e| e == "app") && path.starts_with(bundle)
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
        id_len: id.len().min(32),
        in_app,
        arch,
    };
    d.name[..d.name_len].copy_from_slice(&name[..d.name_len]);
    d.id[..d.id_len].copy_from_slice(&id[..d.id_len]);
    *slot.details.lock().unwrap_or_else(|e| e.into_inner()) = Some(d);
    slot.base.store(base, SeqCst);
    slot.end.store(end, SeqCst);
    COUNT.store(index + 1, SeqCst);
}

#[cfg(target_os = "linux")]
pub(crate) fn generation() -> usize {
    linux::VERSION.load(SeqCst)
}

pub(crate) fn find(addr: u64) -> Option<usize> {
    #[cfg(target_os = "linux")]
    let version = linux::VERSION.load(SeqCst);
    let found = TABLE
        .iter()
        .take(COUNT.load(SeqCst))
        .position(|s| s.base.load(SeqCst) <= addr && addr < s.end.load(SeqCst));
    #[cfg(target_os = "linux")]
    if version % 2 != 0 || version != linux::VERSION.load(SeqCst) {
        return None;
    }
    found
}

pub(crate) fn module(index: usize) -> Option<ModuleInfo> {
    #[cfg(target_os = "linux")]
    let version = linux::VERSION.load(SeqCst);
    let s = TABLE.get(index)?;
    let guard = s.details.lock().ok()?;
    let d = guard.as_ref()?;
    let base = s.base.load(SeqCst);
    if index >= COUNT.load(SeqCst) || s.end.load(SeqCst) == 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    if version % 2 != 0 || version != linux::VERSION.load(SeqCst) {
        return None;
    }
    let mut name = String::from_utf8_lossy(&d.name[..d.name_len]).into_owned();
    while name.len() > 63 {
        name.pop();
    }
    Some(ModuleInfo {
        name,
        base,
        debug_id: format_id(&d.id[..d.id_len], cfg!(target_os = "macos")),
        arch: d.arch,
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
