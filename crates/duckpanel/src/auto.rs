use crate::Properties;
use std::env;

// Only emit the language, optional script and region forms we can recognize.
pub(crate) fn locale(raw: &str) -> Option<String> {
    let tag = raw.split(['.', '@']).next()?.replace('_', "-");
    let mut parts = tag.split('-');
    let alpha = |s: &str| s.bytes().all(|b| b.is_ascii_alphabetic());
    let lang = parts.next()?;
    if !(2..=3).contains(&lang.len()) || !alpha(lang) {
        return None;
    }
    let mut rest = parts.peekable();
    if rest.peek().is_some_and(|s| s.len() == 4 && alpha(s)) {
        rest.next();
    }
    if let Some(region) = rest.next() {
        if !(region.len() == 2 && alpha(region)
            || region.len() == 3 && region.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
    }
    rest.next().is_none().then_some(tag)
}

#[cfg(target_os = "macos")]
fn read_tool(path: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(path).args(args).output().ok()?;
    let s = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !s.is_empty()).then_some(s)
}
#[cfg(target_os = "macos")]
pub(crate) fn version_for_executable(exe: &std::path::Path) -> Option<String> {
    let mac = exe.parent()?;
    if !mac.ends_with("Contents/MacOS") {
        return None;
    }
    let plist = mac.parent()?.join("Info.plist");
    read_tool(
        "/usr/bin/plutil",
        &[
            "-extract",
            "CFBundleShortVersionString",
            "raw",
            "-o",
            "-",
            plist.to_str()?,
        ],
    )
}
pub(crate) fn properties(app: Option<&str>) -> Properties {
    let mut p = Properties::new();
    for key in ["$platform", "$os"] {
        p.insert(key.into(), env::consts::OS.into());
    }
    let app = app.filter(|s| !s.is_empty()).map(str::to_owned);
    #[cfg(target_os = "macos")]
    let app = app.or_else(|| version_for_executable(&env::current_exe().ok()?));
    if let Some(v) = app {
        p.insert("$app_version".into(), v.into());
    }
    #[cfg(target_os = "macos")]
    if let Some(v) = read_tool("/usr/bin/sw_vers", &["-productVersion"]) {
        p.insert("$os_version".into(), v.into());
    }
    #[cfg(target_os = "linux")]
    if let Some(v) = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("VERSION_ID=")
                    .map(|v| v.trim_matches('"').to_owned())
            })
        })
    {
        p.insert("$os_version".into(), v.into());
    }
    let lang = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|k| env::var(k).ok())
        .find(|v| !v.is_empty())
        .and_then(|v| locale(&v));
    #[cfg(target_os = "macos")]
    let lang = lang.or_else(|| {
        locale(&read_tool(
            "/usr/bin/defaults",
            &["read", "-g", "AppleLocale"],
        )?)
    });
    if let Some(v) = lang {
        p.insert("$locale".into(), v.into());
    }
    p
}
