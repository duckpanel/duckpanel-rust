use std::time::Duration;
use uuid::Uuid;
pub enum Answer {
    Retry,
    Drop,
    Success(Vec<u8>),
}
fn retry(status: u16) -> bool {
    matches!(status, 429 | 500..=599)
}
pub struct Transport {
    agent: ureq::Agent,
    endpoint: String,
    key: String,
}
impl Transport {
    pub fn new(endpoint: &str, key: &str, timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(timeout))
            .build()
            .into();

        Self {
            agent,
            endpoint: endpoint.trim_end_matches('/').into(),
            key: key.into(),
        }
    }
    pub fn should_retry(&self, body: &[u8]) -> bool {
        matches!(self.batch(body), Answer::Retry)
    }
    pub fn batch(&self, body: &[u8]) -> Answer {
        match self
            .agent
            .post(format!("{}/v1/batch", self.endpoint))
            .query("key", &self.key)
            .header("Content-Type", "text/plain")
            .send(body)
        {
            Ok(mut r) if r.status().is_success() => Answer::Success(
                r.body_mut()
                    .with_config()
                    .limit(65536)
                    .read_to_vec()
                    .unwrap_or_default(),
            ),
            Ok(r) if !retry(r.status().as_u16()) => Answer::Drop,
            _ => Answer::Retry,
        }
    }
    pub fn upload_retry(&self, id: &str, token: &str, content_type: &str, bytes: &[u8]) -> bool {
        match self
            .agent
            .put(format!("{}/v1/attachments/{id}", self.endpoint))
            .query("key", &self.key)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", content_type)
            .send(bytes)
        {
            Ok(r) => retry(r.status().as_u16()),
            Err(_) => true,
        }
    }
}
pub fn backoff(attempts: u32) -> Duration {
    let base = (1u32 << attempts.min(9)).min(300);
    let jitter = 0.8 + 0.4 * f64::from(Uuid::new_v4().as_bytes()[0]) / 255.;
    Duration::from_secs_f64(f64::from(base) * jitter)
}
