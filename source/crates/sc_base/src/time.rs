//! Local date and time, by the system's time zone rules.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DAY: i64 = 86_400;
const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// A date and time of the wall clock.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Local {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
    pub nanos: u32,
    /// Seconds ahead of UTC.
    pub offset: i32,
}

impl Default for Local {
    /// 1970-01-01 00:00:00.
    fn default() -> Self {
        Local::from_clock(0, 0, 0)
    }
}

/// Days since 1970-01-01 of a Gregorian date.
fn day_number(y: i32, m: u32, d: u32) -> i64 {
    // Years from March on: the leap day comes last.
    let y = y as i64 - (m <= 2) as i64;
    let era = y.div_euclid(400);
    let of_era = y.rem_euclid(400);
    let of_year = (153 * ((m as i64 + 9) % 12) + 2) / 5 + d as i64 - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// The Gregorian date of a day since 1970-01-01.
fn date_of(day: i64) -> (i32, u32, u32) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let of_era = z.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let m = (5 * of_year + 2) / 153;
    let d = of_year - (153 * m + 2) / 5 + 1;
    let month = if m < 10 { m + 3 } else { m - 9 };
    ((year + era * 400 + (month <= 2) as i64) as i32, month as u32, d as u32)
}

fn days_in(y: i32, m: u32) -> u32 {
    match m {
        2 => 28 + (y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)) as u32,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Whole seconds since 1970 and the nanoseconds after them.
fn unix(t: SystemTime) -> (i64, u32) {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let up = (d.subsec_nanos() > 0) as i64;
            (-(d.as_secs() as i64) - up, if up == 1 { 1_000_000_000 - d.subsec_nanos() } else { 0 })
        }
    }
}

/// Seconds ahead of UTC at a time; 0 where the system has no answer.
#[cfg(windows)]
fn offset_at(secs: i64) -> i32 {
    #[repr(C)]
    #[derive(Default)]
    struct Parts {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        min: u16,
        sec: u16,
        ms: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn SystemTimeToTzSpecificLocalTimeEx(zone: *const u8, utc: *const Parts, local: *mut Parts) -> i32;
    }
    let u = Local::from_clock(secs, 0, 0);
    let Ok(year) = u16::try_from(u.year) else { return 0 };
    let utc = Parts { year, month: u.month as u16, day: u.day as u16, hour: u.hour as u16, min: u.min as u16, sec: u.sec as u16, ..Parts::default() };
    let mut l = Parts::default();
    // SAFETY: valid pointers to SYSTEMTIMEs; no zone means the current one.
    if unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut l) } == 0 {
        return 0;
    }
    let local = day_number(l.year.into(), l.month.into(), l.day.into()) * DAY + l.hour as i64 * 3600 + l.min as i64 * 60 + l.sec as i64;
    (local - secs) as i32
}

/// Seconds ahead of UTC at a time; 0 where the system has no answer.
#[cfg(not(windows))]
fn offset_at(secs: i64) -> i32 {
    // SAFETY: a plain structure (its text pointer may be null), filled by the call.
    let mut l: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointers.
    if unsafe { libc::localtime_r(&secs, &mut l) }.is_null() { 0 } else { l.tm_gmtoff as i32 }
}

impl Local {
    fn from_clock(secs: i64, nanos: u32, offset: i32) -> Local {
        let s = secs + offset as i64;
        let (year, month, day) = date_of(s.div_euclid(DAY));
        let t = s.rem_euclid(DAY) as u32;
        Local { year, month, day, hour: t / 3600, min: t / 60 % 60, sec: t % 60, nanos, offset }
    }

    pub fn at(t: SystemTime) -> Local {
        let (secs, nanos) = unix(t);
        Local::from_clock(secs, nanos, offset_at(secs))
    }

    pub fn now() -> Local {
        Local::at(SystemTime::now())
    }

