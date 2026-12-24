// libc retains the Mach-O ABI but deprecates these types in favor of mach2.
#![allow(deprecated)]

use super::*;
use libc::{mach_header, mach_header_64, segment_command_64};
use std::{ffi::OsStr, mem::offset_of, sync::Once};

type Callback = extern "C" fn(*const mach_header, isize);
unsafe extern "C" {
    fn _dyld_register_func_for_add_image(callback: Callback);
    fn _dyld_register_func_for_remove_image(callback: Callback);
}
pub(super) fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: both callbacks have the dyld ABI and live for the process lifetime.
        unsafe {
            _dyld_register_func_for_remove_image(remove);
            _dyld_register_func_for_add_image(add);
        }
    });
}

extern "C" fn remove(header: *const mach_header, _: isize) {
    TABLE.remove(header as u64);
}

pub(super) fn commands(mut bytes: &[u8], count: u32) -> (u64, &[u8]) {
    let mut size = 0;
    let mut id: &[u8] = &[];
    for _ in 0..count {
        let Some(header) = bytes.get(..8) else { break };
        let cmd = u32::from_ne_bytes(header[..4].try_into().unwrap());
        let len = u32::from_ne_bytes(header[4..].try_into().unwrap()) as usize;
        if len < 8 {
            break;
        }
        let Some(command) = bytes.get(..len) else {
            break;
        };
        if cmd == 0x19 && len >= size_of::<segment_command_64>() && &command[8..15] == b"__TEXT\0" {
            size = u64::from_ne_bytes(
                command[offset_of!(segment_command_64, vmsize)..][..8]
                    .try_into()
                    .unwrap(),
            );
        } else if cmd == 0x1b && len >= 24 {
            id = &command[8..24];
        }
        bytes = &bytes[len..];
    }
    (size, id)
}

extern "C" fn add(header: *const mach_header, _: isize) {
    // SAFETY: dyld supplies a mapped 64-bit header and validated load commands
    // for the duration of this callback, including the image's dladdr path.
    unsafe {
        let h = &*header.cast::<mach_header_64>();
        let arch = match h.cputype {
            0x100000c => "arm64",
            0x1000007 => "x86_64",
            _ => return,
        };
        let p = header.cast::<u8>().add(size_of::<mach_header_64>());
        let (size, id) = commands(
            std::slice::from_raw_parts(p, h.sizeofcmds as usize),
            h.ncmds,
        );
        let mut info = std::mem::MaybeUninit::uninit();
        if size == 0 || libc::dladdr(header.cast(), info.as_mut_ptr()) == 0 {
            return;
        }
        let fname = info.assume_init().dli_fname;
        if fname.is_null() {
            return;
        }
        let path = Path::new(OsStr::from_bytes(CStr::from_ptr(fname).to_bytes()));
        append(
            header as u64,
            header as u64 + size,
            path,
            id,
            arch,
            h.filetype == 2,
        );
    }
}

#[cfg(test)]
pub(crate) fn load_test_library(path: &CStr) {
    // SAFETY: path is NUL-terminated. Keep the handle open for the test process.
    assert!(!unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) }.is_null());
}

// Darwin ucontext64 prefix and machine state (exception state precedes thread state).
#[repr(C)]
struct Context {
    on_stack: i32,
    mask: libc::sigset_t,
    stack: libc::stack_t,
    link: *mut Context,
    size: usize,
    machine: *const Machine,
}
#[repr(C)]
struct Machine {
    exception: [u64; 2],
    #[cfg(target_arch = "aarch64")]
    x: [u64; 29],
    #[cfg(target_arch = "aarch64")]
    fp: u64,
    #[cfg(target_arch = "aarch64")]
    lr: u64,
    #[cfg(target_arch = "aarch64")]
    sp: u64,
    #[cfg(target_arch = "x86_64")]
    general: [u64; 6],
    #[cfg(target_arch = "x86_64")]
    fp: u64,
    #[cfg(target_arch = "x86_64")]
    sp: u64,
    #[cfg(target_arch = "x86_64")]
    extended: [u64; 8],
    pc: u64,
}
pub(super) unsafe fn registers(uc: *mut libc::c_void, fault: u64) -> Registers {
    // SAFETY: SA_SIGINFO supplies Darwin's live context for this thread.
    unsafe {
        let m = &*(*uc.cast::<Context>()).machine;
        let t = libc::pthread_self();
        let high = libc::pthread_get_stackaddr_np(t) as u64;
        let low = high.saturating_sub(libc::pthread_get_stacksize_np(t) as u64);
        Registers {
            pc: m.pc,
            fp: m.fp,
            low,
            high,
            overflow: stack_overflow(fault, low, m.sp),
            #[cfg(target_arch = "aarch64")]
            lr: m.lr,
            #[cfg(target_arch = "x86_64")]
            lr: 0,
        }
    }
}
pub(super) unsafe fn pair(fp: u64) -> Option<[u64; 2]> {
    // SAFETY: caller checked alignment and both words against the current stack bounds.
    unsafe { Some((fp as *const [u64; 2]).read()) }
}
pub(super) fn prepare() {}

// The guard page lies below a std::thread's reported stack, but is the lowest
// page of the main thread's. Frames up to 64 KiB may skip past it. An overflow
// also faults next to sp; a wild pointer near the stack's bottom does not.
pub(super) fn stack_overflow(fault: u64, low: u64, sp: u64) -> bool {
    let guard = fault >= low.saturating_sub(65536) && fault < low.saturating_add(16384);
    let near_sp = fault >= sp.saturating_sub(65536) && fault <= sp.saturating_add(16384);
    guard && near_sp
}

