use super::*;
use std::ffi::{OsStr, c_void};

struct Scan {
    counters: Option<(u64, u64)>,
    started: bool,
}

pub(super) fn refresh() {
    static LAST: Mutex<Option<(u64, u64)>> = Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else {
        return;
    };
    let mut scan = Scan {
        counters: *last,
        started: false,
    };
    // SAFETY: iteration is synchronous and passes our exclusive scan pointer back.
    unsafe {
        libc::dl_iterate_phdr(Some(visit), (&mut scan as *mut Scan).cast());
    }
    if scan.started {
        *last = scan.counters;
        TABLE.version.fetch_add(1, SeqCst);
    }
}

// ELF addresses are 32 or 64 bits depending on the target.
#[allow(clippy::unnecessary_cast)]
unsafe extern "C" fn visit(
    raw: *mut libc::dl_phdr_info,
    size: usize,
    data: *mut c_void,
) -> libc::c_int {
    // SAFETY: the loader supplies the original fields and mapped program
    // headers during iteration. Read optional fields only when present.
    unsafe {
        let scan = &mut *data.cast::<Scan>();
        let first = !scan.started;
        if first {
            #[cfg(not(target_env = "uclibc"))]
            if size >= std::mem::offset_of!(libc::dl_phdr_info, dlpi_subs) + 8 {
                let current = ((*raw).dlpi_adds, (*raw).dlpi_subs);
                if scan.counters == Some(current) {
                    return 1;
                }
                scan.counters = Some(current);
            }
            scan.started = true;
            TABLE.version.fetch_add(1, SeqCst);
            TABLE.count.store(0, SeqCst);
        }
        let bias = (*raw).dlpi_addr as u64;
        let headers = std::slice::from_raw_parts((*raw).dlpi_phdr, (*raw).dlpi_phnum as usize);
        let mut low = u64::MAX;
        let mut high = 0;
        for h in headers.iter().filter(|h| h.p_type == libc::PT_LOAD) {
            low = low.min(h.p_vaddr as u64);
            high = high.max((h.p_vaddr as u64).saturating_add(h.p_memsz as u64));
        }
        if low >= high {
            return 0;
        }
        let mut id: &[u8] = &[];
        for h in headers.iter().filter(|h| h.p_type == libc::PT_NOTE) {
            let Some(end) = h.p_vaddr.checked_add(h.p_filesz) else {
                continue;
            };
            // Only inspect notes contained in a readable, mapped segment.
            if !headers.iter().any(|l| {
                l.p_type == libc::PT_LOAD
                    && l.p_flags & libc::PF_R != 0
                    && l.p_vaddr <= h.p_vaddr
                    && end <= l.p_vaddr.saturating_add(l.p_memsz)
            }) {
                continue;
            }
            let notes = std::slice::from_raw_parts(
                bias.wrapping_add(h.p_vaddr as u64) as *const u8,
                h.p_filesz as usize,
            );
            if let Some(bytes) = elf::build_id(notes) {
                id = bytes;
                break;
            }
        }
        let name = if (*raw).dlpi_name.is_null() {
            &[][..]
        } else {
            CStr::from_ptr((*raw).dlpi_name).to_bytes()
        };
        let main = first && name.is_empty();
        let path = if main {
            EXE.get().map(|p| p.as_path()).unwrap_or(Path::new(""))
        } else {
            Path::new(OsStr::from_bytes(name))
        };
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x86_64"
        };
        append(
            bias.wrapping_add(low),
            bias.wrapping_add(high),
            path,
            id,
            arch,
            main,
        );
        0
    }
}

