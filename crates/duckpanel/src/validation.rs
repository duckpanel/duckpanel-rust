use serde_json::{Map, Value};

pub(crate) fn validate_track(name: &str, merged: &Map<String, Value>) -> Result<(), &'static str> {
    if name == "$error" {
        return Err("duckpanel: $error is the SDK's own report name, ignored");
    }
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
