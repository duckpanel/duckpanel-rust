use duckpanel::{
    Properties, ServerClient, ServerContext, ServerOptions, ServerTimer, TrackOptions,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
struct Adapter {
    clock: Arc<Mutex<f64>>,
    timers: HashMap<String, ServerTimer>,
    client: Option<ServerClient>,
    contexts: HashMap<String, ServerContext>,
}

fn main() -> io::Result<()> {
    let hello = json!({"hello":{"sdk":duckpanel::SDK_NAME,"version":duckpanel::SDK_VERSION,"contract":"1.3","capabilities":["server","context","instances","exceptions","await_flush","gzip","release_on_events","groups"],"skips":{}}});
    println!("{hello}");
    let mut handle = Adapter::default();
    for line in io::stdin().lines() {
        let command: Value = match serde_json::from_str(&line?) {
            Ok(c) => c,
            Err(e) => {
                println!("{}", json!({"id":null,"ok":false,"error":e.to_string()}));
                continue;
            }
        };
        let id = &command["id"];
        let response = match execute(&command, &mut handle) {
            Ok(value) => json!({"id":id,"ok":true,"value":value}),
            Err(error) => json!({"id":id,"ok":false,"error":error}),
        };
        println!("{response}");
        if command["cmd"] == "close" {
            break;
        }
    }
    Ok(())
}

fn warning(line: &str) {
    println!("{}", json!({"warning":line}));
}

fn options(v: &Value, clock: Arc<Mutex<f64>>) -> Result<ServerOptions, &'static str> {
    let mut o = ServerOptions {
        endpoint: decode::<Option<String>>(&v["endpoint"])?.unwrap_or_default(),
        logger: Arc::new(warning),
        monotonic_clock: Some(Arc::new(move || *clock.lock().unwrap())),
        ttl: v.get("ttl").cloned(),
        environment: v["environment"].as_str().map(String::from),
        release: v["release"].as_str().map(String::from),
        ..ServerOptions::default()
    };
    if let Some(n) = v.get("flush_at") {
        o.flush_at = decode(n)?;
    }
    if let Some(n) = v.get("max_queued_events") {
        o.max_queued_events = decode(n)?;
    }
    if let Some(n) = v.get("flush_interval_ms") {
        o.flush_interval = Duration::from_millis(decode(n)?);
    }
    if let Some(b) = v.get("capture_errors") {
        o.capture_errors = decode(b)?;
    }
    if let Some(n) = v.get("shutdown_timeout_ms") {
        o.shutdown_timeout_ms = decode(n)?;
    }
    if let Some(p) = v.get("default_props") {
        o.default_props = decode(p)?;
    }
    Ok(o)
}

fn decode<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, &'static str> {
    serde_json::from_value(v.clone()).map_err(|_| "incorrect argument type")
}

fn execute(c: &Value, adapter: &mut Adapter) -> Result<Value, &'static str> {
    let string = |k: &str| c[k].as_str().ok_or("expected string");
    let props = |k: &str| -> Result<Properties, _> {
        c.get(k)
            .map(decode)
            .transpose()
            .map(Option::unwrap_or_default)
    };
    let cmd = string("cmd")?;
    let opts = &c["options"];
    match cmd {
        "endpoint" => {
            return Ok(json!(
                duckpanel::resolve_endpoint(c.get("endpoint"))
                    .inspect_err(|message| warning(message))
                    .ok()
            ));
        }
        "init" => {
            adapter.client =
                ServerClient::init(string("key")?, options(opts, adapter.clock.clone())?);
            return Ok(Value::Null);
        }
        "ttl_days" => {
            return Ok(json!(duckpanel::ttl_days(
                &c["ttl"],
                decode(&c["time_ms"])?
            )));
        }
        "clock" => {
            *adapter.clock.lock().unwrap() += decode::<f64>(&c["advance_ms"])?;
            return Ok(Value::Null);
        }
        "close" => {
            adapter.timers.clear();
            adapter.contexts.clear();
            adapter.client.take();
            return Ok(Value::Null);
        }
        "time" | "time_end" | "context" | "group" | "track" | "set" | "set_once" | "add"
        | "capture_error" | "flush" | "shutdown" => {}
        _ => return Err("unsupported command"),
    }
    let Some(client) = ServerClient::current(warning) else {
        return Ok(Value::Null);
    };
    let id = c.get("distinct_id").cloned();
    let bound = c["context"]
        .as_str()
        .map(|key| adapter.contexts.get(key).ok_or("unknown context"))
        .transpose()?;
    let request = || match bound {
        Some(ctx) => match &id {
            Some(value) => ctx.with_id(value.clone()),
            None => ctx.clone(),
        },
        None => client.context(c["distinct_id"].clone(), Properties::new()),
    };
    match cmd {
        "context" => {
            let key = adapter.contexts.len().to_string();
            adapter.contexts.insert(
                key.clone(),
                client.context(c["distinct_id"].clone(), props("props")?),
            );
            return Ok(Value::String(key));
        }
        "time" => {
            let Some(timer) = request().time(string("name")?) else {
                return Ok(Value::Null);
            };
            let key = adapter.timers.len().to_string();
            adapter.timers.insert(key.clone(), timer);
            return Ok(Value::String(key));
        }
        "time_end" => adapter
            .timers
            .get(string("timer")?)
            .ok_or("unknown timer")?
            .end(props("props")?),
        "group" => {
            let Ok(properties) = c.get("props").map(decode).transpose() else {
                warning("duckpanel: group properties must be an object");
                return Ok(Value::Null);
            };
            request().group(
                c["type"].as_str().unwrap_or_default(),
                c["group_id"].as_str().unwrap_or_default(),
                properties,
            );
        }
        "track" => request().track(
            string("event")?,
            props("props")?,
            TrackOptions {
                groups: opts.get("groups").and_then(|v| {
                    decode(v)
                        .map_err(|_| warning("duckpanel: invalid groups option"))
                        .ok()
                }),
                time: opts.get("time").map(decode).transpose()?,
                ttl: opts.get("ttl").cloned(),
            },
        ),
        "set" => request().set_user_properties(props("props")?),
        "set_once" => request().set_once(props("props")?),
        "add" => {
            let ctx = request();
            for (name, value) in props("props")? {
                ctx.increment(&name, Some(decode(&value)?));
            }
        }
        "capture_error" => {
            let err = io::Error::other(string("message")?.to_owned());
            if bound.is_some() {
                request().capture_error(&err, Properties::new());
            } else {
                client.capture_error(id, &err, props("context")?);
            }
        }
        "flush" => {
            client.flush();
        }
        "shutdown" => {
            client.shutdown();
        }
        _ => unreachable!(),
    }
    Ok(Value::Null)
}
