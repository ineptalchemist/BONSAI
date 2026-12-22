//! Read-only open must reject a corrupt database cleanly, without panicking.

use std::path::PathBuf;

use bonsai_substrate::cas::Cas;
use bonsai_substrate::log::Log;
use serde_json::json;

fn temp_store(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("bonsai-rs-readonly-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create temp store");
    p
}

#[test]
fn open_readonly_rejects_corrupt_database_without_panicking() {
    let work = temp_store("corrupt");
    let db = work.join("log.db");
    // A valid SQLite magic header over a garbage body: SQLite opens it lazily,
    // so the corruption only surfaces when the schema is read.
    let mut bytes = b"SQLite format 3\0".to_vec();
    bytes.extend(std::iter::repeat_n(0xFFu8, 4096));
    std::fs::write(&db, &bytes).expect("write corrupt db");

    let result = std::panic::catch_unwind(|| Log::open_readonly(&db, Cas::local(work.join("cas"))))
        .expect("open_readonly must not panic on a corrupt database");
    assert!(
        result.is_err(),
        "open_readonly should reject a corrupt database"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn open_readonly_still_reads_a_good_store() {
    let work = temp_store("good");
    let cas = Cas::local(work.join("cas"));
    let db = work.join("log.db");
    {
        let mut log = Log::new(&db, cas.clone());
        log.append(
            &json!({ "type": "topic-create", "payload": { "id": "t1" } }),
            "human",
        );
    }
    let log = Log::open_readonly(&db, cas).expect("good store opens read-only");
    assert_eq!(log.events().len(), 1);
    assert!(log.verify());
    let _ = std::fs::remove_dir_all(&work);
}
