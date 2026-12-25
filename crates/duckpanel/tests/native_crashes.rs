// Real crashes, each in a child process: this binary re-runs itself with
// DUCKPANEL_CHILD=<case>, the child crashes, and the parent checks how it died
// and what a fresh client sends on the next launch. A custom harness (no
// libtest) so that one case can overflow the process's real main thread.
#[cfg(not(duckpanel_native))]
fn main() {}
#[cfg(duckpanel_native)]
fn main() {
    cases::run()
}

#[cfg(duckpanel_native)]
mod cases {
    use duckpanel::{Client, Options, ServerClient, ServerOptions};
    use serde_json::Value;
    use std::{
        env, fs,
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        os::unix::process::ExitStatusExt,
        path::{Path, PathBuf},
        process::{Command, abort},
        sync::{Arc, Mutex},
        thread,
        time::{Duration, Instant},
    };

    // The SIGSEGV action, and test handlers installed before or after ours.
    mod action {
        use libc::*;
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        static PREVIOUS: AtomicUsize = AtomicUsize::new(0);
        // Leaves a marker file in the working directory, then dies by default.
        extern "C" fn marker(sig: i32) {
            // SAFETY: async-signal-safe calls on a constant path.
            unsafe {
                close(open(c"marker".as_ptr(), O_CREAT | O_WRONLY, 0o600));
                signal(sig, SIG_DFL);
            }
        }
        extern "C" fn chain(sig: i32, info: *mut siginfo_t, uc: *mut c_void) {
            // SAFETY: PREVIOUS is the SA_SIGINFO handler that was installed.
            unsafe {
                std::mem::transmute::<usize, extern "C" fn(i32, *mut siginfo_t, *mut c_void)>(
                    PREVIOUS.load(SeqCst),
                )(sig, info, uc)
            }
        }
        pub fn current() -> usize {
            // SAFETY: a query into a zeroed, writable sigaction.
            unsafe {
                let mut a: sigaction = std::mem::zeroed();
                assert_eq!(sigaction(SIGSEGV, std::ptr::null(), &mut a), 0);
                a.sa_sigaction
            }
        }
        pub fn install(chaining: bool) {
            PREVIOUS.store(current(), SeqCst);
            // SAFETY: both handlers live for the whole process.
            unsafe {
                let mut a: sigaction = std::mem::zeroed();
                (a.sa_flags, a.sa_sigaction) = if chaining {
                    (SA_SIGINFO | SA_ONSTACK, chain as *const () as usize)
                } else {
                    (SA_ONSTACK, marker as *const () as usize)
                };
                assert_eq!(sigaction(SIGSEGV, &a, std::ptr::null_mut()), 0);
            }
        }
        // The symbol at `offset` into the image holding `crash_here`.
        #[cfg(target_os = "macos")]
        pub fn symbol(offset: u64) -> String {
            // SAFETY: dladdr fills `d` on success; this binary stays loaded.
            unsafe {
                let mut d: Dl_info = std::mem::zeroed();
                assert_ne!(dladdr(super::crash_here as *const _, &mut d), 0);
                let pc = (d.dli_fbase as u64 + offset) as *const _;
                assert_ne!(dladdr(pc, &mut d), 0);
                assert!(!d.dli_sname.is_null());
                std::ffi::CStr::from_ptr(d.dli_sname)
                    .to_string_lossy()
                    .into_owned()
            }
        }
    }

