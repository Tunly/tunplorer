//! Limits for size and date in a query, as people type them.
//!
//! Sizes: `100mb` is at least that much · `>1.5gb` · `<=10kb` · `1mb..5mb`.
//! Dates: `today` · `yesterday` · `week`, `month`, `year` up to today ·
//! `2026` · `2026-12` · `2026-12-24` or `24.12.2026` · `>2026-12-01` ·
//! `2026-01..2026-03`. Days are those of the local time zone.

use std::ops::RangeInclusive;

/// Smallest and largest size in bytes.
pub fn sizes(text: &str) -> Result<RangeInclusive<u64>, String> {
    let bad = || format!("unknown size '{text}', use for example >100mb");
    let bytes = |text: &str| bytes(text).ok_or_else(bad);
    if let Some((from, to)) = text.split_once("..") {
        return Ok(bytes(from)?..=bytes(to)?);
    }
    let (sign, size) = split_sign(text);
    let size = bytes(size)?;
    Ok(match sign {
        ">" => size.saturating_add(1)..=u64::MAX,
        "" | ">=" => size..=u64::MAX,
        "<" => 0..=size.checked_sub(1).ok_or_else(bad)?,
        _ => 0..=size,
    })
}

fn split_sign(text: &str) -> (&str, &str) {
    let rest = text.trim_start_matches(['<', '>', '=']);
    let sign = &text[..text.len() - rest.len()];
    match sign {
        "" | "<" | ">" | "<=" | ">=" => (sign, rest),
        // Fails later on.
        _ => ("", text),
    }
}

/// Units as Windows counts them: 1 KB is 1024 bytes.
fn bytes(text: &str) -> Option<u64> {
    let text = text.trim().to_ascii_lowercase();
    let letters = text.find(|c: char| c.is_ascii_alphabetic());
    let (number, unit) = text.split_at(letters.unwrap_or(text.len()));
    let power = match unit {
        "" | "b" => 0,
        "k" | "kb" => 1,
        "m" | "mb" => 2,
        "g" | "gb" => 3,
        "t" | "tb" => 4,
        _ => return None,
    };
    let number: f64 = number.trim().replace(',', ".").parse().ok()?;
    let bytes = number * 1024f64.powi(power);
    (number >= 0. && bytes < u64::MAX as f64).then_some(bytes as u64)
}

/// A day, counted from 1 January 1970.
type Day = i64;

/// First and last second, counted from 1970 in UTC.
pub fn dates(text: &str) -> Result<RangeInclusive<u64>, String> {
    let (year, month, day) = clock::today();
    let days = days(text, day_number(year, month, day))
        .ok_or_else(|| format!("unknown date '{text}', use for example week or 2026-12-24"))?;
    let start = |day: Day| {
        let (year, month, day) = date_of(day);
        clock::start_of(year, month, day)
    };
    let first = days.0.map_or(0, start);
    // Days may have 23 or 25 hours.
    let last = days
        .1
        .map_or(u64::MAX, |day| start(day + 1).saturating_sub(1));
    Ok(first..=last)
}

/// First and last day, where there is one.
fn days(text: &str, today: Day) -> Option<(Option<Day>, Option<Day>)> {
    if let Some((from, to)) = text.split_once("..") {
        return Some((Some(span(from, today)?.0), Some(span(to, today)?.1)));
    }
    let (sign, date) = split_sign(text);
    let (first, last) = span(date, today)?;
    Some(match sign {
        "" => (Some(first), Some(last)),
        ">" => (Some(last + 1), None),
        ">=" => (Some(first), None),
        "<" => (None, Some(first - 1)),
        _ => (None, Some(last)),
    })
}

/// The days that a single date or word stands for.
fn span(text: &str, today: Day) -> Option<(Day, Day)> {
    let text = text.trim().to_ascii_lowercase();
    match text.as_str() {
        "today" => return Some((today, today)),
        "yesterday" => return Some((today - 1, today - 1)),
        "week" => return Some((today - 6, today)),
        "month" => return Some((today - 29, today)),
        "year" => return Some((today - 364, today)),
        _ => {}
    }
    let mut parts: Vec<&str> = text.split('-').collect();
    if text.contains('.') {
        parts = text.split('.').rev().collect();
    }
    let number = |part: &&str| -> Option<i64> {
        let digits = part.bytes().all(|b| b.is_ascii_digit());
        part.parse().ok().filter(|_| digits)
    };
    let year = number(parts.first()?).filter(|year| (1970..=9998).contains(year))?;
    let month = match parts.get(1) {
        None => return Some((day_number(year, 1, 1), day_number(year + 1, 1, 1) - 1)),
        Some(month) => number(month).filter(|month| (1..=12).contains(month))?,
    };
    let next = match month {
        12 => day_number(year + 1, 1, 1),
        _ => day_number(year, month + 1, 1),
    };
    let start = day_number(year, month, 1);
    match parts.as_slice() {
        [_, _] => Some((start, next - 1)),
        [_, _, day] => {
            let day = start + number(day)? - 1;
            (start..next).contains(&day).then_some((day, day))
        }
        _ => None,
    }
}

