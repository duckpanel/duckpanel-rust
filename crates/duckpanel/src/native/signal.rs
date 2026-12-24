// The crash record, written by the signal handler in two writes and parsed at
// the next launch. ASCII lines ending in '\n'; every number is 16 lower-case
// hex digits followed by one space. The first write holds nothing that can
// fault to collect; the second holds the frame-pointer walk. A record whose
// second part is missing is still a report, with frame 0 only.
//
//   duckpanel-native 1                     first write
//   <signal> <si_code> <fault address> <wall-clock ms> <stack overflow 0|1>
//   <context JSON as published, or empty>
//   F<pc> <slot>
//   M<slot> <base> <in_app 0|1> <arm64 0|1> <name hex>:<debug id hex>
//   .
//   F<address> <slot>                      second write: up to 99 more frames,
//   M<slot> ...                            then the modules not written yet
//   .
use super::*;
use libc::*;
use std::{
    cell::UnsafeCell,
    fs::{File, OpenOptions},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    sync::atomic::{AtomicBool, AtomicI32, fence},
};

pub(crate) const MAGIC: &str = "duckpanel-native 1\n";
const SIGNALS: [i32; 7] = [SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGABRT, SIGTRAP, SIGSYS];
static OWNED: AtomicBool = AtomicBool::new(false);
// 0, or the pthread_self of the thread that is handling a crash.
pub(super) static GATE: AtomicUsize = AtomicUsize::new(0);
static FD: AtomicI32 = AtomicI32::new(-1);
static PANIC_THREAD: AtomicUsize = AtomicUsize::new(0);
static PANIC_TIME: AtomicU64 = AtomicU64::new(0);

// Two context buffers: the client writes the one the handler is not told to
// read, then publishes it by bumping SEQ (its low bit names the buffer).
pub(crate) const LIMIT: usize = 12288;
static SEQ: AtomicUsize = AtomicUsize::new(0);
static CONTEXT: [[AtomicU8; LIMIT]; 2] = [const { [const { AtomicU8::new(0) }; LIMIT] }; 2];
pub(crate) fn publish(bytes: &[u8]) {
    let seq = SEQ.load(SeqCst).wrapping_add(1);
    // Orders the previous SEQ store before these writes for a racing reader.
    fence(Release);
    for (dst, b) in CONTEXT[seq & 1].iter().zip(bytes.iter().chain([&0])) {
        dst.store(*b, Relaxed)
    }
    SEQ.store(seq, SeqCst);
}

fn millis(clock: clockid_t) -> u64 {
    let mut t = timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: t is a valid, writable timespec.
    unsafe {
        clock_gettime(clock, &mut t);
    }
    (t.tv_sec as u64)
        .saturating_mul(1000)
        .saturating_add(t.tv_nsec as u64 / 1_000_000)
}
fn this_thread() -> usize {
    // SAFETY: pthread_self has no preconditions.
    unsafe { pthread_self() as usize }
}
/// Called by the panic hook when it starts and when it ends, for every panic.
/// A SIGABRT on this thread soon after is the panic's own abort.
pub(crate) fn note_panic() {
    PANIC_TIME.store(millis(CLOCK_MONOTONIC), SeqCst);
    PANIC_THREAD.store(this_thread(), SeqCst);
}
fn after_panic(thread: usize) -> bool {
    PANIC_THREAD.load(SeqCst) == thread
        && (cfg!(panic = "abort")
            || millis(CLOCK_MONOTONIC).saturating_sub(PANIC_TIME.load(SeqCst)) <= 1000)
}

struct Globals {
    previous: UnsafeCell<[sigaction; 7]>,
    record: UnsafeCell<[u8; 32768]>,
}
// SAFETY: `previous` is written only by `install` while USERS holds every
// handler out, and read only by counted handlers or the owner. `record` is
// written only by the thread that won GATE.
unsafe impl Sync for Globals {}
static GLOBALS: Globals = Globals {
    // SAFETY: sigaction is integers, a bit set and a nullable handler word.
    previous: UnsafeCell::new(unsafe { std::mem::zeroed() }),
    record: UnsafeCell::new([0; 32768]),
};
// Handlers between entry and their call of the previous action; usize::MAX
// while `install` rewrites `previous`.
static USERS: AtomicUsize = AtomicUsize::new(0);

