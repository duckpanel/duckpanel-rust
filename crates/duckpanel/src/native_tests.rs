use crate::{native, stack};
use serde_json::json;

fn disk_uuid() -> String {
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

#[test]
fn images() {
    native::start();
    native::refresh();
    let app = native::module(native::find(images as *const () as u64).unwrap()).unwrap();
    assert!(app.in_app);
    assert_eq!(app.debug_id.unwrap(), disk_uuid());
    let list = || (0..1024).filter_map(native::module).collect::<Vec<_>>();
    let before = list();
    assert!(
        before
            .iter()
            .any(|m| m.name == "libsystem_kernel.dylib" && !m.in_app)
    );
    assert!(
        before
            .iter()
            .all(|m| !m.name.contains(['/', '\\']) && m.name.len() <= 63)
    );
    let path = [
        c"/usr/lib/libz.1.dylib",
        c"/usr/lib/libsqlite3.dylib",
        c"/usr/lib/libbz2.1.0.dylib",
        c"/usr/lib/libxml2.2.dylib",
    ]
    .into_iter()
    .find(|p| {
        !before
            .iter()
            .any(|m| p.to_bytes().ends_with(m.name.as_bytes()))
    })
    .unwrap();
    native::load_test_library(path);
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