// Mach thread calls libc does not declare.
unsafe extern "C" {
    fn thread_suspend(thread: libc::mach_port_t) -> libc::kern_return_t;
    fn thread_resume(thread: libc::mach_port_t) -> libc::kern_return_t;
    fn thread_get_state(
        thread: libc::mach_port_t,
        flavor: i32,
        state: *mut u32,
        count: *mut u32,
    ) -> libc::kern_return_t;
    fn mach_port_deallocate(
        task: libc::mach_port_t,
        name: libc::mach_port_t,
    ) -> libc::kern_return_t;
}
// ARM_THREAD_STATE64: x0..x28, fp, lr, sp, pc, cpsr, pad (68 words).
// x86_THREAD_STATE64: rax..r15, rip, rflags, cs, fs, gs (42 words).
#[cfg(target_arch = "aarch64")]
const FLAVOR: (i32, u32) = (6, 68);
#[cfg(target_arch = "x86_64")]
const FLAVOR: (i32, u32) = (4, 42);

pub(super) struct Thread {
    // A send right of our own (mach_thread_self), released on drop, so the
    // name cannot be reused for another thread while we hold it.
    port: libc::mach_port_t,
    pthread: usize,
    low: u64,
    high: u64,
}
impl Thread {
    pub(super) fn current() -> Self {
        // SAFETY: no preconditions; the stack bounds are this thread's own.
        unsafe {
            let t = libc::pthread_self();
            let high = libc::pthread_get_stackaddr_np(t) as u64;
            Thread {
                port: libc::mach_thread_self(),
                pthread: t as usize,
                low: high.saturating_sub(libc::pthread_get_stacksize_np(t) as u64),
                high,
            }
        }
    }
    pub(super) fn is_current(&self) -> bool {
        // SAFETY: no preconditions.
        unsafe { libc::pthread_self() as usize == self.pthread }
    }
}
impl Drop for Thread {
    fn drop(&mut self) {
        // SAFETY: we own one user reference to the port.
        unsafe {
            mach_port_deallocate(libc::mach_task_self(), self.port);
        }
    }
}

// Resumes the thread when dropped, so every return path resumes it.
struct Suspended(libc::mach_port_t);
impl Drop for Suspended {
    fn drop(&mut self) {
        // SAFETY: the port names a thread we suspended once.
        unsafe {
            thread_resume(self.0);
        }
    }
}

// The target may hold the malloc lock or any other lock while suspended:
// between suspend and resume nothing allocates, locks or can panic.
pub(super) fn sample(t: &Thread, buf: &mut [u64; 100]) -> Option<usize> {
    #[cfg(test)]
    let (fail, bad) = (super::test_on(FAIL_STATE), super::test_on(BAD_FRAME));
    #[cfg(not(test))]
    let (fail, bad) = (false, false);
    let mut state = [0u64; 34];
    let mut count = FLAVOR.1;
    // SAFETY: the port is a thread send right we hold; state has room for
    // `count` 32-bit words.
    unsafe {
        if thread_suspend(t.port) != 0 {
            return None;
        }
        let _resume = Suspended(t.port);
        if fail || thread_get_state(t.port, FLAVOR.0, state.as_mut_ptr().cast(), &mut count) != 0 {
            return None;
        }
        #[cfg(target_arch = "aarch64")]
        let (pc, lr, fp) = (state[32], state[30], state[29]);
        #[cfg(target_arch = "x86_64")]
        let (pc, lr, fp) = (state[16], 0, state[6]);
        let r = Registers {
            pc,
            lr,
            // Aligned but outside every stack: the walk must stop at once.
            fp: if bad { 8 } else { fp },
            low: t.low,
            high: t.high,
            overflow: false,
        };
        let mut len = 0;
        let mut push = |a: u64| {
            if let Some(slot) = buf.get_mut(len) {
                *slot = a;
                len += 1;
            }
        };
        push(r.pc & signal::MASK);
        signal::walk(&r, pair, push);
        Some(len)
    }
}
pub(super) fn sampler_ready(_: impl FnOnce(&str)) -> bool {
    true
}

// P_TRACED in kinfo_proc.kp_proc.p_flag (offset 32), via sysctl KERN_PROC_PID.
pub(super) fn traced() -> bool {
    let mut info = [0u64; 128];
    let mut size = size_of_val(&info);
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, 0];
    // SAFETY: getpid has no preconditions; sysctl writes at most `size` bytes.
    unsafe {
        mib[3] = libc::getpid();
        if libc::sysctl(
            mib.as_mut_ptr(),
            4,
            info.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        ) != 0
            || size < 36
        {
            return false;
        }
    }
    let flag = (info[4] & 0xffff_ffff) as u32;
    flag & 0x800 != 0
}

#[cfg(test)]
pub(crate) fn suspend_count(t: &super::ThreadHandle) -> i32 {
    // SAFETY: thread_basic_info is plain integers.
    let mut info: libc::thread_basic_info = unsafe { std::mem::zeroed() };
    let mut count = (size_of::<libc::thread_basic_info>() / 4) as u32;
    // SAFETY: info has room for `count` words.
    unsafe {
        assert_eq!(
            libc::thread_info(
                t.0.port,
                libc::THREAD_BASIC_INFO as u32,
                (&mut info as *mut libc::thread_basic_info).cast(),
                &mut count,
            ),
            0
        );
    }
    info.suspend_count
}
