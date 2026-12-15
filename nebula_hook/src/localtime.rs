//! Hora local a partir de segundos Unix, sin dependencias: la zona horaria y el horario de verano
//! los resuelve el sistema (`SystemTimeToTzSpecificLocalTime` en Windows, `localtime_r` en Unix).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Local {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    /// 0 = domingo.
    pub weekday: u32,
    pub hour: u32,
    pub minute: u32,
}

impl Local {
    pub fn date(&self) -> (i32, u32, u32) {
        (self.year, self.month, self.day)
    }
}

/// Fecha civil (UTC) de un número de días desde 1970-01-01 (algoritmo de Howard Hinnant).
#[cfg_attr(not(windows), allow(dead_code))]
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(windows)]
pub fn local(unix: i64) -> Option<Local> {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SystemTimeToTzSpecificLocalTime(
            zone: *const core::ffi::c_void,
            universal: *const SystemTime,
            local: *mut SystemTime,
        ) -> i32;
    }
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let utc = SystemTime {
        year: u16::try_from(year).ok()?,
        month: month as u16,
        day_of_week: ((days + 4).rem_euclid(7)) as u16,
        day: day as u16,
        hour: (secs / 3600) as u16,
        minute: (secs % 3600 / 60) as u16,
        second: (secs % 60) as u16,
        milliseconds: 0,
    };
    let mut out = SystemTime::default();
    // SAFETY: estructuras SYSTEMTIME válidas; zona nula = la zona horaria actual del sistema.
    if unsafe { SystemTimeToTzSpecificLocalTime(core::ptr::null(), &utc, &mut out) } == 0 {
        return None;
    }
    Some(Local {
        year: i32::from(out.year),
        month: u32::from(out.month),
        day: u32::from(out.day),
        weekday: u32::from(out.day_of_week),
        hour: u32::from(out.hour),
        minute: u32::from(out.minute),
    })
}

#[cfg(unix)]
pub fn local(unix: i64) -> Option<Local> {
    use core::ffi::{c_char, c_int, c_long};
    // `struct tm` de glibc y macOS (con tm_gmtoff y tm_zone).
    #[repr(C)]
    struct Tm {
        sec: c_int,
        min: c_int,
        hour: c_int,
        mday: c_int,
        mon: c_int,
        year: c_int,
        wday: c_int,
        yday: c_int,
        isdst: c_int,
        gmtoff: c_long,
        zone: *const c_char,
    }
    unsafe extern "C" {
        fn localtime_r(time: *const i64, out: *mut Tm) -> *mut Tm;
    }
    let mut tm = Tm {
        sec: 0,
        min: 0,
        hour: 0,
        mday: 0,
        mon: 0,
        year: 0,
        wday: 0,
        yday: 0,
        isdst: 0,
        gmtoff: 0,
        zone: core::ptr::null(),
    };
    // SAFETY: `tm` es un struct tm válido y localtime_r es reentrante.
    if unsafe { localtime_r(&unix, &mut tm) }.is_null() {
        return None;
    }
    Some(Local {
        year: tm.year + 1900,
        month: (tm.mon + 1) as u32,
        day: tm.mday as u32,
        weekday: tm.wday as u32,
        hour: tm.hour as u32,
        minute: tm.min as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_match_known_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_819), (2027, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }

    #[test]
    fn local_time_is_consistent_with_its_own_clock() {
        // 2026-12-15 12:00 UTC: en cualquier zona horaria sigue siendo el 14, 15 o 16.
        let local = local(1_797_336_000).unwrap();
        assert_eq!((local.year, local.month), (2026, 12));
        assert!((14..=16).contains(&local.day));
        let next = super::local(1_797_336_000 + 86_400).unwrap();
        assert_eq!((next.weekday + 7 - local.weekday) % 7, 1);
    }
}
