//! Coarse Linux system facts. Never send raw procfs lines, user locale
//! strings, distribution identifiers, machine names or kernel build tags.
use std::fs;

pub fn chip() -> String {
    let cpu = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let vendor = cpu.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == "vendor_id").then_some(value.trim())
    });
    match vendor {
        Some("GenuineIntel") => format!("Intel {}", std::env::consts::ARCH),
        Some("AuthenticAMD") => format!("AMD {}", std::env::consts::ARCH),
        _ => std::env::consts::ARCH.into(),
    }
}

fn memory(path: &str, key: &str) -> u64 {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let kb = line
                    .strip_prefix(key)?
                    .trim()
                    .strip_suffix(" kB")?
                    .parse::<u64>()
                    .ok()?;
                kb.checked_mul(1024)
            })
        })
        .unwrap_or(0)
}

pub fn ram_bytes() -> u64 {
    memory("/proc/meminfo", "MemTotal:")
}

pub fn footprint() -> u64 {
    memory("/proc/self/status", "VmRSS:")
}

pub fn os_version() -> String {
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let mut parts = release.split('.').map(str::parse::<u16>);
    match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => format!("{major}.{minor}"),
        _ => "unknown".into(),
    }
}

fn locale_codes(value: &str) -> (String, String) {
    let base = value.split(['.', '@']).next().unwrap_or_default();
    let (language, region) = base.split_once('_').unwrap_or((base, ""));
    let code = |s: &str| s.len() == 2 && s.bytes().all(|c| c.is_ascii_alphabetic());
    if !code(language) {
        return Default::default();
    }
    let region = if code(region) {
        region.to_ascii_uppercase()
    } else {
        String::new()
    };
    (language.to_ascii_lowercase(), region)
}

pub fn locale() -> (String, String) {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .map(|value| locale_codes(&value))
        .unwrap_or_default()
}

pub fn thermal_state() -> u8 {
    // Use the hardware's own thresholds, which differ by device.
    let mut state = 0;
    for zone in fs::read_dir("/sys/class/thermal")
        .into_iter()
        .flatten()
        .flatten()
    {
        if !zone
            .file_name()
            .to_string_lossy()
            .starts_with("thermal_zone")
        {
            continue;
        }
        let read = |name: &str| fs::read_to_string(zone.path().join(name)).ok();
        let temp = |name: &str| read(name)?.trim().parse::<i32>().ok();
        let Some(current) = temp("temp") else {
            continue;
        };
        for index in 0..32 {
            let Some(threshold) = temp(&format!("trip_point_{index}_temp")) else {
                break;
            };
            if threshold <= 0 || current < threshold {
                continue;
            }
            let kind = read(&format!("trip_point_{index}_type")).unwrap_or_default();
            state = state.max(match kind.trim() {
                "critical" => 3,
                "hot" => 2,
                "passive" => 1,
                _ => 0,
            });
        }
    }
    state
}

pub fn on_battery() -> bool {
    fs::read_dir("/sys/class/power_supply")
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            fs::read_to_string(entry.path().join("status")).is_ok_and(|v| v.trim() == "Discharging")
        })
}

pub fn boot_time() -> Option<f64> {
    fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.parse::<u64>().ok())
        .map(|seconds| seconds as f64)
}

fn start_ticks(stat: &str) -> Option<u64> {
    // comm (field 2) can include spaces and parentheses. The tail begins at
    // field 3, and starttime (field 22) counts clock ticks since boot.
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

pub fn process_start() -> Option<f64> {
    let ticks = start_ticks(&fs::read_to_string("/proc/self/stat").ok()?)?;
    // SAFETY: sysconf only queries a constant and takes no pointers.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hz <= 0 {
        return None;
    }
    Some(boot_time()? + ticks as f64 / hz as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_only_returns_language_and_country_codes() {
        assert_eq!(
            locale_codes("en_IN.UTF-8@custom"),
            ("en".into(), "IN".into())
        );
        assert_eq!(locale_codes("private_user@host"), Default::default());
        assert_eq!(locale_codes("C.UTF-8"), Default::default());
    }

    #[test]
    fn linux_facts_use_bounded_system_values() {
        assert_eq!(
            start_ticks("10 (a) b) R 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23"),
            Some(22)
        );
        assert!(ram_bytes() > 0);
        assert!(footprint() > 0);
        assert!(process_start().unwrap() >= boot_time().unwrap());
        assert!(os_version().contains('.'));
    }
}