    /// The time a clock on the wall showed this; the first of the two when the clocks went back.
    /// None for no real date, and for a time skipped when they went forward.
    pub fn when(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> Option<SystemTime> {
        if !(1..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=days_in(year, month)).contains(&day) || hour > 23 || min > 59 || sec > 59 {
            return None;
        }
        let wall = day_number(year, month, day) * DAY + (hour * 3600 + min * 60 + sec) as i64;
        // The offsets before and after a change of the clocks near this time.
        let secs = [wall - DAY, wall + DAY].map(|near| wall - offset_at(near) as i64).into_iter().filter(|s| s + offset_at(*s) as i64 == wall).min()?;
        if secs < 0 { UNIX_EPOCH.checked_sub(Duration::from_secs(secs.unsigned_abs())) } else { UNIX_EPOCH.checked_add(Duration::from_secs(secs as u64)) }
    }

    /// 1 = January 1st.
    fn day_of_year(&self) -> u32 {
        (day_number(self.year, self.month, self.day) - day_number(self.year, 1, 1)) as u32 + 1
    }

    /// 0 = Sunday.
    fn weekday(&self) -> u32 {
        (day_number(self.year, self.month, self.day) + 4).rem_euclid(7) as u32
    }

    /// Year and week by ISO 8601.
    fn iso_week(&self) -> (i32, u32) {
        // The week belongs to the year of its Thursday.
        let thursday = day_number(self.year, self.month, self.day) - (self.weekday() as i64 + 6) % 7 + 3;
        let y = date_of(thursday).0;
        (y, ((thursday - day_number(y, 1, 1)) / 7) as u32 + 1)
    }

    /// By a strftime pattern, names in English. `-`, `_` and `0` after the percent sign
    /// change the padding; what is not known stays as it is written.
    pub fn format(&self, pattern: &str) -> String {
        let mut out = String::with_capacity(pattern.len() * 2);
        let mut rest = pattern;
        while let Some(i) = rest.find('%') {
            out.push_str(&rest[..i]);
            let spec = &rest[i + 1..];
            let pad = spec.chars().next().filter(|c| "-_0".contains(*c));
            let body = &spec[pad.is_some() as usize..];
            let used = match body.chars().next() {
                Some('.' | '3' | '6' | '9' | ':') => ["3f", "6f", "9f", ".3f", ".6f", ".9f", ".f", ":z"].into_iter().find(|s| body.starts_with(s)).map_or(0, str::len),
                Some(c) => c.len_utf8(),
                None => 0,
            };
            if used == 0 || !self.item(&mut out, &body[..used], pad) {
                out.push('%');
                rest = spec;
                continue;
            }
            rest = &body[used..];
        }
        out.push_str(rest);
        out
    }

    fn item(&self, out: &mut String, item: &str, pad: Option<char>) -> bool {
        let mut num = |v: i64, width: usize, own: char| {
            out.push_str(&match pad.unwrap_or(own) {
                '-' => v.to_string(),
                '_' => format!("{v:width$}"),
                _ => format!("{v:0width$}"),
            })
        };
        let (h12, weekday) = ((self.hour + 11) % 12 + 1, self.weekday());
        let monday = (weekday + 6) % 7;
        let zone = |colon: &str| format!("{}{:02}{colon}{:02}", if self.offset < 0 { '-' } else { '+' }, self.offset.abs() / 3600, self.offset.abs() / 60 % 60);
        match item {
            "Y" => num(self.year as i64, 4, '0'),
            "C" => num(self.year.div_euclid(100) as i64, 2, '0'),
            "y" => num(self.year.rem_euclid(100) as i64, 2, '0'),
            "G" => num(self.iso_week().0 as i64, 4, '0'),
            "g" => num(self.iso_week().0.rem_euclid(100) as i64, 2, '0'),
            "m" => num(self.month as i64, 2, '0'),
            "d" => num(self.day as i64, 2, '0'),
            "e" => num(self.day as i64, 2, '_'),
            "j" => num(self.day_of_year() as i64, 3, '0'),
            "u" => num(monday as i64 + 1, 1, '0'),
            "w" => num(weekday as i64, 1, '0'),
            "V" => num(self.iso_week().1 as i64, 2, '0'),
            "U" => num(((self.day_of_year() + 6 - weekday) / 7) as i64, 2, '0'),
            "W" => num(((self.day_of_year() + 6 - monday) / 7) as i64, 2, '0'),
            "H" => num(self.hour as i64, 2, '0'),
            "k" => num(self.hour as i64, 2, '_'),
            "I" => num(h12 as i64, 2, '0'),
            "l" => num(h12 as i64, 2, '_'),
            "M" => num(self.min as i64, 2, '0'),
            "S" => num(self.sec as i64, 2, '0'),
            "f" => num(self.nanos as i64, 9, '0'),
            "B" => out.push_str(MONTHS[self.month as usize - 1]),
            "b" | "h" => out.push_str(&MONTHS[self.month as usize - 1][..3]),
            "A" => out.push_str(DAYS[weekday as usize]),
            "a" => out.push_str(&DAYS[weekday as usize][..3]),
            "p" => out.push_str(if self.hour < 12 { "AM" } else { "PM" }),
            "P" => out.push_str(if self.hour < 12 { "am" } else { "pm" }),
            "3f" => out.push_str(&format!("{:03}", self.nanos / 1_000_000)),
            "6f" => out.push_str(&format!("{:06}", self.nanos / 1000)),
            "9f" => out.push_str(&format!("{:09}", self.nanos)),
            ".3f" => out.push_str(&format!(".{:03}", self.nanos / 1_000_000)),
            ".6f" => out.push_str(&format!(".{:06}", self.nanos / 1000)),
            ".9f" => out.push_str(&format!(".{:09}", self.nanos)),
            ".f" => out.push_str(&match self.nanos {
                0 => String::new(),
                n if n % 1_000_000 == 0 => format!(".{:03}", n / 1_000_000),
                n if n % 1000 == 0 => format!(".{:06}", n / 1000),
                n => format!(".{n:09}"),
            }),
            "z" => out.push_str(&zone("")),
            ":z" | "Z" => out.push_str(&zone(":")),
            "D" | "x" => out.push_str(&self.format("%m/%d/%y")),
            "F" => out.push_str(&self.format("%Y-%m-%d")),
            "v" => out.push_str(&self.format("%e-%b-%Y")),
            "R" => out.push_str(&self.format("%H:%M")),
            "T" | "X" => out.push_str(&self.format("%H:%M:%S")),
            "r" => out.push_str(&self.format("%I:%M:%S %p")),
            "c" => out.push_str(&self.format("%a %b %e %H:%M:%S %Y")),
            "s" => out.push_str(&(day_number(self.year, self.month, self.day) * DAY + (self.hour * 3600 + self.min * 60 + self.sec) as i64 - self.offset as i64).to_string()),
            "t" => out.push('\t'),
            "n" => out.push('\n'),
            "%" => out.push('%'),
            _ => return false,
        }
        true
    }
}

/// "2026-12-29" as year, month and day; the date may still not exist.
pub fn parse_date(s: &str) -> Option<(i32, u32, u32)> {
    let mut p = s.trim().splitn(3, '-').map(|v| v.bytes().all(|b| b.is_ascii_digit()).then(|| v.parse::<u32>().ok())?);
    Some((i32::try_from(p.next()??).ok()?, p.next()??, p.next()??))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_dates_are_inverse() {
        let mut want = (1599, 12, 31);
        for n in day_number(1600, 1, 1)..day_number(2801, 1, 1) {
            want = match want {
                (y, 12, 31) => (y + 1, 1, 1),
                (y, m, d) if d == days_in(y, m) => (y, m + 1, 1),
                (y, m, d) => (y, m, d + 1),
            };
            assert_eq!(date_of(n), want);
            assert_eq!(day_number(want.0, want.1, want.2), n);
        }
        assert_eq!(day_number(1970, 1, 1), 0);
    }

    #[test]
    fn patterns() {
        let t = Local { year: 2027, month: 1, day: 3, hour: 0, min: 5, sec: 9, nanos: 7_000_000, offset: 3600 };
        for (p, want) in [
            ("%Y-%m-%d %H:%M", "2027-01-03 00:05"),
            ("%-d.%-m.%y", "3.1.27"),
            ("%e|%_m|%k", " 3| 1| 0"),
            ("%a %A %b %B", "Sun Sunday Jan January"),
            ("%I:%M %p", "12:05 AM"),
            ("%H:%M:%S%.3f", "00:05:09.007"),
            ("%G-W%V-%u %j", "2026-W53-7 003"),
            ("%z %:z", "+0100 +01:00"),
            ("%s", "1798931109"),
            ("100%% %Q %", "100% %Q %"),
            ("é%Yű", "é2027ű"),
        ] {
            assert_eq!(t.format(p), want, "{p}");
        }
    }

    #[test]
    fn the_wall_clock_leads_back_to_the_time() {
        // Every 5 hours for 60 years: any zone's changes are among them.
        for i in 0..100_000u64 {
            let t = UNIX_EPOCH + Duration::from_secs(i * 18_000);
            let l = Local::at(t);
            let back = Local::when(l.year, l.month, l.day, l.hour, l.min, l.sec).unwrap();
            // The first of two equal wall times may be the earlier one.
            assert!(back == t || back < t && Local::at(back).offset > l.offset, "{l:?}");
        }
        assert_eq!(Local::when(2026, 2, 29, 0, 0, 0), None);
        assert_eq!(Local::when(2026, 13, 1, 0, 0, 0), None);
        let before = UNIX_EPOCH - Duration::from_millis(1);
        assert_eq!(Local::at(before).nanos, 999_000_000);
    }

    #[test]
    fn dates_are_read() {
        assert_eq!(parse_date(" 2026-12-29 "), Some((2026, 12, 29)));
        for bad in ["", "2026-12", "2026-12-29x", "2026-+1-2", "a-b-c"] {
            assert_eq!(parse_date(bad), None, "{bad}");
        }
    }
}
