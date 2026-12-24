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