static PIPE: OnceLock<[i32; 2]> = OnceLock::new();
pub(super) fn prepare() {
    PIPE.get_or_init(|| {
        let mut fds = [-1; 2];
        // SAFETY: pipe2 initializes both descriptors on success. Process-lifetime, single crash reader.
        unsafe {
            libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC);
        }
        fds
    });
}
pub(super) unsafe fn pair(fp: u64) -> Option<[u64; 2]> {
    // SAFETY: as for `pair_via`.
    unsafe { pair_via(PIPE.get()?, fp) }
}
// Two words at fp, copied through a pipe so that a bad address fails the
// write instead of faulting. A partial write can leave bytes in the pipe:
// a reader that reuses the pipe drains it first.
unsafe fn pair_via(&[read, write]: &[i32; 2], fp: u64) -> Option<[u64; 2]> {
    let mut words = [0u64; 2];
    // SAFETY: kernel checks the source address, destination is two initialized words.
    unsafe {
        (libc::write(write, fp as *const _, 16) == 16
            && libc::read(read, words.as_mut_ptr().cast(), 16) == 16)
            .then_some(words)
    }
}
pub(super) unsafe fn registers(uc: *mut c_void, _fault: u64) -> Registers {
    // SAFETY: kernel supplies a live ucontext_t to SA_SIGINFO.
    let m = unsafe { &(*uc.cast::<libc::ucontext_t>()).uc_mcontext };
    #[cfg(target_arch = "x86_64")]
    let (pc, lr, fp, low) = (
        m.gregs[libc::REG_RIP as usize] as u64,
        0,
        m.gregs[libc::REG_RBP as usize] as u64,
        m.gregs[libc::REG_RSP as usize] as u64,
    );
    #[cfg(target_arch = "aarch64")]
    let (pc, lr, fp, low) = (m.pc, m.regs[30], m.regs[29], m.sp);
    Registers {
        pc,
        lr,
        fp,
        low,
        high: low.saturating_add(1 << 20),
        overflow: false,
    }
}

// Hang stacks: the watchdog signals the target thread with a private
// real-time signal; its handler walks its own context into SAMPLE.
pub(super) struct Thread {
    tid: libc::pid_t,
}
impl Thread {
    pub(super) fn current() -> Self {
        // SAFETY: no preconditions.
        Thread {
            tid: unsafe { libc::gettid() },
        }
    }
    pub(super) fn is_current(&self) -> bool {
        // SAFETY: no preconditions.
        self.tid == unsafe { libc::gettid() }
    }
}

const IDLE: u8 = 0;
const REQUESTED: u8 = 1;
const WALKING: u8 = 2;
const DONE: u8 = 3;
static STAGE: AtomicU8 = AtomicU8::new(IDLE);
static SAMPLE: [AtomicU64; 100] = [const { AtomicU64::new(0) }; 100];
static SAMPLE_LEN: AtomicUsize = AtomicUsize::new(0);
static SAMPLE_PIPE: OnceLock<[i32; 2]> = OnceLock::new();
static READY: OnceLock<bool> = OnceLock::new();

fn hang_signal() -> i32 {
    libc::SIGRTMIN() + 3
}
unsafe fn sample_pair(fp: u64) -> Option<[u64; 2]> {
    // SAFETY: as for `pair_via`.
    unsafe { pair_via(SAMPLE_PIPE.get()?, fp) }
}

/// Installs the sampling handler once, only if the signal is unclaimed.
pub(super) fn sampler_ready(warn: impl FnOnce(&str)) -> bool {
    let mut message = None;
    let ready = *READY.get_or_init(|| {
        let mut fds = [-1; 2];
        // SAFETY: pipe2 fills both descriptors on success; the action is
        // fully initialised before sigaction reads it.
        unsafe {
            if libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) != 0 {
                message = Some("duckpanel: cannot sample the main thread; hang errors off");
                return false;
            }
            let _ = SAMPLE_PIPE.set(fds);
            let mut current: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(hang_signal(), std::ptr::null(), &mut current) != 0
                || current.sa_sigaction != libc::SIG_DFL
            {
                message = Some("duckpanel: the hang sampling signal is in use; hang errors off");
                return false;
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESTART;
            action.sa_sigaction = on_sample as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(hang_signal(), &action, std::ptr::null_mut()) == 0
        }
    });
    if let Some(m) = message {
        warn(m)
    }
    ready
}

