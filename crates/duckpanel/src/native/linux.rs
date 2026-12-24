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
    let &[read, write] = PIPE.get()?;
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
