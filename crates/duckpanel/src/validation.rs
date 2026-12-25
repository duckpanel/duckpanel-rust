use serde_json::{Map, Value};

pub(crate) fn drop_reserved(props: &mut Map<String, Value>, logger: &dyn Fn(&str)) {
    if let Some(message) = remove_reserved(props) {
        logger(message);
    }
}

pub(crate) fn remove_reserved(props: &mut Map<String, Value>) -> Option<&'static str> {
    let before = props.len();
    for key in [
        "$session_start",
        "$groups",
        "$referrer_host",
        "$utm_source",
        "$utm_medium",
        "$utm_campaign",
        "$utm_term",
        "$utm_content",
    ] {
        props.remove(key);
    }
    (props.len() != before).then_some("duckpanel: reserved properties dropped")
}

const RESERVED_EVENTS: &[(&str, &str)] = &[
    (
        "$group_set",
        "duckpanel: $group_set is the SDK's own event name, ignored",
    ),
    (
        "$error",
        "duckpanel: $error is the SDK's own report name, ignored",
    ),
    (
        "$timing",
        "duckpanel: $timing is the SDK's own event name, ignored",
    ),
    (
        "$app_start",
        "duckpanel: $app_start is the SDK's own event name, ignored",
    ),
    (
        "$screen_load",
        "duckpanel: $screen_load is the SDK's own event name, ignored",
    ),
    (
        "$web_vitals",
        "duckpanel: $web_vitals is the SDK's own event name, ignored",
    ),
    (
        "$hang",
        "duckpanel: $hang is the SDK's own event name, ignored",
    ),
    (
        "$frame_stats",
        "duckpanel: $frame_stats is the SDK's own event name, ignored",
    ),
    (
        "$network_stats",
        "duckpanel: $network_stats is the SDK's own event name, ignored",
    ),
];

pub(crate) fn validate_track(name: &str, merged: &Map<String, Value>) -> Result<(), &'static str> {
    check_reserved_event(name)?;
    validate_event(name, merged)
}

pub(crate) fn check_reserved_event(name: &str) -> Result<(), &'static str> {
    if let Some((_, warning)) = RESERVED_EVENTS.iter().find(|(event, _)| *event == name) {
        return Err(warning);
    }
    Ok(())
}

pub(crate) fn validate_event(name: &str, merged: &Map<String, Value>) -> Result<(), &'static str> {
    if name.is_empty() || name.chars().nth(255).is_some() {
        return Err("duckpanel: event name must contain 1 to 255 characters; event dropped");
    }
    if merged.len() > 255 {
        return Err("duckpanel: more than 255 properties; event dropped");
    }
    for value in merged.values() {
        if too_deep(value, 3) {
            return Err("duckpanel: property value exceeds depth 3; event dropped");
        }
        let bytes = serde_json::to_vec(value)
            .map_err(|_| "duckpanel: properties cannot be encoded as JSON; event dropped")?;
        if bytes.len() > 8192 {
            return Err("duckpanel: property value exceeds 8192 bytes; event dropped");
        }
    }
    Ok(())
}

fn too_deep(value: &Value, left: u8) -> bool {
    match value {
        Value::Array(a) => left == 0 || a.iter().any(|v| too_deep(v, left - 1)),
        Value::Object(o) => left == 0 || o.values().any(|v| too_deep(v, left - 1)),
        _ => false,
    }
}