extern "C" fn on_sample(_: i32, _: *mut libc::siginfo_t, uc: *mut c_void) {
    if STAGE
        .compare_exchange(REQUESTED, WALKING, SeqCst, SeqCst)
        .is_err()
        || uc.is_null()
    {
        return;
    }
    // SAFETY: errno is this thread's; the kernel supplies a live ucontext_t;
    // the pipe descriptors are ours for the process lifetime.
    unsafe {
        let errno = *libc::__errno_location();
        if let Some(&[read, _]) = SAMPLE_PIPE.get() {
            let mut junk = [0u8; 64];
            while libc::read(read, junk.as_mut_ptr().cast(), junk.len()) > 0 {}
        }
        let r = registers(uc, 0);
        let mut len = 0;
        let mut push = |a: u64| {
            if let Some(slot) = SAMPLE.get(len) {
                slot.store(a, SeqCst);
                len += 1;
            }
        };
        push(r.pc & signal::MASK);
        signal::walk(&r, sample_pair, push);
        SAMPLE_LEN.store(len, SeqCst);
        *libc::__errno_location() = errno;
    }
    STAGE.store(DONE, SeqCst);
}

pub(super) fn sample(t: &Thread, buf: &mut [u64; 100]) -> Option<usize> {
    static ONE: Mutex<()> = Mutex::new(());
    if READY.get() != Some(&true) {
        return None;
    }
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // A handler that finished after an earlier sample gave up.
    let _ = STAGE.compare_exchange(DONE, IDLE, SeqCst, SeqCst);
    if STAGE
        .compare_exchange(IDLE, REQUESTED, SeqCst, SeqCst)
        .is_err()
    {
        return None;
    }
    // SAFETY: tgkill only sends a signal; an exited thread gives ESRCH.
    let sent = unsafe {
        libc::syscall(
            libc::SYS_tgkill,
            libc::getpid() as libc::c_long,
            t.tid as libc::c_long,
            hang_signal() as libc::c_long,
        )
    } == 0;
    if sent {
        for _ in 0..100 {
            if STAGE.load(SeqCst) == DONE {
                let len = SAMPLE_LEN.load(SeqCst).min(100);
                for (dst, src) in buf.iter_mut().zip(&SAMPLE).take(len) {
                    *dst = src.load(SeqCst);
                }
                STAGE.store(IDLE, SeqCst);
                return Some(len);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    // Not delivered in 100 ms: withdraw the request. A handler already
    // walking finishes into DONE, which the next sample clears.
    let _ = STAGE.compare_exchange(REQUESTED, IDLE, SeqCst, SeqCst);
    None
}

// A non-zero TracerPid in /proc/self/status.
pub(super) fn traced() -> bool {
    std::fs::read_to_string("/proc/self/status").is_ok_and(|status| {
        status.lines().any(|line| {
            line.strip_prefix("TracerPid:")
                .is_some_and(|pid| pid.trim() != "0")
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // A frame chain whose last link points into an unmapped page: the pipe
    // read fails there and the walk ends without faulting.
    #[test]
    fn walk_stops_at_an_unmapped_frame() {
        prepare();
        // SAFETY: a fresh private mapping of two pages; the second is unmapped
        // again, and the first is written only within its bounds.
        let (words, hole) = unsafe {
            let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
            let base = libc::mmap(
                std::ptr::null_mut(),
                2 * page,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(base, libc::MAP_FAILED);
            let hole = base as u64 + page as u64;
            assert_eq!(libc::munmap(hole as *mut c_void, page), 0);
            let words = base.cast::<u64>();
            let chain = [words as u64 + 16, 0x1111, hole, 0x2222];
            for (i, w) in chain.into_iter().enumerate() {
                words.add(i).write(w);
            }
            (words as u64, hole)
        };
        // SAFETY: the pipe copy cannot fault on an unmapped address.
        assert_eq!(unsafe { pair(hole) }, None);
        // SAFETY: as above; this address is mapped.
        assert_eq!(unsafe { pair(words + 16) }, Some([hole, 0x2222]));
        let r = Registers {
            fp: words,
            high: u64::MAX,
            ..Default::default()
        };
        let mut out = vec![];
        signal::walk(&r, pair, |a| out.push(a));
        assert_eq!(out, [0x1111, 0x2222]);
    }
}
