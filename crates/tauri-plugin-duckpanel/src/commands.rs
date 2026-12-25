use duckpanel::Client;
use serde_json::Value;
use tauri::State;

#[tauri::command]
pub async fn flush(client: State<'_, Client>) -> Result<bool, ()> {
    let client = client.inner().clone();
    tauri::async_runtime::spawn_blocking(move || client.flush())
        .await
        .map_err(|_| ())
}

// Read the body directly so malformed JS values never reject the IPC promise.
fn args<'a>(request: &'a tauri::ipc::Request<'_>) -> &'a Value {
    match request.body() {
        tauri::ipc::InvokeBody::Json(body) => body,
        _ => &Value::Null,
    }
}
#[tauri::command]
pub fn track(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    let a = args(&request);
    client.track(
        a["event"].as_str().unwrap_or_default(),
        a["props"].as_object().cloned().unwrap_or_default(),
        a.get("ttl").cloned(),
    );
}
#[tauri::command]
pub fn group(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    let a = args(&request);
    let kind = a["type"].as_str().unwrap_or_default();
    client.group_value(kind, &a["groupId"], a.get("props"));
}
#[tauri::command]
pub fn identify(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    client.identify(args(&request)["userId"].as_str().unwrap_or_default());
}
#[tauri::command]
pub fn increment(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    let a = args(&request);
    let by = a.get("by").map(|v| v.as_f64().unwrap_or(f64::NAN));
    if let Some(name) = a["name"].as_str() {
        client.increment(name, by);
    }
}
#[tauri::command]
pub fn register(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    if let Some(props) = args(&request)["props"].as_object() {
        client.register(props.clone());
    }
}
#[tauri::command]
pub fn set_user_properties(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    if let Some(props) = args(&request)["props"].as_object() {
        client.set_user_properties(props.clone());
    }
}
#[tauri::command]
pub fn set_once(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    if let Some(props) = args(&request)["props"].as_object() {
        client.set_once(props.clone());
    }
}
#[tauri::command]
pub fn reset(client: State<'_, Client>) {
    client.reset();
}
#[tauri::command]
pub fn opt_in(client: State<'_, Client>) {
    client.opt_in();
}
#[tauri::command]
pub fn opt_out(client: State<'_, Client>) {
    client.opt_out();
}
#[tauri::command]
pub fn has_opted_out(client: State<'_, Client>) -> bool {
    client.has_opted_out()
}

#[tauri::command]
pub fn capture_error(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    let a = args(&request);
    let capture = if a["unhandled"] == true {
        Client::capture_unhandled_with
    } else {
        Client::capture_error_with
    };
    capture(
        &client,
        a["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("Error"),
        a["message"].as_str().unwrap_or_default(),
        super::stack::parse(a["stack"].as_str().unwrap_or_default()),
        a["context"].as_object().cloned().unwrap_or_default(),
    );
}

#[tauri::command]
pub fn time(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    if let Some(name) = args(&request)["name"].as_str() {
        client.time(name);
    }
}

#[tauri::command]
pub fn time_end(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    let a = args(&request);
    if let Some(name) = a["name"].as_str() {
        match a.get("props") {
            None => client.time_end(name, Default::default()),
            Some(Value::Object(props)) => client.time_end(name, props.clone()),
            _ => {}
        }
    }
}

#[tauri::command]
pub fn screen(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    if let Some(name) = args(&request)["name"].as_str() {
        client.screen(name);
    }
}

#[tauri::command]
pub fn route(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    if let Some(path) = args(&request)["path"].as_str() {
        client.screen(&duckpanel::route_name(path));
    }
}

#[tauri::command]
pub fn route_name(request: tauri::ipc::Request<'_>) -> String {
    args(&request)["route"]
        .as_str()
        .map(duckpanel::route_name)
        .unwrap_or_default()
}

#[tauri::command]
pub fn screen_load(client: State<'_, Client>, request: tauri::ipc::Request<'_>) {
    if let Some(ms) = args(&request)["duration_ms"].as_f64() {
        client.record_screen_load(ms);
    }
}

#[derive(Default)]
pub struct Painted(std::sync::atomic::AtomicBool);

#[tauri::command]
pub fn painted(client: State<'_, Client>, seen: State<'_, Painted>) {
    if !seen.0.swap(true, std::sync::atomic::Ordering::Relaxed) {
        client.record_app_start(client.monotonic_ms(), false);
    }
}
