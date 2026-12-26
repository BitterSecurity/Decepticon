//! Checkpoint timestamps: microseconds since the epoch and their ISO 8601 form.

/// `datetime.now(timezone.utc).isoformat()`.
pub fn utc_now_iso() -> String {
    iso_from_micros(now_micros())
}

/// Microseconds since the epoch.
pub fn now_micros() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros() as u64
}

/// `datetime.fromtimestamp(us / 1e6, timezone.utc).isoformat()`.
pub fn iso_from_micros(us: u64) -> String {
    let d = std::time::Duration::from_micros(us);
    let secs = d.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    // isoformat() prints the fraction only when there are microseconds
    let frac = match d.subsec_micros() {
        0 => String::new(),
        us => format!(".{us:06}"),
    };
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{frac}+00:00", rem / 3600, rem % 3600 / 60, rem % 60)
}
