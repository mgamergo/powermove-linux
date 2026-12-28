//! Host date formatting behind a small platform seam.
#![cfg_attr(target_os = "linux", allow(dead_code))]

/// A moment as the host writes a short day and time ("Nov 14, 11:12 PM" on
/// macOS). Linux has no equivalent single system formatter in the app's GPUI
/// layer, so the Linux implementation is deliberately locale-neutral and
/// unambiguous: UTC in `YYYY-MM-DD HH:MM UTC` form. Product copy never treats
/// it as a locale-formatted string.
pub fn exact_time(at_ms: i64) -> String {
    exact_time_impl(at_ms)
}

#[cfg(target_os = "macos")]
fn exact_time_impl(at_ms: i64) -> String {
    use objc2_foundation::{NSDate, NSDateFormatter, NSString};
    let formatter = NSDateFormatter::new();
    formatter.setLocalizedDateFormatFromTemplate(&NSString::from_str("MMMdjmm"));
    formatter
        .stringFromDate(&NSDate::dateWithTimeIntervalSince1970(at_ms as f64 / 1000.))
        .to_string()
}

#[cfg(not(target_os = "macos"))]
fn exact_time_impl(at_ms: i64) -> String {
    let days = at_ms.div_euclid(86_400_000);
    let of_day = at_ms.rem_euclid(86_400_000);
    let (year, month, day) = civil(days);
    let hour = of_day / 3_600_000;
    let minute = of_day % 3_600_000 / 60_000;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian.
#[cfg(not(target_os = "macos"))]
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(all(test, not(target_os = "macos")))]
#[test]
fn linux_exact_time_is_locale_neutral_utc() {
    assert_eq!(exact_time(0), "1970-01-01 00:00 UTC");
    assert_eq!(exact_time(1_700_000_000_000), "2023-11-14 22:13 UTC");
}
