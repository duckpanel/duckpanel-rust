use crate::wire::{self, Event};
use flate2::{Compression, write::GzEncoder};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Write},
    time::Instant,
};
use uuid::Uuid;

// Cache the JSON representation once so
// each save copies frozen batches without formatting individual bytes again.
#[derive(Deserialize)]
#[serde(transparent)]
pub struct FrozenBody {
    pub bytes: Vec<u8>,
    #[serde(skip)]
    json: std::sync::OnceLock<Box<serde_json::value::RawValue>>,
}

impl Serialize for FrozenBody {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.json
            .get_or_init(|| {
                serde_json::value::to_raw_value(&self.bytes).expect("byte arrays are valid JSON")
            })
            .serialize(serializer)
    }
}

#[derive(Serialize, Deserialize)]
pub struct Batch {
    pub body: std::sync::Arc<FrozenBody>,
    count: usize,
    pub attempts: u32,
    #[serde(skip, default = "Instant::now")]
    pub due: Instant,
    // Only file-backed logs can be recovered with a frozen retry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panic_logs: Vec<(String, i64)>,
    #[serde(skip)]
    pub attachment_ids: Vec<String>,
}
fn attachment_ids(event: &Event) -> impl Iterator<Item = String> + '_ {
    event
        .props
        .get("$attachments")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|a| Some(a.get("id")?.as_str()?.to_owned()))
}
fn draw_sample() -> f64 {
    // The low 53 bits exclude the UUID version and variant.
    const SCALE: u128 = 1 << 53;
    (Uuid::new_v4().as_u128() % SCALE) as f64 / SCALE as f64
}

fn load_sample<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    // Parse the original decimal so the draw round-trips exactly.
    let raw = <&serde_json::value::RawValue>::deserialize(d)?;
    Ok(raw
        .get()
        .parse::<f64>()
        .ok()
        .filter(|v| (0.0..1.0).contains(v))
        .unwrap_or_else(draw_sample))
}

#[derive(Serialize, Deserialize)]
pub struct Queue {
    #[serde(default = "draw_sample", deserialize_with = "load_sample")]
    pub sample: f64,
    #[serde(default)]
    pub journal_seq: u64,
    pub distinct_id: String,
    #[serde(default)]
    pub anon_id: String,
    #[serde(default)]
    pub registered: crate::Properties,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, String>,
    #[serde(default)]
    pub consent_out: Option<bool>,
    pub pending: VecDeque<Event>,
    pub outbox: VecDeque<Batch>,
    dropped: u64,
}
impl Default for Queue {
    fn default() -> Self {
        let id = Uuid::new_v4().to_string();
        Self {
            sample: draw_sample(),
            distinct_id: id.clone(),
            anon_id: id,
            ..Self::empty()
        }
    }
}
impl Queue {
    pub fn add_groups(&self, props: &mut crate::Properties) {
        if !self.groups.is_empty() {
            props.insert("$groups".into(), serde_json::json!(self.groups));
        }
    }
    pub fn empty() -> Self {
        Self {
            sample: 0.0,
            journal_seq: 0,
            distinct_id: String::new(),
            anon_id: String::new(),
            registered: Default::default(),
            groups: Default::default(),
            consent_out: None,
            pending: VecDeque::new(),
            outbox: VecDeque::new(),
            dropped: 0,
        }
    }
}
impl Queue {
    pub fn clear_work(&mut self) {
        self.pending.clear();
        self.outbox.clear();
        self.dropped = 0;
    }
    pub fn record_drop(&mut self) {
        self.dropped = self.dropped.saturating_add(1);
    }

    pub fn len(&self) -> usize {
        self.outbox
            .iter()
            .fold(self.pending.len(), |n, b| n.saturating_add(b.count))
    }
    pub fn complete(&mut self, body: &std::sync::Arc<FrozenBody>, retry: bool) -> bool {
        let Some(index) = self
            .outbox
            .iter()
            .position(|b| std::sync::Arc::ptr_eq(&b.body, body))
        else {
            return false;
        };
        if retry {
            let batch = &mut self.outbox[index];
            batch.due = Instant::now() + crate::transport::backoff(batch.attempts);
            batch.attempts = batch.attempts.saturating_add(1);
        } else {
            self.outbox.remove(index);
        }
        true
    }
    pub fn limit(&mut self, cap: usize) -> Vec<String> {
        let mut discarded = Vec::new();
        let mut total = self.len();
        while total > cap {
            let count = if let Some(batch) = self.outbox.pop_front() {
                discarded.extend(batch.attachment_ids);
                batch.count
            } else if let Some(event) = self.pending.pop_front() {
                discarded.extend(attachment_ids(&event));
                1
            } else {
                break;
            };
            self.dropped = self.dropped.saturating_add(count as u64);
            total = total.saturating_sub(count);
        }
        discarded
    }
    pub fn build(&mut self, size: usize, name: &'static str) {
        while !self.pending.is_empty() {
            let count = size.min(self.pending.len());
            let events = self.pending.make_contiguous();
            let id = Uuid::new_v4().to_string();
            // Event contains only JSON values and string keys.
            let bytes =
                wire::batch(&id, &events[..count], self.dropped, name).expect("JSON events");
            // Persist exact wire bytes across retries and restarts. If compression
            // fails, freeze the original JSON instead.
            let body = gzip(&bytes).unwrap_or(bytes);
            self.outbox.push_back(Batch {
                body: FrozenBody {
                    bytes: body,
                    json: Default::default(),
                }
                .into(),
                panic_logs: events[..count]
                    .iter()
                    .filter_map(|event| {
                        let id = event.log_id.as_ref()?;
                        attachment_ids(event)
                            .any(|listed| listed == *id)
                            .then(|| (id.clone(), event.time))
                    })
                    .collect(),
                attachment_ids: events[..count].iter().flat_map(attachment_ids).collect(),
                count,
                attempts: 0,
                due: Instant::now(),
            });
            self.pending.drain(..count);
            self.dropped = 0;
        }
    }
}

pub(crate) fn gzip(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(bytes)?;
    encoder.finish()
}
