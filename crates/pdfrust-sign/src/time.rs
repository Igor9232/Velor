//! Calendar arithmetic for the times signatures carry (UTC seconds since
//! 1970), and their display.

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant).
pub fn from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month, day, hour, minute, second) of `unix` seconds, UTC.
pub fn to_civil(unix: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d, (secs / 3600) as u32, (secs % 3600 / 60) as u32, (secs % 60) as u32)
}

/// "2026-11-21 15:30:05" in a zone `offset` seconds east of UTC, followed
/// by the offset ("UTC+01:00").
pub fn format_with_offset(unix: i64, offset: i64) -> String {
    let (y, mo, d, h, mi, s) = to_civil(unix + offset);
    let sign = if offset < 0 { '-' } else { '+' };
    let o = offset.abs();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} (UTC{sign}{:02}:{:02})", o / 3600, o % 3600 / 60)
}

/// The same in the computer's time zone (as it applies at that date).
pub fn format_local(unix: i64) -> String {
    format_with_offset(unix, local_offset(unix))
}

/// Seconds east of UTC of the local time zone at `unix`.
#[cfg(windows)]
pub fn local_offset(unix: i64) -> i64 {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn SystemTimeToTzSpecificLocalTime(tz: *const std::ffi::c_void, utc: *const SystemTime, local: *mut SystemTime) -> i32;
    }
    let (y, mo, d, h, mi, s) = to_civil(unix);
    if !(1601..=30827).contains(&y) {
        return 0;
    }
    let utc = SystemTime {
        year: y as u16,
        month: mo as u16,
        day: d as u16,
        hour: h as u16,
        minute: mi as u16,
        second: s as u16,
        ..Default::default()
    };
    let mut local = SystemTime::default();
    // SAFETY: both structs are valid SYSTEMTIMEs; a null zone means the current one.
    if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) } == 0 {
        return 0;
    }
    let l = from_civil(local.year as i64, local.month as u32, local.day as u32) * 86_400
        + local.hour as i64 * 3600
        + local.minute as i64 * 60
        + local.second as i64;
    l - unix
}

#[cfg(not(windows))]
pub fn local_offset(_unix: i64) -> i64 {
    0
}

/// A PDF date ("D:20261121153005+01'00"), as UTC seconds.
pub fn parse_pdf_date(s: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(s).ok()?.trim();
    let s = s.strip_prefix("D:").unwrap_or(s);
    let digits = |i: usize, n: usize| -> Option<i64> {
        let p = s.get(i..i + n)?;
        p.bytes().all(|b| b.is_ascii_digit()).then(|| p.parse().ok())?
    };
    let year = digits(0, 4)?;
    let month = digits(4, 2).unwrap_or(1);
    let day = digits(6, 2).unwrap_or(1);
    let hour = digits(8, 2).unwrap_or(0);
    let minute = digits(10, 2).unwrap_or(0);
    let second = digits(12, 2).unwrap_or(0);
    let mut i = 4;
    for n in [month, day, hour, minute, second].iter().zip([2usize; 5]) {
        if s.get(i..i + 2).is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit())) {
            i += n.1;
        } else {
            break;
        }
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let tail = &s[i.min(s.len())..];
    let offset = match tail.as_bytes().first() {
        Some(b'+') | Some(b'-') => {
            let sign = if tail.starts_with('-') { -1 } else { 1 };
            let h: i64 = tail.get(1..3)?.parse().ok()?;
            let m: i64 = tail.get(3..).map(|r| r.trim_matches('\'')).and_then(|r| r.get(0..2)).and_then(|r| r.parse().ok()).unwrap_or(0);
            sign * (h * 3600 + m * 60)
        }
        _ => 0,
    };
    Some(from_civil(year, month as u32, day as u32) * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_round_trip() {
        for &t in &[0i64, 951_782_400, 1_795_271_405, -86_400, 4_102_444_800] {
            let (y, mo, d, h, mi, s) = to_civil(t);
            assert_eq!(from_civil(y, mo, d) * 86_400 + (h * 3600 + mi * 60 + s) as i64, t);
        }
        assert_eq!(to_civil(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(format_with_offset(1_795_271_405, 3600), "2026-11-21 15:30:05 (UTC+01:00)");
        assert_eq!(format_with_offset(0, -5 * 3600 - 1800), "1969-12-31 18:30:00 (UTC-05:30)");
    }

    #[test]
    fn pdf_dates() {
        assert_eq!(parse_pdf_date(b"D:20261121153005+01'00'"), Some(1_795_271_405));
        assert_eq!(parse_pdf_date(b"D:20261121143005Z"), Some(1_795_271_405));
        assert_eq!(parse_pdf_date(b"D:20261121143005"), Some(1_795_271_405));
        assert_eq!(parse_pdf_date(b"D:20261121"), Some(1_795_219_200));
        assert_eq!(parse_pdf_date(b"D:2026112110-04'30"), Some(1_795_219_200 + 14 * 3600 + 1800));
        assert_eq!(parse_pdf_date(b"garbage"), None);
    }
}
