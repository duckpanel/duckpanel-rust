use super::*;
use std::fs;

fn client() -> (Client, PathBuf) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(uuid::Uuid::new_v4().to_string());
    let c = Client::new(
        "hello",
        Options {
            flush_at: 500,
            endpoint: "http://127.0.0.1:0".into(),
            storage_directory: Some(dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    (c, dir)
}

#[test]
fn snapshot_burst() {
    let (c, dir) = client();
    c.hold_worker(true);
    let writes = &c.shared().store.as_ref().unwrap().2;
    writes.snapshots.lock().unwrap().clear();
    for _ in 0..2000 {
        c.track("test", Properties::new(), None);
    }
    let snapshots = writes.snapshots.lock().unwrap().clone();
    assert_eq!(
        writes.appends.load(std::sync::atomic::Ordering::Relaxed),
        2000
    );
    assert!(snapshots.len() <= 8, "{} snapshots", snapshots.len());
    let caller = thread::current().id();
    assert_eq!(
        snapshots
            .into_iter()
            .filter_map(|(id, seq)| (id == caller).then_some(seq))
            .collect::<Vec<_>>(),
        [500, 1000, 1500, 2000]
    );
    c.hold_worker(false);
    drop(c);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn snapshot_deadline() {
    let (c, dir) = client();
    let journal = dir.join("a430d84680aabd0b.journal");
    let start = Instant::now();
    c.track("test", Properties::new(), None);
    assert!(fs::metadata(&journal).unwrap().len() > 0);
    while fs::metadata(&journal).unwrap().len() > 0 {
        assert!(start.elapsed() < Duration::from_secs(1));
        thread::sleep(Duration::from_millis(5));
    }
    let q: Queue =
        serde_json::from_slice(&fs::read(journal.with_extension("json")).unwrap()).unwrap();
    assert_eq!(q.pending.len(), 1);
    drop(c);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn snapshot_immediate() {
    let (c, dir) = client();
    let shared = c.0.0.clone();
    let count = || {
        shared
            .store
            .as_ref()
            .unwrap()
            .2
            .snapshots
            .lock()
            .unwrap()
            .len()
    };
    let initial = count();
    c.identify("id");
    assert_eq!(count(), initial + 1);
    c.register(Properties::new());
    assert_eq!(count(), initial + 2);
    c.reset();
    assert_eq!(count(), initial + 3);
    c.opt_out();
    assert_eq!(count(), initial + 4);
    c.opt_in();
    assert_eq!(count(), initial + 5);
    c.flush();
    assert_eq!(count(), initial + 6);
    drop(c);
    assert_eq!(count(), initial + 7);
    fs::remove_dir_all(dir).unwrap();
}
