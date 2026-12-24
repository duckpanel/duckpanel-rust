use crate::{native, stack};
use serde_json::json;

#[cfg(target_os = "macos")]
fn disk_id() -> String {
    let bytes = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let be = |i| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
    let start = match be(0) {
        magic @ (0xcafebabe | 0xcafebabf) => {
            let wide = magic == 0xcafebabf;
            let cpu = if cfg!(target_arch = "aarch64") {
                0x100000c
            } else {
                0x1000007
            };
            let p = (0..be(4) as usize)
                .map(|i| 8 + i * if wide { 32 } else { 20 })
                .find(|&p| be(p) == cpu)
                .unwrap();
            if wide {
                u64::from_be_bytes(bytes[p + 8..p + 16].try_into().unwrap()) as usize
            } else {
                be(p + 8) as usize
            }
        }
        _ => 0,
    };
    let le = |i| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    assert_eq!(le(start), 0xfeedfacf);
    let mut p = start + 32;
    for _ in 0..le(start + 16) {
        if le(p) == 0x1b {
            return uuid::Uuid::from_slice(&bytes[p + 8..p + 24])
                .unwrap()
                .to_string();
        }
        p += le(p + 4) as usize;
    }
    panic!("missing LC_UUID")
}

// The GNU build-id of the test binary, read from its PT_NOTE segments on disk.
#[cfg(target_os = "linux")]
fn disk_id() -> String {
    let bytes = std::fs::read("/proc/self/exe").unwrap();
    assert_eq!(&bytes[..5], b"\x7fELF\x02", "64-bit ELF");
    let word = |i: usize, n: usize| {
        let mut b = [0; 8];
        b[..n].copy_from_slice(&bytes[i..i + n]);
        u64::from_le_bytes(b) as usize
    };
    let (phoff, phentsize, phnum) = (word(0x20, 8), word(0x36, 2), word(0x38, 2));
    (0..phnum)
        .map(|i| phoff + i * phentsize)
        .filter(|&h| word(h, 4) == 4)
        .find_map(|h| native::elf::build_id(&bytes[word(h + 8, 8)..][..word(h + 32, 8)]))
        .map(|id| native::format_id(id, false).unwrap())
        .expect("missing GNU build-id")
}

#[test]
fn images() {
    native::start();
    native::refresh();
    let app = native::module(native::find(images as *const () as u64).unwrap()).unwrap();
    assert!(app.in_app);
    assert_eq!(app.debug_id.unwrap(), disk_id());
    let list = || (0..1024).filter_map(native::module).collect::<Vec<_>>();
    let before = list();
    let system = if cfg!(target_os = "macos") {
        "libsystem_kernel.dylib"
    } else {
        "libc.so.6"
    };
    assert!(before.iter().any(|m| m.name == system && !m.in_app));
    assert!(
        before
            .iter()
            .all(|m| !m.name.contains(['/', '\\']) && m.name.len() <= 63)
    );
    #[cfg(target_os = "macos")]
    let candidates = [
        c"/usr/lib/libz.1.dylib",
        c"/usr/lib/libsqlite3.dylib",
        c"/usr/lib/libbz2.1.0.dylib",
        c"/usr/lib/libxml2.2.dylib",
    ];
    #[cfg(target_os = "linux")]
    let candidates = [
        c"libresolv.so.2",
        c"libz.so.1",
        c"libanl.so.1",
        c"libutil.so.1",
    ];
    let path = candidates
        .into_iter()
        .find(|p| {
            !before
                .iter()
                .any(|m| p.to_bytes().ends_with(m.name.as_bytes()))
        })
        .unwrap();
    native::load_test_library(path);
    // Linux has no load callback: the client rescans, as here.
    native::refresh();
    assert!(list().len() > before.len());
}

