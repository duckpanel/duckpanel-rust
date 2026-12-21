use super::*;
use crate::{Client, Options};
use serde_json::json;

fn store() -> Store {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(uuid::Uuid::new_v4().to_string());
    Store::open(Some(dir), "hello").unwrap()
}
fn line(seq: u64) -> String {
    format!(
        "{}\n",
        json!({"seq":seq,"event":{"event":seq.to_string(),"distinct_id":"id","props":{},"time":1}})
    )
}
#[test]
fn journal_abort() {
    const CHILD: &str = "DUCKPANEL_JOURNAL_CHILD";
    let open = |dir| {
        Client::new(
            "hello",
            Options {
                endpoint: "http://127.0.0.1:0".into(),
                storage_directory: Some(dir),
                ..Default::default()
            },
        )
        .unwrap()
    };
    if let Some(dir) = env::var_os(CHILD) {
        let dir = PathBuf::from(dir);
        let c = open(dir.clone());
        // Prevent an eager snapshot from masking a missing journal write.
        fs::create_dir(dir.join("a430d84680aabd0b.tmp")).unwrap();
        c.track("before abort", Default::default(), None);
        std::process::abort();
    }
    let s = store();
    let dir = s.0.parent().unwrap();
    let status = std::process::Command::new(env::current_exe().unwrap())
        .arg("journal_abort")
        .env(CHILD, dir)
        .status()
        .unwrap();
    assert!(!status.success());
    fs::remove_dir(s.0.with_extension("tmp")).unwrap();
    assert_eq!(
        s.load(&|m| panic!("{m}")).unwrap().pending[0].event,
        "before abort"
    );
    let _client = open(dir.to_owned());
    assert_eq!(
        fs::metadata(s.0.with_extension("journal")).unwrap().len(),
        0
    );
    let q = s.load(&|m| panic!("{m}")).unwrap();
    assert_eq!(q.pending.len() + q.outbox.len(), 1);
}
#[test]
fn journal_replay() {
    let s = store();
    let mut old = serde_json::to_value(Queue::default()).unwrap();
    old.as_object_mut().unwrap().remove("journal_seq");
    fs::write(&s.0, old.to_string()).unwrap();
    assert_eq!(
        s.load(&|m| panic!("{m}")).unwrap().distinct_id,
        old["distinct_id"]
    );
    let journal = s.0.with_extension("journal");
    fs::write(&journal, line(1) + &line(2) + "{").unwrap();
    let q = s.load(&|m| panic!("{m}")).unwrap();
    assert_eq!(q.pending.len(), 2);
    fs::write(&s.0, serde_json::to_vec(&q).unwrap()).unwrap();
    fs::write(&journal, (1..=102).map(line).collect::<String>()).unwrap();
    let mut q = s.load(&|m| panic!("{m}")).unwrap();
    assert_eq!(q.pending.len(), 102);
    q.limit(100);
    assert_eq!(q.pending[0].event, "3");
    assert_eq!(serde_json::to_value(q).unwrap()["dropped"], 2);
}
#[test]
fn journal_warning() {
    let s = store();
    fs::write(
        s.0.with_extension("journal"),
        format!("{{}}\n{}{{", line(1)),
    )
    .unwrap();
    let warnings = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = warnings.clone();
    let _client = Client::new(
        "hello",
        Options {
            endpoint: "http://127.0.0.1:0".into(),
            storage_directory: Some(s.0.parent().unwrap().into()),
            logger: std::sync::Arc::new(move |m| log.lock().unwrap().push(m.to_owned())),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        *warnings.lock().unwrap(),
        ["duckpanel: unreadable journal entry"]
    );
}

#[test]
fn journal_read_failure_preserves_consent() {
    let s = store();
    let mut q = Queue::default();
    q.consent_out = Some(true);
    fs::write(&s.0, serde_json::to_vec(&q).unwrap()).unwrap();
    fs::create_dir(s.0.with_extension("journal")).unwrap();
    assert_eq!(s.load(&|_| {}).unwrap().consent_out, Some(true));
}

#[test]
fn torn_tail_failed_snapshot_restart() {
    let s = store();
    let journal = s.0.with_extension("journal");
    fs::write(&journal, line(1) + &line(2) + "{").unwrap();
    let tmp = s.0.with_extension("tmp");
    fs::create_dir(&tmp).unwrap();
    let client = Client::new(
        "hello",
        Options {
            storage_directory: Some(s.0.parent().unwrap().into()),
            endpoint: "http://127.0.0.1:0".into(),
            ..Default::default()
        },
    )
    .unwrap();
    client.track("new", Default::default(), None);
    drop(client);
    fs::remove_dir(tmp).unwrap();

    let restarted = Store::open(Some(s.0.parent().unwrap().into()), "hello").unwrap();
    let q = restarted.load(&|m| panic!("{m}")).unwrap();
    assert_eq!(
        q.pending
            .iter()
            .map(|e| e.event.as_str())
            .collect::<Vec<_>>(),
        ["1", "2", "new"]
    );
    restarted.save(&q).unwrap();
}

#[test]
fn torn_tail_before_successful_snapshot() {
    let s = store();
    let journal = s.0.with_extension("journal");
    fs::write(&journal, line(1) + "{").unwrap();
    let q = s.load(&|m| panic!("{m}")).unwrap();
    assert_eq!(fs::read_to_string(&journal).unwrap(), line(1));
    s.save(&q).unwrap();
    assert!(fs::read(journal).unwrap().is_empty());
}

#[test]
fn torn_tail_cut_failure_disables_appends() {
    let s = store();
    let journal = s.0.with_extension("journal");
    let original = line(1) + "{";
    fs::write(&journal, &original).unwrap();
    let permissions = fs::metadata(&journal).unwrap().permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&journal, readonly).unwrap();
    let warnings = std::cell::Cell::new(0);
    let q = s.load(&|_| warnings.set(warnings.get() + 1)).unwrap();
    fs::set_permissions(&journal, permissions).unwrap();
    assert_eq!(q.pending.len(), 1);
    for seq in 2..=3 {
        assert!(s.append(seq, &q.pending[0]).is_err());
    }
    assert_eq!(warnings.get(), 1);
    assert_eq!(fs::read_to_string(journal).unwrap(), original);
}