/// Years begin in March here, so that a leap day comes last.
fn day_number(year: i64, month: i64, day: i64) -> Day {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

fn date_of(day: Day) -> (i64, i64, i64) {
    let day = day + 719_468;
    let era = day.div_euclid(146_097);
    let of_era = day.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    (year + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(windows)]
mod clock {
    use std::ptr::null;

    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    use windows_sys::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};

    /// 1970 in the time of Windows, which counts from 1601 in steps of 100 ns.
    const EPOCH: u64 = 11_644_473_600;

    pub fn today() -> (i64, i64, i64) {
        let mut now = SYSTEMTIME::default();
        // SAFETY: valid target.
        unsafe { GetLocalTime(&mut now) };
        (now.wYear.into(), now.wMonth.into(), now.wDay.into())
    }

    /// Midnight at the beginning of a day, with the summer time of that day.
    pub fn start_of(year: i64, month: i64, day: i64) -> u64 {
        let local = SYSTEMTIME {
            wYear: year as u16,
            wMonth: month as u16,
            wDay: day as u16,
            ..Default::default()
        };
        let (mut utc, mut time) = (SYSTEMTIME::default(), FILETIME::default());
        // SAFETY: valid sources and targets; null stands for the zone in use.
        unsafe {
            if TzSpecificLocalTimeToSystemTime(null(), &local, &mut utc) == 0 {
                utc = local;
            }
            SystemTimeToFileTime(&utc, &mut time);
        }
        let steps = u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
        (steps / 10_000_000).saturating_sub(EPOCH)
    }
}

#[cfg(not(windows))]
mod clock {
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn today() -> (i64, i64, i64) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        super::date_of(now.map_or(0, |now| now.as_secs() as i64 / 86_400))
    }

    pub fn start_of(year: i64, month: i64, day: i64) -> u64 {
        (super::day_number(year, month, day) * 86_400).max(0) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_sizes() {
        const MB: u64 = 1024 * 1024;
        let all = u64::MAX;
        for (text, range) in [
            ("100mb", 100 * MB..=all),
            (">=100MB", 100 * MB..=all),
            (">1.5gb", 1536 * MB + 1..=all),
            (">1,5g", 1536 * MB + 1..=all),
            ("<10k", 0..=10 * 1024 - 1),
            ("<=0", 0..=0),
            ("1mb..5mb", MB..=5 * MB),
            ("7", 7..=all),
        ] {
            assert_eq!(sizes(text), Ok(range), "{text}");
        }
        for text in [
            "", ">", "mb", "<0", "5xb", "-1", "=>5", "1..", "..", "nan", "inf", "9e99",
        ] {
            assert!(sizes(text).is_err(), "{text}");
        }
    }

    #[test]
    fn counts_days() {
        assert_eq!(day_number(1970, 1, 1), 0);
        assert_eq!(day_number(2000, 3, 1), 11_017);
        for day in -1000..200_000 {
            let (year, month, of_month) = date_of(day);
            assert_eq!(day_number(year, month, of_month), day);
        }
    }

    #[test]
    fn reads_dates() {
        let day = |year, month, day| Some(day_number(year, month, day));
        let today = day_number(2026, 3, 2);
        for (text, range) in [
            ("today", (day(2026, 3, 2), day(2026, 3, 2))),
            ("Yesterday", (day(2026, 3, 1), day(2026, 3, 1))),
            ("week", (day(2026, 2, 24), day(2026, 3, 2))),
            ("2024", (day(2024, 1, 1), day(2024, 12, 31))),
            ("2024-02", (day(2024, 2, 1), day(2024, 2, 29))),
            ("2025-12", (day(2025, 12, 1), day(2025, 12, 31))),
            ("2024-02-29", (day(2024, 2, 29), day(2024, 2, 29))),
            ("29.2.2024", (day(2024, 2, 29), day(2024, 2, 29))),
            (">2024", (day(2025, 1, 1), None)),
            (">=2024-05", (day(2024, 5, 1), None)),
            ("<2024-05-01", (None, day(2024, 4, 30))),
            ("<=2024", (None, day(2024, 12, 31))),
            ("2024-01..2024-02", (day(2024, 1, 1), day(2024, 2, 29))),
            ("2024..today", (day(2024, 1, 1), day(2026, 3, 2))),
        ] {
            assert_eq!(days(text, today), Some(range), "{text}");
        }
        for text in [
            "",
            ">",
            "20",
            "2025-02-29",
            "2024-13",
            "2024-1-0",
            "2024-1-1-1",
            "soon",
            "..",
            "2024-+1",
            "1.2024.3",
        ] {
            assert_eq!(days(text, today), None, "{text}");
        }
    }

    #[test]
    fn days_follow_each_other_without_gaps() {
        // Also where summer time begins and ends.
        let (first, last) = dates("2025").unwrap().into_inner();
        let mut next = first;
        for month in 1..=12 {
            let range = dates(&format!("2025-{month}")).unwrap();
            assert_eq!(*range.start(), next);
            next = range.end() + 1;
        }
        assert_eq!(next, last + 1);
        assert_eq!(next - first, 365 * 86_400);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.unwrap().as_secs();
        assert!(dates("today").unwrap().contains(&now));
        assert!(!dates("yesterday").unwrap().contains(&now));
    }
}
