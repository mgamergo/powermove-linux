//! Process-wide counters shared by the native benchmark programs.
use std::{io, mem::MaybeUninit, time::Duration};

pub struct ProcessUsage {
    pub cpu: Duration,
    pub context_switches: u64,
    pub peak_rss_bytes: u64,
}

impl ProcessUsage {
    pub fn read() -> io::Result<Self> {
        let mut usage = MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: getrusage initializes the native structure on success.
        let usage = unsafe {
            if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            usage.assume_init()
        };
        let time = |t: libc::timeval| {
            Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64)
        };
        // Darwin reports bytes. Linux and the BSDs report KiB.
        let rss_unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
        Ok(Self {
            cpu: time(usage.ru_utime) + time(usage.ru_stime),
            context_switches: usage.ru_nvcsw as u64 + usage.ru_nivcsw as u64,
            peak_rss_bytes: usage.ru_maxrss as u64 * rss_unit,
        })
    }

    pub fn peak_rss_mib(&self) -> f64 {
        self.peak_rss_bytes as f64 / super::MIB as f64
    }
}

#[cfg(test)]
#[test]
fn process_counters_include_this_process() {
    let first = ProcessUsage::read().unwrap();
    let second = ProcessUsage::read().unwrap();
    assert!(second.cpu >= first.cpu);
    assert!(second.context_switches >= first.context_switches);
    assert!(second.peak_rss_bytes >= first.peak_rss_bytes);
    assert!(second.peak_rss_mib() > 0.);
}
