#![cfg(all(
    any(target_os = "macos", target_os = "linux"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]

use bevy_app::App;
use bevy_duckpanel::DuckpanelPlugin;
use duckpanel::Options;

fn segv_handler() -> usize {
    unsafe extern "C" {
        fn sigaction(
            signal: i32,
            action: *const std::ffi::c_void,
            old: *mut std::ffi::c_void,
        ) -> i32;
    }
    // On the supported 64-bit ABIs the handler is the first word.
    // Reserve aligned space for the entire action, including the signal mask.
    let mut action = [0usize; 32];
    // SAFETY: SIGSEGV is 11, null queries only, and action holds the result.
    assert_eq!(
        unsafe { sigaction(11, std::ptr::null(), action.as_mut_ptr().cast()) },
        0
    );
    action[0]
}

#[test]
fn native_defaults() {
    if let Ok(mode) = std::env::var("BEVY_HANDLER_CASE") {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../target/handler-{}", std::process::id()));
        let mut app = App::new();
        let before = segv_handler();
        app.add_plugins(DuckpanelPlugin {
            key: "test".into(),
            options: Options {
                storage_directory: Some(dir.clone()),
                endpoint: "http://127.0.0.1:0".into(),
                capture_errors: matches!(mode.as_str(), "default" | "disabled"),
                native_crashes: match mode.as_str() {
                    "enabled" => Some(true),
                    "disabled" => Some(false),
                    _ => None,
                },
                ..Default::default()
            },
        });
        let after = segv_handler();
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
        if mode == "default" || mode == "enabled" {
            assert_ne!(after, 0);
            assert_ne!(after, before)
        } else {
            assert_eq!(after, before)
        }
        return;
    }
    for mode in ["disabled", "off", "default", "enabled"] {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "native_defaults"])
                .env("BEVY_HANDLER_CASE", mode)
                .status()
                .unwrap()
                .success()
        );
    }
}
