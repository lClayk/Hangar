//! The file watcher: real file system events, debounced.

use std::sync::mpsc;
use std::time::Duration;

use hangar_sync::Watcher;

#[test]
fn changes_arrive_in_batches_without_ignored_writes() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::path::absolute(dir.path()).unwrap();
    let (tx, rx) = mpsc::channel();
    let watcher = Watcher::new(vec![root.clone()], move |paths| {
        let _ = tx.send(paths);
    })
    .unwrap();
    let (ours, theirs) = (root.join("ours.luau"), root.join("theirs.luau"));
    watcher.ignore_next_write(&ours);
    std::fs::write(&ours, "return 1").unwrap();
    std::fs::write(&theirs, "return 2").unwrap();
    let mut seen = Vec::new();
    while !seen.contains(&theirs) {
        let batch = rx.recv_timeout(Duration::from_secs(5)).expect("a change arrives");
        seen.extend(batch);
    }
    assert!(!seen.contains(&ours), "{seen:?}");
}
