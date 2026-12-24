// libc retains the Mach-O ABI but deprecates these types in favor of mach2.
#![allow(deprecated)]

use super::*;
use libc::{mach_header, mach_header_64, segment_command_64};
use std::{ffi::OsStr, sync::Once};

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
    for slot in TABLE.iter().take(COUNT.load(Acquire)) {
        if slot.base.load(Acquire) == header as u64 {
            slot.end.store(0, Release);
        }
    }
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
        let mut p = header.cast::<u8>().add(size_of::<mach_header_64>());
        let mut size = 0;
        let mut id: &[u8] = &[];
        for _ in 0..h.ncmds {
            let cmd = p.cast::<u32>().read_unaligned();
            let len = p.add(4).cast::<u32>().read_unaligned() as usize;
            if cmd == 0x19 && len >= size_of::<segment_command_64>() {
                let seg = p.cast::<segment_command_64>().read_unaligned();
                if std::slice::from_raw_parts(p.add(8), 7) == b"__TEXT\0" {
                    size = seg.vmsize;
                }
            } else if cmd == 0x1b && len >= 24 {
                id = std::slice::from_raw_parts(p.add(8), 16);
            }
            p = p.add(len);
        }
        let mut info = std::mem::MaybeUninit::uninit();
        if size == 0 || libc::dladdr(header.cast(), info.as_mut_ptr()) == 0 {
            return;
        }
        let fname = info.assume_init().dli_fname;
        if fname.is_null() {
            return;
        }
        let path = Path::new(OsStr::from_bytes(CStr::from_ptr(fname).to_bytes()));
        // Serialize publication even if two loader callbacks overlap.
        static WRITE: Mutex<()> = Mutex::new(());
        let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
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