#[test]
fn frames() {
    native::start();
    let app = frames as *const () as u64;
    let sys = libc::getpid as *const () as u64;
    let (f, m) = stack::build(&[sys, 0, app, sys]);
    assert_eq!(m.len(), 2);
    assert_eq!(f.len(), 3);
    for (i, a) in [sys, app].into_iter().enumerate() {
        let info = native::module(native::find(a).unwrap()).unwrap();
        assert_eq!(
            m[i],
            json!({"name":info.name,"base":format!("{:#x}",info.base),"debug_id":info.debug_id,"arch":if cfg!(target_arch="aarch64"){"arm64"}else{"x86_64"}})
        );
        let mut expected =
            json!({"kind":"native","addr":format!("{a:#x}"),"module":i,"in_app":i==1});
        if i == 0 {
            expected["function"] = json!(native::function_name(sys).unwrap());
        }
        assert_eq!(f[i], expected);
    }
    assert_eq!(f[2], f[0]);
    assert_eq!(stack::build(&[app; 150]).0.len(), 100);
    let bases: Vec<_> = (1..=60).collect();
    let synthetic = |base| native::ModuleInfo {
        name: "image".into(),
        base,
        debug_id: None,
        arch: "arm64",
        in_app: true,
    };
    let (f, m) = stack::build_with(&bases, |a| Some((a as usize, synthetic(a))));
    assert!(m[0].get("debug_id").is_none());
    assert_eq!((f.len(), m.len()), (50, 50));
    assert_eq!(f[49]["module"], 49);
    let (f, m) = stack::build_with(&bases, |a| {
        Some((
            a as usize,
            native::ModuleInfo {
                name: "\0".repeat(63),
                debug_id: Some("ab".repeat(32)),
                ..synthetic(a)
            },
        ))
    });
    assert!(!m.is_empty() && m.len() < 50);
    assert_eq!(f.len(), m.len());
    assert!(m.iter().all(|v| v.to_string().len() <= 512));
    assert!(serde_json::to_vec(&m).unwrap().len() <= 16384);
}

#[test]
fn ids() {
    assert_eq!(
        native::format_id(&[0xab; 16], true).unwrap(),
        "abababab-abab-abab-abab-abababababab"
    );
    assert_eq!(
        native::format_id(&[0xcd; 20], false).unwrap(),
        "cd".repeat(20)
    );
    assert_eq!(native::format_id(&[], false), None);
}

#[inline(never)]
fn hang_c(ready: &std::sync::mpsc::Sender<()>, go: &std::sync::mpsc::Receiver<()>) {
    ready.send(()).unwrap();
    go.recv().unwrap();
    std::hint::black_box(());
}
#[inline(never)]
fn hang_b(ready: &std::sync::mpsc::Sender<()>, go: &std::sync::mpsc::Receiver<()>) {
    hang_c(ready, go);
    std::hint::black_box(());
}
#[inline(never)]
fn hang_a(ready: &std::sync::mpsc::Sender<()>, go: &std::sync::mpsc::Receiver<()>) {
    hang_b(ready, go);
    std::hint::black_box(());
}

// Blocks inside libc's qsort, in its comparator: the return into hang_q is
// saved by libc, which signs it where the system uses pointer authentication.
#[inline(never)]
#[allow(unsafe_code)]
fn hang_q(ready: &std::sync::mpsc::Sender<()>, go: &std::sync::mpsc::Receiver<()>) {
    type Pair<'a> = (
        &'a std::sync::mpsc::Sender<()>,
        &'a std::sync::mpsc::Receiver<()>,
    );
    extern "C" fn wait(a: *const libc::c_void, _: *const libc::c_void) -> libc::c_int {
        static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        // SAFETY: each element points at `pair`, alive during the sort.
        let (ready, go) = unsafe { **a.cast::<*const Pair>() };
        // No unwrap: a panic cannot unwind out of here and would abort the tests.
        if FIRST.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let _ = ready.send(());
            let _ = go.recv();
        }
        0
    }
    let pair: Pair = (ready, go);
    let mut items = [&pair as *const Pair; 2];
    // SAFETY: two pointer-sized elements; the comparator only reads them.
    unsafe {
        libc::qsort(
            items.as_mut_ptr().cast(),
            items.len(),
            size_of::<*const Pair>(),
            Some(wait),
        )
    };
    std::hint::black_box(());
}

// A helper thread blocked in hang_a → hang_b → hang_c until released.
struct Blocked {
    handle: native::ThreadHandle,
    go: std::sync::mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}
fn blocked() -> Blocked {
    blocked_in(hang_a)
}
fn blocked_in(f: fn(&std::sync::mpsc::Sender<()>, &std::sync::mpsc::Receiver<()>)) -> Blocked {
    assert!(native::sampler_ready(|m| panic!("{m}")));
    let (ready, ready_rx) = std::sync::mpsc::channel();
    let (go, go_rx) = std::sync::mpsc::channel();
    let (handle_tx, handle_rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        handle_tx.send(native::ThreadHandle::current()).unwrap();
        f(&ready, &go_rx);
    });
    let handle = handle_rx.recv().unwrap();
    ready_rx.recv().unwrap();
    Blocked { handle, go, thread }
}
impl Blocked {
    // The thread was resumed: it is not suspended and finishes when released.
    fn release(self) {
        #[cfg(target_os = "macos")]
        assert_eq!(native::suspend_count(&self.handle), 0);
        self.go.send(()).unwrap();
        self.thread.join().unwrap();
    }
}