    #[inline(never)]
    #[unsafe(no_mangle)]
    pub extern "C" fn crash_here() -> ! {
        duckpanel::trigger_crash()
    }
    // libc's qsort calls back into the app, which crashes: the frames in
    // between are libc's, signed where the system uses pointer authentication.
    #[inline(never)]
    #[unsafe(no_mangle)]
    pub extern "C" fn sort_here() {
        extern "C" fn compare(_: *const libc::c_void, _: *const libc::c_void) -> libc::c_int {
            crash_here()
        }
        let mut items = [0u64; 2];
        // SAFETY: two u64 elements; the comparator reads none of them.
        unsafe { libc::qsort(items.as_mut_ptr().cast(), 2, 8, Some(compare)) };
        std::hint::black_box(());
    }
    #[inline(never)]
    fn overflow(n: usize) -> usize {
        let bytes = std::hint::black_box([0u8; 4096]);
        if std::hint::black_box(n) == 0 {
            return 0;
        }
        overflow(n - 1) + std::hint::black_box(bytes[0]) as usize
    }
    // A panic cannot unwind out of this: the hook runs, then abort.
    extern "C" fn cannot_unwind() {
        panic!("fatal")
    }
    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("second")
        }
    }

    fn sidecar(ext: &str) -> PathBuf {
        let store = fs::read_dir(".")
            .unwrap()
            .flatten()
            .map(|f| f.path())
            .find(|p| p.extension().is_some_and(|s| s == "json"))
            .unwrap();
        store.with_extension(ext)
    }

    fn child(case: &str, mut o: Options) {
        let before = action::current();
        if case == "server" {
            let _server = ServerClient::new(
                "key",
                ServerOptions {
                    capture_errors: true,
                    endpoint: o.endpoint,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(action::current(), before);
            crash_here()
        }
        if case == "previous" {
            action::install(false);
        }
        let before = action::current();
        o.native_crashes = match case {
            "none" => None,
            "off" => Some(false),
            _ => Some(true),
        };
        o.capture_errors = matches!(case, "caught" | "panic" | "hook" | "veto" | "double");
        match case {
            // The next launch uses the default, "production".
            "segv" => o.environment = Some("crashed".into()),
            "hook" => o.before_send = Some(Arc::new(|_| panic!("before_send"))),
            "veto" => o.before_send = Some(Arc::new(|_| None)),
            _ => {}
        }
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let w = warnings.clone();
        o.logger = Arc::new(move |m| w.lock().unwrap().push(m.to_string()));
        if case == "failure" {
            drop(Client::new(
                "key",
                Options {
                    native_crashes: None,
                    ..o.clone()
                },
            ));
            fs::create_dir(sidecar("native")).unwrap();
        }
        let c = Client::new("key", o.clone()).unwrap();
        let installed = action::current() != before;
        assert_eq!(installed, !matches!(case, "none" | "off" | "failure"));
        match case {
            "failure" => assert_eq!(warnings.lock().unwrap().len(), 1),
            "segv" => {
                fs::write(sidecar("hang"), "{}").unwrap();
                // A second client in the same process installs nothing.
                let ours = action::current();
                drop(Client::new("key2", o).unwrap());
                assert_eq!(warnings.lock().unwrap().len(), 1);
                assert_eq!(action::current(), ours);
                c.screen("Play");
                c.track("jump", Default::default(), None);
            }
            "next_out" => fs::write(sidecar("hang"), "{}").unwrap(),
            "drop" => {
                drop(c);
                assert_eq!(action::current(), before);
            }
            "out" => {
                fs::write(sidecar("hang"), "{}").unwrap();
                c.reset();
                assert!(!sidecar("hang").exists());
                assert_eq!(fs::metadata(sidecar("native")).unwrap().len(), 0);
                assert_ne!(action::current(), before);
                c.opt_out();
                assert_eq!(action::current(), before);
                assert!(!sidecar("native").exists());
                c.opt_in();
                assert_ne!(action::current(), before);
                fs::write(sidecar("hang"), "{}").unwrap();
                c.opt_out();
                assert!(!sidecar("native").exists() && !sidecar("hang").exists());
                assert_eq!(action::current(), before);
            }
            "later" => action::install(false),
            "later_drop" => {
                action::install(false);
                let later = action::current();
                drop(c);
                assert_eq!(action::current(), later);
            }
            "chain" => action::install(true),
            "abort" => abort(),
            "caught" => {
                let _ = std::panic::catch_unwind(|| panic!("caught"));
                thread::sleep(Duration::from_millis(1500));
                abort()
            }
            "panic" | "hook" | "veto" => cannot_unwind(),
            "double" => {
                let _bomb = PanicOnDrop;
                panic!("first")
            }
            "main" => {
                overflow(usize::MAX);
            }
            "thread" => {
                thread::spawn(|| overflow(usize::MAX)).join().unwrap();
            }
            "signed" => sort_here(),
            #[cfg(debug_assertions)]
            "fault" => duckpanel::fault_between_writes(),
            _ => {}
        }
        crash_here()
    }

    // A loopback batch endpoint: collects every event until an empty request.
    fn receive(listener: TcpListener) -> Vec<Value> {
        let mut events = vec![];
        for stream in listener.incoming() {
            let mut r = BufReader::new(stream.unwrap());
            let mut size = 0;
            for line in r.by_ref().lines().map(Result::unwrap) {
                if line.is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    size = v.parse().unwrap()
                }
            }
            if size == 0 {
                break;
            }
            let mut body = vec![0; size];
            r.read_exact(&mut body).unwrap();
            let body: Value =
                serde_json::from_reader(flate2::read::GzDecoder::new(&body[..])).unwrap();
            events.extend(body["events"].as_array().unwrap().iter().cloned());
            r.get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        }
        events
            .into_iter()
            .filter(|e| e["event"] == "$error")
            .map(|e| e["props"].clone())
            .collect()
    }

    // Runs one case in a child and returns the reports the next launch sends.
    fn crash(case: &str, dir: &Path) -> Vec<Value> {
        // Nothing answers the child: its port is closed.
        let closed = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut child = Command::new(env::current_exe().unwrap())
            .env("DUCKPANEL_CHILD", case)
            .env("DUCKPANEL_ENDPOINT", format!("http://{closed}"))
            .env("RUST_BACKTRACE", "0")
            .current_dir(dir)
            .spawn()
            .unwrap();
        let start = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            if start.elapsed() > Duration::from_secs(5) {
                child.kill().unwrap();
                panic!("{case}: the child did not die within 5 s")
            }
            thread::sleep(Duration::from_millis(10))
        };
        eprintln!("{case}: child died by {status}");
        let expected = match case {
            "abort" | "main" | "thread" | "caught" | "panic" | "hook" | "veto" | "double" => {
                libc::SIGABRT
            }
            _ => libc::SIGSEGV,
        };
        assert_eq!(status.signal(), Some(expected), "{case}");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || receive(listener));
        let client = Client::new(
            "key",
            Options {
                endpoint: format!("http://{addr}"),
                storage_directory: Some(dir.to_owned()),
                opt_out_by_default: case == "next_out",
                ..Default::default()
            },
        )
        .unwrap();
        client.flush();
        drop(client);
        drop(TcpStream::connect(addr).unwrap());
        let reports = server.join().unwrap();
        let leftovers: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|f| f.path())
            // The "failure" case leaves a directory where the record goes.
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "native" || e == "hang"))
            .collect();
        assert!(leftovers.is_empty(), "{case}: {leftovers:?}");
        reports
    }

    pub fn run() {
        if let Ok(case) = env::var("DUCKPANEL_CHILD") {
            let options = Options {
                endpoint: env::var("DUCKPANEL_ENDPOINT").unwrap(),
                storage_directory: Some(env::current_dir().unwrap()),
                ..Default::default()
            };
            child(&case, options);
            return;
        }
        let mut cases = vec![
            "segv",
            "abort",
            "main",
            "thread",
            "caught",
            "panic",
            "hook",
            "veto",
            "double",
            "previous",
            "later",
            "later_drop",
            "chain",
            "none",
            "off",
            "out",
            "drop",
            "server",
            "failure",
            "next_out",
            "signed",
        ];
        if cfg!(debug_assertions) {
            cases.push("fault");
        }
        for case in cases {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target")
                .join(format!("native-crashes-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            let reports = crash(case, &dir);
            let marker = dir.join("marker").exists();
            fs::remove_dir_all(&dir).unwrap();
            assert_eq!(
                marker,
                matches!(case, "previous" | "later" | "later_drop"),
                "{case}"
            );
            let signals: Vec<_> = reports
                .iter()
                .filter(|p| p["$mechanism"] == "signal")
                .collect();
            let panics = reports.len() - signals.len();
            assert!(
                reports
                    .iter()
                    .all(|p| p["$mechanism"] == "signal" || p["$mechanism"] == "exception")
            );
            // Panic reports come from the unchanged panic hook. A panic that
            // cannot unwind is followed by Rust's own "cannot unwind" panic,
            // which the hook reports too; so is a panic during unwinding.
            let (expected_signals, expected_panics) = match case {
                "none" | "off" | "out" | "drop" | "server" | "failure" | "next_out" | "later"
                | "later_drop" | "hook" | "veto" => (0, 0..=0),
                "panic" => (0, 1..=2),
                "double" => (0, 1..=3),
                "caught" => (1, 1..=1),
                _ => (1, 0..=0),
            };
            assert_eq!(signals.len(), expected_signals, "{case}");
            assert!(
                expected_panics.contains(&panics),
                "{case}: {panics} panic reports"
            );
            let Some(p) = signals.first() else { continue };
            eprintln!("{case}: {} / {}", p["$error_type"], p["$error_message"]);
            assert_eq!(p["$fatal"], true);
            assert_eq!(p["$handled"], false);
            match case {
                "abort" | "caught" => {
                    assert_eq!(p["$error_type"], "SIGABRT");
                    assert_eq!(p["$error_message"], "Abort");
                }
                // Only macOS labels a fault in the guard area near sp (Linux
                // gives SIGSEGV "Invalid memory access"); a thread's
                // guard page there can raise SIGBUS.
                "main" | "thread" if cfg!(target_os = "macos") => {
                    assert!(p["$error_type"] == "SIGSEGV" || p["$error_type"] == "SIGBUS");
                    assert_eq!(p["$error_message"], "Stack overflow");
                }
                _ => {
                    assert_eq!(p["$error_type"], "SIGSEGV");
                    assert_eq!(p["$error_message"], "Invalid memory access");
                }
            }
            if case == "segv" {
                check_segv(p);
            }
            if case == "signed" {
                check_signed(p);
            }
            // The fault comes between the two writes: only frame 0 is saved.
            if case == "fault" {
                assert_eq!(p["$frames"].as_array().unwrap().len(), 1);
                assert_eq!(p["$frames"][0]["in_app"], true);
            }
        }
    }

    fn check_segv(p: &Value) {
        assert_eq!(p["$screen_name"], "Play");
        assert_eq!(p["$environment"], "crashed");
        let trail = p["$trail"].as_array().unwrap();
        assert!(trail.iter().any(|c| c["message"] == "Play"));
        assert!(trail.iter().any(|c| c["message"] == "jump"));
        let frame = &p["$frames"][0];
        assert_eq!(frame["in_app"], true);
        let module = &p["$modules"][frame["module"].as_u64().unwrap() as usize];
        // The Mach-O UUID, or the GNU build-id note.
        let (tool, arg) = if cfg!(target_os = "macos") {
            ("dwarfdump", "--uuid")
        } else {
            ("readelf", "-n")
        };
        let out = Command::new(tool)
            .arg(arg)
            .arg(env::current_exe().unwrap())
            .output()
            .unwrap();
        assert!(out.status.success(), "{tool}");
        let id = module["debug_id"].as_str().unwrap();
        assert!(!id.is_empty());
        assert!(
            String::from_utf8_lossy(&out.stdout)
                .to_lowercase()
                .contains(id),
            "{id}"
        );
        assert!(inside(p, frame, "crash_here"));
    }

    fn hex(v: &Value) -> u64 {
        u64::from_str_radix(v.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
    }

    // Whether an in-app frame's address lies in the function `name`.
    fn inside(p: &Value, frame: &Value, name: &str) -> bool {
        let module = &p["$modules"][frame["module"].as_u64().unwrap() as usize];
        let offset = hex(&frame["addr"]) - hex(&module["base"]);
        #[cfg(target_os = "macos")]
        return action::symbol(offset) == name;
        // Linux executables keep their own symbols out of the dynamic table,
        // so dladdr names none: look the function up in the full symbol table.
        #[cfg(target_os = "linux")]
        {
            let out = Command::new("readelf")
                .arg("-sW")
                .arg(env::current_exe().unwrap())
                .output()
                .unwrap();
            let table = String::from_utf8_lossy(&out.stdout);
            let fields: Vec<_> = table
                .lines()
                .map(|l| l.split_whitespace().collect::<Vec<_>>())
                .find(|f| f.len() == 8 && f[7] == name)
                .unwrap();
            let start = u64::from_str_radix(fields[1], 16).unwrap();
            let size = match fields[2].strip_prefix("0x") {
                Some(h) => u64::from_str_radix(h, 16).unwrap(),
                None => fields[2].parse().unwrap(),
            };
            (start..start + size).contains(&offset)
        }
    }

    // The stack goes on through libc's frames into sort_here, unsigned.
    fn check_signed(p: &Value) {
        let frames = p["$frames"].as_array().unwrap();
        eprintln!("signed: {} frames", frames.len());
        let libc = if cfg!(target_os = "macos") {
            "libsystem_c.dylib"
        } else {
            "libc.so.6"
        };
        assert!(frames[1..].iter().any(|f| f["in_app"] == false
            && p["$modules"][f["module"].as_u64().unwrap() as usize]["name"] == libc));
        assert!(
            frames
                .iter()
                .any(|f| f["in_app"] == true && inside(p, f, "sort_here")),
            "{frames:?}"
        );
        assert!(
            frames.iter().all(|f| hex(&f["addr"]) < 1 << 56),
            "{frames:?}"
        );
    }
}
