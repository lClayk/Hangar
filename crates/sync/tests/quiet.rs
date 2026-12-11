//! A damaged model is an error, not a panic report. A test binary of its own: it installs a panic
//! hook, which is the whole process's.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn a_model_rbx_binary_panics_on_is_an_error_the_panic_hook_never_sees() {
    let reports = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reports);
    std::panic::set_hook(Box::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    }));
    // A header, then an LZ4 chunk that decompresses to 5 bytes but claims 10, which rbx_binary
    // asserts against.
    let mut damaged = b"<roblox!\x89\xff\r\n\x1a\n\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec();
    damaged.extend(b"META\x06\0\0\0\x0a\0\0\0\0\0\0\0\x50abcde");
    assert_eq!(hangar_sync::read_binary(&damaged).err().as_deref(), Some("it is damaged or incomplete"));
    assert_eq!(reports.load(Ordering::SeqCst), 0, "a panic report reached the hook");
}