// The function holding a return address. Linux executables keep their own
// symbols out of the dynamic table, so dladdr names none: there, the nearest
// hang function starting at most 256 bytes before it.
#[cfg(target_os = "macos")]
fn name(addr: u64) -> String {
    native::function_name(addr).unwrap_or_default()
}
#[cfg(target_os = "linux")]
fn name(addr: u64) -> String {
    let starts = [
        ("hang_a", hang_a as *const () as u64),
        ("hang_b", hang_b as *const () as u64),
        ("hang_c", hang_c as *const () as u64),
        ("hang_q", hang_q as *const () as u64),
    ];
    starts
        .into_iter()
        .filter(|(_, start)| (*start..start + 256).contains(&addr))
        .max_by_key(|(_, start)| *start)
        .map(|(n, _)| n.to_owned())
        .unwrap_or_default()
}

#[test]
fn samples_a_blocked_thread() {
    let b = blocked();
    let stack = native::sample(&b.handle).unwrap();
    let names: Vec<_> = stack.addresses().iter().map(|a| name(*a)).collect();
    let at = |f: &str| names.iter().position(|n| n.contains(f)).unwrap();
    assert!(
        at("hang_c") < at("hang_b") && at("hang_b") < at("hang_a"),
        "{names:?}"
    );
    let (frames, modules) = stack::build(stack.addresses());
    assert!(frames.iter().any(|f| f["in_app"] == true));
    assert!(!modules.is_empty());
    b.release();
}

#[test]
fn samples_through_a_signed_frame() {
    let b = blocked_in(hang_q);
    let stack = native::sample(&b.handle).unwrap();
    let names: Vec<_> = stack.addresses().iter().map(|a| name(*a)).collect();
    assert!(names.iter().any(|n| n.contains("hang_q")), "{names:?}");
    b.release();
}

#[test]
#[allow(unsafe_code)]
fn strips_pointer_authentication_bits() {
    let a = strips_pointer_authentication_bits as *const () as u64;
    assert_eq!(native::strip(a), a);
    #[cfg(target_os = "linux")]
    // SAFETY: getauxval only reads the auxiliary vector.
    let pac = cfg!(target_arch = "aarch64")
        && unsafe { libc::getauxval(libc::AT_HWCAP) } & (1 << 30) != 0; // HWCAP_PACA
    #[cfg(target_os = "macos")]
    let pac = cfg!(target_arch = "aarch64");
    if pac {
        // Bits 52..54 are PAC bits under every user address size (39 to 52).
        assert_eq!(native::strip(a | 0x0070_0000_0000_0000), a);
    } else {
        eprintln!("no pointer authentication here: strip checked on a clean address only");
    }
}

// The macOS sampler suspends the thread and reads its state from the calling
// thread, where these per-thread switches apply; Linux walks on the sampled thread.
#[cfg(target_os = "macos")]
#[test]
fn failed_state_read_resumes_the_thread() {
    let b = blocked();
    native::test_switch(native::FAIL_STATE, true);
    assert!(native::sample(&b.handle).is_none());
    native::test_switch(native::FAIL_STATE, false);
    b.release();
}

#[cfg(target_os = "macos")]
#[test]
fn bad_frame_pointer_ends_the_walk() {
    let b = blocked();
    native::test_switch(native::BAD_FRAME, true);
    let stack = native::sample(&b.handle).unwrap();
    native::test_switch(native::BAD_FRAME, false);
    // The pc and, on arm64, the link register; nothing walked.
    assert!(!stack.addresses().is_empty() && stack.addresses().len() <= 2);
    b.release();
}

#[test]
fn refuses_to_sample() {
    let b = blocked();
    for switch in [native::CRASHING, native::DEBUGGER] {
        native::test_switch(switch, true);
        assert!(native::sample(&b.handle).is_none());
        native::test_switch(switch, false);
    }
    assert!(native::sample(&native::ThreadHandle::current()).is_none());
    assert!(native::sample(&b.handle).is_some());
    b.release();
}
