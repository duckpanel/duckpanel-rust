use serde_json::Value;

pub fn measurements(client: &duckpanel::Client, storage: &tempfile::TempDir) -> Vec<Value> {
    // Ensure there is a batch even when no measurement was recorded.
    client.track("marker", Default::default(), None);
    client.start_flush();
    let mut events = batch_events(storage);
    assert_eq!(events.pop().unwrap()["event"], "marker");
    client.opt_out();
    events
}

pub fn batch_events(storage: &tempfile::TempDir) -> Vec<Value> {
    let path = storage
        .path()
        .read_dir()
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "json"))
        .unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let bytes: Vec<u8> = serde_json::from_value(saved["outbox"][0]["body"].clone()).unwrap();
    let batch: Value = serde_json::from_reader(flate2::read::GzDecoder::new(&bytes[..])).unwrap();
    batch["events"].as_array().unwrap().clone()
}
