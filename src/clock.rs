//! Calendar and time scales: POSIX seconds <-> civil dates, TAI-UTC, TT, TDB ("ephemeris time").

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((if m <= 2 { y + 1 } else { y }) as i32, m, d)
}

/// POSIX-style seconds (no leap seconds in the calendar) of a UTC date and time.
pub fn unix_from_ymdhms(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: f64) -> f64 {
    days_from_civil(y, mo, d) as f64 * 86_400.0 + h as f64 * 3600.0 + mi as f64 * 60.0 + s
}

pub fn ymdhms_from_unix(t: f64) -> (i32, u32, u32, u32, u32, f64) {
    let days = (t / 86_400.0).floor();
    let rem = t - days * 86_400.0;
    let (y, m, d) = civil_from_days(days as i64);
    let h = (rem / 3600.0).floor();
    let mi = ((rem - h * 3600.0) / 60.0).floor();
    let s = rem - h * 3600.0 - mi * 60.0;
    (y, m, d, h as u32, mi as u32, s)
}

pub fn format_utc(t: f64) -> String {
    let (y, mo, d, h, mi, s) = ymdhms_from_unix(t + 0.0005);
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, mo, d, h, mi, s.floor() as u32)
}

/// Parses `YYYY-MM-DD HH:MI:SS` (also `YYYY-MM-DD`, `T` separator and a trailing `Z`).
pub fn parse_utc(text: &str) -> Option<f64> {
    let t = text.trim().trim_end_matches('Z');
    let (date, time) = match t.split_once([' ', 'T']) {
        Some((d, tm)) => (d, tm.trim()),
        None => (t, "0:0:0"),
    };
    let mut dp = date.split('-');
    let y: i32 = dp.next()?.parse().ok()?;
    let mo: u32 = dp.next()?.parse().ok()?;
    let d: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) {
        return None;
    }
    let mut tp = time.split(':');
    let h: u32 = tp.next().unwrap_or("0").trim().parse().ok()?;
    let mi: u32 = tp.next().unwrap_or("0").trim().parse().ok()?;
    let s: f64 = tp.next().unwrap_or("0").trim().parse().ok()?;
    if tp.next().is_some() || h > 23 || mi > 59 || !(0.0..60.0).contains(&s) {
        return None;
    }
    Some(unix_from_ymdhms(y, mo, d, h, mi, s))
}

pub fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
    }
}

pub fn now_unix() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Leap seconds: (year, month) of the effective day and TAI-UTC afterwards.
const LEAPS: [(i32, u32, i32); 28] = [
    (1972, 1, 10),
    (1972, 7, 11),
    (1973, 1, 12),
    (1974, 1, 13),
    (1975, 1, 14),
    (1976, 1, 15),
    (1977, 1, 16),
    (1978, 1, 17),
    (1979, 1, 18),
    (1980, 1, 19),
    (1981, 7, 20),
    (1982, 7, 21),
    (1983, 7, 22),
    (1985, 7, 23),
    (1988, 1, 24),
    (1990, 1, 25),
    (1991, 1, 26),
    (1992, 7, 27),
    (1993, 7, 28),
    (1994, 7, 29),
    (1996, 1, 30),
    (1997, 7, 31),
    (1999, 1, 32),
    (2006, 1, 33),
    (2009, 1, 34),
    (2012, 7, 35),
    (2015, 7, 36),
    (2017, 1, 37),
];

/// TAI - UTC in seconds. Before 1972 the "rubber second" UTC is approximated by the 1968-1972 formula.
pub fn tai_minus_utc(unix: f64) -> f64 {
    let first = unix_from_ymdhms(1972, 1, 1, 0, 0, 0.0);
    if unix < first {
        let mjd = unix / 86_400.0 + 40_587.0;
        return 4.213_17 + (mjd - 39_126.0) * 0.002_592;
    }
    let mut v = 10;
    for &(y, m, dt) in LEAPS.iter() {
        if unix >= unix_from_ymdhms(y, m, 1, 0, 0, 0.0) {
            v = dt;
        } else {
            break;
        }
    }
    v as f64
}

/// J2000 (2000-01-01 12:00:00 TT) on the TT axis used here (UTC calendar read-out shifted by TAI-UTC + 32.184).
const TT_J2000: f64 = 946_728_000.0;

/// Terrestrial Time as seconds on the POSIX axis.
pub fn tt_from_unix(unix: f64) -> f64 {
    unix + tai_minus_utc(unix) + 32.184
}

/// Barycentric dynamical time: seconds past J2000 TDB (SPICE "ET").
pub fn et_from_unix(unix: f64) -> f64 {
    let s = tt_from_unix(unix) - TT_J2000;
    let m = 6.239_996 + 1.990_968_71e-7 * s;
    s + 1.657e-3 * (m + 1.671e-2 * m.sin()).sin()
}

pub fn unix_from_et(et: f64) -> f64 {
    let mut u = et + TT_J2000 - 64.184;
    for _ in 0..3 {
        u += et - et_from_unix(u);
    }
    u
}

/// Julian date in TT.
pub fn jd_tt_from_unix(unix: f64) -> f64 {
    tt_from_unix(unix) / 86_400.0 + 2_440_587.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip() {
        for &(y, m, d) in &[(1970, 1, 1), (2000, 2, 29), (2026, 12, 21), (1999, 12, 31), (2100, 3, 1)] {
            let z = days_from_civil(y, m, d);
            assert_eq!(civil_from_days(z), (y, m, d));
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(unix_from_ymdhms(2000, 1, 1, 12, 0, 0.0), 946_728_000.0);
    }

    #[test]
    fn parse_and_format() {
        let t = parse_utc("2021-02-18 20:55:00").unwrap();
        assert_eq!(format_utc(t), "2021-02-18 20:55:00");
        assert_eq!(parse_utc("2021-02-30"), None);
        assert_eq!(parse_utc("2021-02-18T20:55:00Z"), Some(t));
        assert_eq!(parse_utc("junk"), None);
    }

    #[test]
    fn et_of_j2000_is_near_zero() {
        let et = et_from_unix(946_728_000.0);
        // 2000-01-01 12:00:00 UTC is 64.184 s after J2000 TT (TDB differs by < 2 ms)
        assert!((et - 64.184).abs() < 0.002, "{}", et);
        let back = unix_from_et(et);
        assert!((back - 946_728_000.0).abs() < 1e-3);
    }

    #[test]
    fn leap_seconds() {
        assert_eq!(tai_minus_utc(unix_from_ymdhms(2020, 1, 1, 0, 0, 0.0)), 37.0);
        assert_eq!(tai_minus_utc(unix_from_ymdhms(2000, 1, 1, 0, 0, 0.0)), 32.0);
        assert_eq!(tai_minus_utc(unix_from_ymdhms(1972, 1, 1, 0, 0, 0.0)), 10.0);
        let v = tai_minus_utc(unix_from_ymdhms(1970, 1, 1, 0, 0, 0.0));
        assert!((v - 8.0).abs() < 0.01);
    }
}
