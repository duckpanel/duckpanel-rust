fn main() {
    // Native crash capture: macOS and Linux on x86_64 and aarch64 only.
    println!("cargo::rustc-check-cfg=cfg(duckpanel_native)");
    let target = |key| std::env::var(key).unwrap_or_default();
    if matches!(target("CARGO_CFG_TARGET_OS").as_str(), "macos" | "linux")
        && matches!(
            target("CARGO_CFG_TARGET_ARCH").as_str(),
            "x86_64" | "aarch64"
        )
    {
        println!("cargo:rustc-cfg=duckpanel_native");
    }
    println!("cargo:rerun-if-env-changed=RUSTC");
    if let Some(version) = std::env::var_os("RUSTC")
        .and_then(|rustc| {
            std::process::Command::new(rustc)
                .arg("--version")
                .output()
                .ok()
        })
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|s| s.split_whitespace().nth(1).map(str::to_owned))
    {
        println!("cargo:rustc-env=DUCKPANEL_RUST_VERSION={version}");
    }
}
