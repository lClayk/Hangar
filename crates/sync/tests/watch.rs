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

/// Each Studio tool call settles first, so it must be both certain and quick.
#[test]
fn settling_delivers_every_change_made_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::path::absolute(dir.path()).unwrap();
    let (tx, rx) = mpsc::channel();
    let watcher = Watcher::new(vec![root.clone()], move |paths| {
        let _ = tx.send(paths);
    })
    .unwrap();
    // Another file rewritten all the while keeps the watcher's threads busy.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let noise = std::thread::spawn({
        let (noisy, stop) = (root.join("tool.log"), stop.clone());
        move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                std::fs::write(&noisy, "tick").unwrap();
            }
        }
    });
    let mut late = Vec::new();
    for n in 0..if cfg!(windows) { 500 } else { 20 } {
        let file = root.join(format!("Edit{}.luau", n % 7));
        std::fs::write(&file, format!("return {n}")).unwrap();
        watcher.settle();
        if !rx.try_iter().flatten().any(|path: std::path::PathBuf| path == file) {
            late.push(n);
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    noise.join().unwrap();
    assert!(late.is_empty(), "{late:?}");
}

#[test]
fn a_file_rewritten_nonstop_does_not_hold_back_other_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::path::absolute(dir.path()).unwrap();
    let (tx, rx) = mpsc::channel();
    let _watcher = Watcher::new(vec![root.clone()], move |paths| {
        let _ = tx.send(paths);
    })
    .unwrap();
    let (noisy, edit) = (root.join("tool.log"), root.join("Edit.luau"));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let noise = std::thread::spawn({
        let (noisy, stop) = (noisy.clone(), stop.clone());
        move || {
            for n in 0.. {
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                std::fs::write(&noisy, format!("tick {n}")).unwrap();
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    });
    std::thread::sleep(Duration::from_millis(200));
    let at = std::time::Instant::now();
    std::fs::write(&edit, "return 1").unwrap();
    let mut seen = false;
    while !seen && at.elapsed() < Duration::from_secs(5) {
        seen = rx.recv_timeout(Duration::from_secs(5)).is_ok_and(|batch| batch.contains(&edit));
    }
    let waited = at.elapsed();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    noise.join().unwrap();
    assert!(seen && waited < Duration::from_secs(2), "the edit arrived after {waited:?}");
}

#[cfg(unix)]
#[test]
fn a_folder_whose_times_or_attributes_change_is_not_a_change() {
    // Windows reports a folder as modified whenever an entry in it is made, deleted or renamed (its
    // last write time changes); a folder in a batch reads everything under it again. Its entries'
    // own changes arrive as theirs.
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = std::path::absolute(dir.path()).unwrap();
    let sub = root.join("Sub");
    std::fs::create_dir(&sub).unwrap();
    let (tx, rx) = mpsc::channel();
    let _watcher = Watcher::new(vec![root.clone()], move |paths| {
        let _ = tx.send(paths);
    })
    .unwrap();
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = sub.join("New.luau");
    std::fs::write(&file, "return 1").unwrap();
    let mut seen = Vec::new();
    while !seen.contains(&file) {
        seen.extend(rx.recv_timeout(Duration::from_secs(5)).expect("the new file arrives"));
    }
    std::thread::sleep(Duration::from_millis(200));
    seen.extend(rx.try_iter().flatten());
    assert!(!seen.contains(&sub), "{seen:?}");
}
