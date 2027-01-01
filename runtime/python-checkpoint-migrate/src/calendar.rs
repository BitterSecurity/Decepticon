//! Validate CPython's packed date fields without file or database access.

fn calendar_date(year: u16, month: u8, day: u8) -> Option<String> {
    if !(1..=9999).contains(&year) {
        return None;
    }
    let leap = year.is_multiple_of(400) || (year.is_multiple_of(4) && !year.is_multiple_of(100));
    let last = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    (1..=last)
        .contains(&day)
        .then(|| format!("{year:04}-{month:02}-{day:02}"))
}

pub(super) fn date(bytes: &[u8]) -> Option<String> {
    let &[hi, lo, month, day] = bytes else {
        return None;
    };
    calendar_date(u16::from_be_bytes([hi, lo]), month, day)
}

pub(super) fn datetime(bytes: &[u8]) -> Option<String> {
    let &[hi, lo, month, day, hour, minute, second, a, b, c] = bytes else {
        return None;
    };
    // Protocol 4+ stores fold in the month high bit. isoformat omits fold.
    let date = calendar_date(u16::from_be_bytes([hi, lo]), month & 0x7f, day)?;
    let micros = u32::from_be_bytes([0, a, b, c]);
    if hour > 23 || minute > 59 || second > 59 || micros >= 1_000_000 {
        return None;
    }
    let mut text = format!("{date}T{hour:02}:{minute:02}:{second:02}");
    if micros != 0 {
        text.push_str(&format!(".{micros:06}"));
    }
    Some(text)
}

pub(super) fn offset(days: i64, seconds: i64, micros: i64) -> Option<String> {
    // Python normalizes negative deltas into a negative day and positive remainder.
    if !(-1..=0).contains(&days)
        || !(0..86_400).contains(&seconds)
        || !(0..1_000_000).contains(&micros)
    {
        return None;
    }
    let total = (days * 86_400 + seconds) * 1_000_000 + micros;
    if total == -86_400_000_000 {
        return None;
    }
    let sign = if total < 0 { '-' } else { '+' };
    let magnitude = total.unsigned_abs();
    let seconds = magnitude / 1_000_000;
    let fraction = magnitude % 1_000_000;
    let mut text = format!("{sign}{:02}:{:02}", seconds / 3600, seconds / 60 % 60);
    if !seconds.is_multiple_of(60) || fraction != 0 {
        text.push_str(&format!(":{:02}", seconds % 60));
    }
    if fraction != 0 {
        text.push_str(&format!(".{fraction:06}"));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_checks_month_length_and_centuries() {
        assert_eq!(date(&[7, 208, 2, 29]).as_deref(), Some("2000-02-29"));
        assert_eq!(date(&[0, 1, 1, 1]).as_deref(), Some("0001-01-01"));
        assert_eq!(date(&[39, 15, 12, 31]).as_deref(), Some("9999-12-31"));
        for bad in [
            [0, 0, 1, 1],
            [39, 16, 1, 1],
            [7, 108, 2, 29],
            [7, 208, 4, 31],
            [7, 208, 0, 1],
            [7, 208, 1, 0],
            [7, 208, 130, 29],
        ] {
            assert_eq!(date(&bad), None);
        }
    }

    #[test]
    fn datetime_rejects_invalid_fields_and_truncation() {
        let valid = [7, 208, 2, 29, 23, 59, 59, 15, 66, 63];
        assert_eq!(
            datetime(&valid).as_deref(),
            Some("2000-02-29T23:59:59.999999")
        );
        assert_eq!(datetime(&valid[..9]), None);
        for (index, byte) in [(3, 30), (4, 24), (5, 60), (6, 60), (9, 64)] {
            let mut invalid = valid;
            invalid[index] = byte;
            assert_eq!(datetime(&invalid), None);
        }
    }

    #[test]
    fn offset_preserves_normalized_negative_fractions_and_rejects_overflow() {
        assert_eq!(offset(0, 0, 0).as_deref(), Some("+00:00"));
        assert_eq!(offset(0, 19800, 0).as_deref(), Some("+05:30"));
        assert_eq!(
            offset(0, 86399, 999999).as_deref(),
            Some("+23:59:59.999999")
        );
        assert_eq!(offset(-1, 0, 1).as_deref(), Some("-23:59:59.999999"));
        assert_eq!(offset(-1, 86399, 0).as_deref(), Some("-00:00:01"));
        for (days, seconds, micros) in [
            (1, 0, 0),
            (-1, 0, 0),
            (i64::MIN, 0, 0),
            (i64::MAX, 0, 0),
            (0, -1, 0),
            (0, 86400, 0),
            (0, 0, -1),
            (0, 0, 1000000),
        ] {
            assert_eq!(offset(days, seconds, micros), None);
        }
    }
}
