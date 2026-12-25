const COMMANDS: &[&str] = &[
    "time",
    "time_end",
    "screen",
    "route",
    "route_name",
    "screen_load",
    "painted",
    "track",
    "group",
    "identify",
    "register",
    "set_user_properties",
    "set_once",
    "increment",
    "reset",
    "opt_in",
    "opt_out",
    "has_opted_out",
    "flush",
    "capture_error",
];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).build();
}
