//! Linux GPU tests can exhaust driver memory by creating a device and shader
//! pipelines per test thread, even when the rendered images are tiny.

#[cfg(target_os = "linux")]
use std::{fs::File, path::PathBuf, sync::Mutex};

#[cfg(target_os = "linux")]
static LOCAL: Mutex<()> = Mutex::new(());

#[must_use = "hold the guard until the test's GPU resources have dropped"]
pub struct Guard {
    #[cfg(target_os = "linux")]
    _session: Option<File>,
    #[cfg(target_os = "linux")]
    _local: std::sync::MutexGuard<'static, ()>,
}

/// Acquire once per test, before creating any renderers. Some fixtures
/// deliberately keep multiple devices alive to compare their outputs.
pub fn acquire() -> Guard {
    #[cfg(target_os = "linux")]
    {
        // A failed assertion doesn't invalidate the next fixture's device.
        let local = LOCAL.lock().unwrap_or_else(|err| err.into_inner());
        let session = session_lock_file().inspect(|file| {
            file.lock().expect("lock the Linux GPU test slot");
        });
        Guard {
            _session: session,
            _local: local,
        }
    }
    #[cfg(not(target_os = "linux"))]
    Guard {}
}

#[cfg(target_os = "linux")]
fn session_lock_file() -> Option<File> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    if !dir.is_absolute() {
        return None;
    }
    // Keep the same inode for waiting processes. Closing the descriptor
    // releases the slot, including when the test process crashes.
    Some(
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("powermove-gpu-tests.lock"))
            .expect("open the Linux GPU test slot in XDG_RUNTIME_DIR"),
    )
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn guard_excludes_other_tests_until_drop() {
    let guard = acquire();
    assert!(matches!(
        LOCAL.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    ));
    if let Some(other) = session_lock_file() {
        assert!(matches!(
            other.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
    }
    drop(guard);
    assert!(LOCAL.try_lock().is_ok());
}
