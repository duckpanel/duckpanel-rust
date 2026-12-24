use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Event {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_id: Option<String>,
    pub event: String,
    pub time: i64,
    pub distinct_id: String,
    pub props: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_days: Option<u32>,
}

#[derive(Serialize)]
struct Sdk {
    name: &'static str,
    version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    dropped: Option<u64>,
}

#[derive(Serialize)]
struct WireEvent<'a> {
    event: &'a str,
    time: i64,
    distinct_id: &'a str,
    props: &'a Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl_days: Option<u32>,
}

#[derive(Serialize)]
struct Batch<'a> {
    batch_id: &'a str,
    sdk: Sdk,
    events: Vec<WireEvent<'a>>,
}

// The queue supplies its UUID and selected slice. Freeze these bytes for retries.
pub(crate) fn batch(
    batch_id: &str,
    events: &[Event],
    dropped: u64,
    name: &'static str,
) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&Batch {
        batch_id,
        sdk: Sdk {
            name,
            version: crate::SDK_VERSION,
            dropped: (dropped > 0).then_some(dropped),
        },
        events: events
            .iter()
            .map(|e| WireEvent {
                event: &e.event,
                time: e.time,
                distinct_id: &e.distinct_id,
                props: &e.props,
                ttl_days: e.ttl_days,
            })
            .collect(),
    })
}
