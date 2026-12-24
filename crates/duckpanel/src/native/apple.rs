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
