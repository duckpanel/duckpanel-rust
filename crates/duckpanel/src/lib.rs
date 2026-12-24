#![deny(unsafe_code)]
#[cfg(duckpanel_native)]
#[allow(unsafe_code)]
mod native;
#[cfg(duckpanel_native)]
#[allow(dead_code)]
mod stack;
pub const SDK_NAME: &str = "rust";
pub const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    #[test]
    fn sdk_identity() {
        assert_eq!(super::SDK_NAME, "rust");
        assert_eq!(super::SDK_VERSION, "0.1.0");
    }
}

mod client;
#[doc(hidden)]
pub use client::{CallTimer, PerformanceKind, Screenshot, ScreenshotRequest, fit_screenshot};
#[doc(hidden)]
pub use naming::endpoint_name;
#[cfg(test)]
mod contract_tests;
#[cfg(test)]
mod delivery_tests;
mod naming;
pub use naming::route_name;
mod queue;
mod storage;
mod transport;
mod ttl;
mod validation;
mod wire;
pub use client::{
    AttachOn, AttachmentInfo, AttachmentKind, BeforeAttachment, Client, LogWriter, MonotonicClock,
    Options, PerformanceOptions, Properties, StackFrame, current, init,
};

mod auto;

/// Convert a lifetime at a UTC timestamp before applying the event cap.
pub fn ttl_days(value: &serde_json::Value, time_ms: i64) -> Option<u32> {
    ttl::Ttl::parse(value).map(|ttl| ttl.days_at(time_ms))
}
pub use client::server::{
    ServerClient, ServerContext, ServerOptions, ServerTimer, ShutdownReport, TrackOptions,
};

#[test]
fn endpoint_cases() {
    use serde_json::json;
    assert_eq!(DEFAULT_ENDPOINT, "https://ingest.duckpanel.io");
    for v in [None, Some(json!(null)), Some(json!("")), Some(json!("   "))] {
        assert_eq!(resolve_endpoint(v.as_ref()), Ok(DEFAULT_ENDPOINT));
    }
    for (input, expected) in [
        ("https://ingest.acme.dev", "https://ingest.acme.dev"),
        ("https://ingest.acme.dev///", "https://ingest.acme.dev"),
        (
            "http://localhost:8090/duckpanel/",
            "http://localhost:8090/duckpanel",
        ),
    ] {
        assert_eq!(resolve_endpoint(Some(&json!(input))), Ok(expected));
    }
    for v in [
        json!("ftp://x.example"),
        json!("x.example"),
        json!("https://x.example/?a=1"),
        json!("https://x.example/#f"),
        json!(42),
    ] {
        assert_eq!(
            resolve_endpoint(Some(&v)),
            Err(
                "duckpanel: invalid endpoint; expected an http(s) base URL without query or fragment"
            )
        );
    }
}

pub const DEFAULT_ENDPOINT: &str = "https://ingest.duckpanel.io";

/// Resolve a configuration value without starting a client or making requests.
pub fn resolve_endpoint(value: Option<&serde_json::Value>) -> Result<&str, &'static str> {
    const INVALID: &str =
        "duckpanel: invalid endpoint; expected an http(s) base URL without query or fragment";
    let raw = match value {
        None | Some(serde_json::Value::Null) => return Ok(DEFAULT_ENDPOINT),
        Some(v) => v.as_str().ok_or(INVALID)?,
    };
    if raw.trim().is_empty() {
        return Ok(DEFAULT_ENDPOINT);
    }
    let (_, rest) = raw.split_once("://").ok_or(INVALID)?;
    if rest.starts_with('/')
        || raw.contains(['?', '#', '\\'])
        || raw.contains(char::is_whitespace)
        || raw.contains(char::is_control)
    {
        return Err(INVALID);
    }
    let url = url::Url::parse(raw).map_err(|_| INVALID)?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(INVALID);
    }
    Ok(raw.trim_end_matches('/'))
}
mod pixels;
pub use pixels::{Rect, Regions, encode_screenshot};

#[cfg(all(test, duckpanel_native, target_os = "macos"))]
mod native_tests;

#[cfg(all(debug_assertions, duckpanel_native))]
#[doc(hidden)]
pub use native::fault_between_writes;
#[cfg(duckpanel_native)]
#[doc(hidden)]
pub use native::trigger_crash;
#[cfg(duckpanel_native)]
#[doc(hidden)]
pub use native::{NativeStack, ThreadHandle, sample};

// Where no native sampler exists the watchdog calls compile and do nothing.
#[cfg(not(duckpanel_native))]
mod no_native {
    #[doc(hidden)]
    pub struct ThreadHandle(());
    impl ThreadHandle {
        pub fn current() -> Self {
            Self(())
        }
    }
    #[doc(hidden)]
    pub struct NativeStack(());
    #[doc(hidden)]
    pub fn sample(_: &ThreadHandle) -> Option<NativeStack> {
        None
    }
}
#[cfg(not(duckpanel_native))]
#[doc(hidden)]
pub use no_native::{NativeStack, ThreadHandle, sample};