/// The installed handler. Dropping it restores the previous actions, then
/// closes the record file the handler writes to.
pub(crate) struct Owner {
    _record: File,
}
pub(crate) fn install(path: &Path, context: &[u8]) -> Result<Owner, &'static str> {
    if OWNED.swap(true, SeqCst) {
        return Err("duckpanel: another client already catches native crashes; not installed");
    }
    let Ok(file) = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(O_CLOEXEC | O_NOFOLLOW)
        .open(path)
    else {
        OWNED.store(false, SeqCst);
        return Err("duckpanel: cannot open the native crash record; not installed");
    };
    start();
    platform::prepare();
    publish(context);
    if USERS
        .compare_exchange(0, usize::MAX, SeqCst, SeqCst)
        .is_err()
    {
        OWNED.store(false, SeqCst);
        return Err("duckpanel: a native crash is being handled; not installed");
    }
    // SAFETY: USERS keeps every handler away from `previous`; all structs are
    // fully initialised before sigaction reads them.
    unsafe {
        let mut action: sigaction = std::mem::zeroed();
        action.sa_flags = SA_SIGINFO | SA_ONSTACK;
        action.sa_sigaction = handler as *const () as sighandler_t;
        sigemptyset(&mut action.sa_mask);
        for (sig, old) in SIGNALS.into_iter().zip(&mut *GLOBALS.previous.get()) {
            sigaddset(&mut action.sa_mask, sig);
            sigaction(sig, std::ptr::null(), old);
        }
        GATE.store(0, SeqCst);
        FD.store(file.as_raw_fd(), SeqCst);
        USERS.store(0, SeqCst);
        for sig in SIGNALS {
            sigaction(sig, &action, std::ptr::null_mut());
        }
    }
    Ok(Owner { _record: file })
}
// Puts back each previous action, but only where ours is still installed.
fn restore() {
    // SAFETY: the caller is the owner or a counted handler, so `previous` is
    // stable; `current` is a valid out-parameter.
    unsafe {
        for (sig, old) in SIGNALS.into_iter().zip(&*GLOBALS.previous.get()) {
            let mut current: sigaction = std::mem::zeroed();
            if sigaction(sig, std::ptr::null(), &mut current) == 0
                && current.sa_sigaction == handler as *const () as sighandler_t
            {
                sigaction(sig, old, std::ptr::null_mut());
            }
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        restore();
        FD.store(-1, SeqCst);
        // A handler that read FD keeps the file open until it has written.
        while USERS.load(SeqCst) != 0 {
            std::thread::yield_now()
        }
        OWNED.store(false, SeqCst);
    }
}

/// The return addresses of the frame-pointer chain (on arm64 the lr first if
/// it differs from the first walked one), at most 100, stripped. Only words
/// inside the stack bounds are read, through `read`. No allocation, no lock.
pub(super) fn walk(
    r: &Registers,
    read: unsafe fn(u64) -> Option<[u64; 2]>,
    mut push: impl FnMut(u64),
) {
    let mut lr = strip(r.lr);
    let mut fp = r.fp;
    for _ in 0..100 {
        if fp % 8 != 0 || fp < r.low || fp > r.high.saturating_sub(16) {
            break;
        }
        // SAFETY: fp is aligned and its two words lie inside the thread's
        // stack (on Linux the read goes through a pipe and cannot fault).
        let Some([next, ret]) = (unsafe { read(fp) }) else {
            break;
        };
        // arm64: a leaf's return address is only in lr.
        if lr != 0 && lr != strip(ret) {
            push(lr)
        }
        lr = 0;
        push(strip(ret));
        if next <= fp {
            break;
        }
        fp = next;
    }
    if lr != 0 {
        push(lr)
    }
}

struct Record<'a> {
    bytes: &'a mut [u8],
    len: usize,
    // The table slots of the modules used so far, in first-use order.
    slots: [usize; 50],
    frames: usize,
}
// The address without its pointer-authentication bits. macOS user space is
// 47 bits on every Apple Silicon Mac, so a fixed mask is exact there.
#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
pub(super) fn strip(addr: u64) -> u64 {
    addr & ((1 << 47) - 1)
}
// Elsewhere the bits start at the address size, which varies by kernel and
// device (39, 48, 52), so a fixed mask is wrong: xpaclri (hint #7) strips x30
// by the CPU's own setup, and is a no-op on a CPU without PAC.
#[cfg(all(target_arch = "aarch64", not(target_os = "macos")))]
pub(super) fn strip(mut addr: u64) -> u64 {
    // SAFETY: a hint on one register; no memory, stack or flags.
    unsafe {
        core::arch::asm!(
            "hint #7",
            inout("x30") addr,
            options(pure, nomem, nostack, preserves_flags)
        )
    };
    addr
}
// No pointer authentication.
#[cfg(not(target_arch = "aarch64"))]
pub(super) fn strip(addr: u64) -> u64 {
    addr
}
impl Record<'_> {
    fn byte(&mut self, b: u8) {
        if let Some(out) = self.bytes.get_mut(self.len) {
            *out = b;
            self.len = self.len.saturating_add(1)
        }
    }
    fn hex(&mut self, b: u8) {
        for n in [b >> 4, b & 15] {
            self.byte(if n < 10 { b'0' + n } else { b'a' - 10 + n })
        }
    }
    fn num(&mut self, n: u64) {
        for b in n.to_be_bytes() {
            self.hex(b)
        }
        self.byte(b' ')
    }
    fn end(&mut self) {
        self.byte(b'.');
        self.byte(b'\n');
    }
    // The first write: no stack memory is read.
    fn first(&mut self, sig: i32, code: i32, fault: u64, r: &Registers) {
        for &b in MAGIC.as_bytes() {
            self.byte(b)
        }
        let header = [sig as u64, code as u64, fault, millis(CLOCK_REALTIME)];
        for n in header.into_iter().chain([r.overflow as u64]) {
            self.num(n)
        }
        self.byte(b'\n');
        let seq = SEQ.load(SeqCst);
        let start = self.len;
        for b in &CONTEXT[seq & 1] {
            match b.load(Relaxed) {
                0 => break,
                b => self.byte(b),
            }
        }
        fence(Acquire);
        if SEQ.load(SeqCst) != seq {
            self.len = start
        }
        self.byte(b'\n');
        let start = self.len;
        let version = generation();
        self.frame(strip(r.pc));
        if !self.modules(0) || version != generation() {
            self.len = start;
            self.slots = [usize::MAX; 50];
            self.frames = 0;
        }
        self.end();
    }
    // The second write: the frame-pointer walk.
    fn rest(&mut self, r: &Registers) {
        self.len = 0;
        let written = self.used();
        let version = generation();
        walk(r, platform::pair, |a| self.frame(a));
        // The table changed while we read it: slots may not match. No frames.
        if !self.modules(written) || version != generation() {
            self.len = 0
        }
        self.end();
    }
    fn used(&self) -> usize {
        self.slots.iter().take_while(|s| **s != usize::MAX).count()
    }
    fn frame(&mut self, addr: u64) {
        if self.frames >= 100 {
            return;
        }
        let Some(slot) = find(addr) else { return };
        if !self.slots.contains(&slot) {
            // A 51st distinct module is dropped.
            let Some(free) = self.slots.iter_mut().find(|s| **s == usize::MAX) else {
                return;
            };
            *free = slot;
        }
        self.byte(b'F');
        self.num(addr);
        self.num(slot as u64);
        self.byte(b'\n');
        self.frames += 1;
    }
    // M lines for the modules used after the first `from`.
    fn modules(&mut self, from: usize) -> bool {
        for slot in self.slots.into_iter().skip(from) {
            if slot == usize::MAX {
                break;
            }
            let Some((base, d)) = details(slot) else {
                return false;
            };
            self.byte(b'M');
            for n in [slot as u64, base, d.in_app as u64, d.arm64 as u64] {
                self.num(n)
            }
            for b in d.name.into_iter().take(d.name_len) {
                self.hex(b)
            }
            self.byte(b':');
            for b in d.id.into_iter().take(d.id_len) {
                self.hex(b)
            }
            self.byte(b'\n');
        }
        true
    }
}

