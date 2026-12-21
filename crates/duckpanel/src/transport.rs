use std::time::Duration;
use uuid::Uuid;
pub struct Transport {
    agent: ureq::Agent,
    url: String,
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
        let url = format!("{}/v1/batch", endpoint.trim_end_matches('/'));
        Self {
            agent,
            url,
            key: key.into(),
        }
    }
    pub fn should_retry(&self, body: &[u8]) -> bool {
        match self
            .agent
            .post(&self.url)
            .query("key", &self.key)
            .header("Content-Type", "text/plain")
            .send(body)
        {
            Ok(r) => matches!(r.status().as_u16(), 429 | 500..=599),
            Err(_) => true,
        }
    }
}
pub fn backoff(attempts: u32) -> Duration {
    let base = (1u32 << attempts.min(9)).min(300);
    let jitter = 0.8 + 0.4 * f64::from(Uuid::new_v4().as_bytes()[0]) / 255.;
    Duration::from_secs_f64(f64::from(base) * jitter)
}