#[cfg(debug_assertions)]
static FAULT: AtomicBool = AtomicBool::new(false);
/// Debug builds only: the handler faults between its two writes.
#[cfg(debug_assertions)]
pub fn fault_between_writes() {
    FAULT.store(true, SeqCst)
}

#[allow(deprecated)] // fetch_update keeps its name on Rust 1.85.
extern "C" fn handler(sig: i32, info: *mut siginfo_t, uc: *mut c_void) {
    if USERS
        .fetch_update(SeqCst, SeqCst, |n| n.checked_add(1))
        .is_err()
    {
        // `install` is rewriting the saved actions: retry the signal later.
        return;
    }
    let thread = this_thread();
    match GATE.compare_exchange(0, thread, SeqCst, SeqCst) {
        Ok(_) => {
            // macOS never delivers a fault whose signal is blocked; the thread
            // would spin. Unblocked, a fault while writing re-enters below
            // as "this thread", which chains to the previous action.
            unblock();
            let fd = FD.load(SeqCst);
            if fd >= 0 && !(sig == SIGABRT && after_panic(thread)) {
                write_record(fd, sig, info, uc)
            }
        }
        // A fault in this handler, or an abort after the previous handler.
        Err(owner) if owner == thread => {}
        // Another thread is writing its record: give it up to a second.
        Err(_) => {
            for _ in 0..10 {
                let pause = timespec {
                    tv_sec: 0,
                    tv_nsec: 100_000_000,
                };
                // SAFETY: valid timespec; a null remainder is allowed.
                unsafe { nanosleep(&pause, std::ptr::null_mut()) };
            }
        }
    }
    restore();
    // SAFETY: counted in USERS, so `previous` is stable.
    let old = unsafe { &*GLOBALS.previous.get() }
        .iter()
        .zip(SIGNALS)
        .find(|(_, s)| *s == sig)
        .map(|(a, _)| *a);
    USERS.fetch_sub(1, SeqCst);
    let Some(old) = old else { return };
    // SAFETY: the previous action came from sigaction, so a value other than
    // SIG_DFL and SIG_IGN is a handler of the kind its flags declare.
    unsafe {
        match old.sa_sigaction {
            SIG_DFL => {
                // Fatal now if this thread unblocked it, else once we return; a fault also repeats.
                raise(sig);
            }
            SIG_IGN => {}
            f if old.sa_flags & SA_SIGINFO != 0 => std::mem::transmute::<
                sighandler_t,
                extern "C" fn(i32, *mut siginfo_t, *mut c_void),
            >(f)(sig, info, uc),
            f => std::mem::transmute::<sighandler_t, extern "C" fn(i32)>(f)(sig),
        }
    }
}
fn unblock() {
    // SAFETY: a zeroed sigset_t is initialised by sigemptyset before use.
    unsafe {
        let mut set: sigset_t = std::mem::zeroed();
        sigemptyset(&mut set);
        for sig in SIGNALS {
            sigaddset(&mut set, sig);
        }
        pthread_sigmask(SIG_UNBLOCK, &set, std::ptr::null_mut());
    }
}
fn write_record(fd: i32, sig: i32, info: *mut siginfo_t, uc: *mut c_void) {
    // SAFETY: only the GATE winner gets here, so the record buffer is ours.
    // info and uc are the kernel's arguments (or null from a chaining caller).
    unsafe {
        let (code, fault) = match info.as_ref() {
            Some(i) => (i.si_code, i.si_addr() as u64),
            None => (0, 0),
        };
        let registers = if uc.is_null() {
            Registers::default()
        } else {
            platform::registers(uc, fault)
        };
        let mut record = Record {
            bytes: &mut *GLOBALS.record.get(),
            len: 0,
            slots: [usize::MAX; 50],
            frames: 0,
        };
        record.first(sig, code, fault, &registers);
        write(fd, record.bytes.as_ptr().cast(), record.len);
        fsync(fd);
        #[cfg(debug_assertions)]
        if FAULT.load(SeqCst) {
            trigger_crash()
        }
        record.rest(&registers);
        write(fd, record.bytes.as_ptr().cast(), record.len);
        fsync(fd);
    }
}

/// A real bad memory access (SIGSEGV) at the caller's address.
#[inline(always)]
pub fn trigger_crash() -> ! {
    // SAFETY: address 8 is in the unmapped zero page and no Rust object; the
    // write faults, which is the point.
    unsafe {
        std::ptr::write_volatile(8usize as *mut u8, 1);
    }
    std::process::abort()
}
