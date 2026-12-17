//! DateTime（spec/02 §4.1）：RFC 3339 UTC 的 Z 形式；非 Z 偏移 → invalid_argument / not_utc。

use crate::error::KitxError;

fn digits(bytes: &[u8], range: std::ops::Range<usize>) -> Option<u32> {
    let mut v: u32 = 0;
    for &b in &bytes[range] {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (b - b'0') as u32;
    }
    Some(v)
}

fn is_leap(y: u32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: u32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// 校验 DateTime 字符串。granularity: None => 默认 ms（最多 3 位小数）。
pub fn validate_datetime(s: &str, granularity: Option<&str>) -> Result<(), KitxError> {
    let b = s.as_bytes();
    if !s.is_ascii() || b.len() < 20 {
        return Err(KitxError::type_mismatch(
            "datetime must be an ASCII RFC 3339 UTC string",
        ));
    }
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return Err(KitxError::type_mismatch(
            "datetime shape is not YYYY-MM-DDTHH:MM:SS",
        ));
    }
    let year = match digits(b, 0..4) {
        Some(v) => v,
        None => return Err(KitxError::type_mismatch("bad year digits")),
    };
    let month = match digits(b, 5..7) {
        Some(v) => v,
        None => return Err(KitxError::type_mismatch("bad month digits")),
    };
    let day = match digits(b, 8..10) {
        Some(v) => v,
        None => return Err(KitxError::type_mismatch("bad day digits")),
    };
    let hour = match digits(b, 11..13) {
        Some(v) => v,
        None => return Err(KitxError::type_mismatch("bad hour digits")),
    };
    let minute = match digits(b, 14..16) {
        Some(v) => v,
        None => return Err(KitxError::type_mismatch("bad minute digits")),
    };
    let second = match digits(b, 17..19) {
        Some(v) => v,
        None => return Err(KitxError::type_mismatch("bad second digits")),
    };

    // 检查后缀：必须 Z（可带 1..9 位小数秒）
    let tail = &s[19..];
    let mut frac_digits: usize = 0;
    if tail.starts_with('.') {
        let rest = &tail[1..];
        let n = rest.bytes().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 || n > 9 {
            return Err(KitxError::type_mismatch(
                "datetime fractional seconds must be 1..9 digits",
            ));
        }
        frac_digits = n;
        let after = &rest[n..];
        if after != "Z" {
            if after.starts_with('+')
                || after.starts_with('-')
                || after.starts_with('z')
                || after.is_empty()
            {
                return Err(KitxError::invalid(
                    "not_utc",
                    "datetime must be UTC with trailing Z",
                ));
            }
            return Err(KitxError::type_mismatch("datetime must end with Z"));
        }
    } else if tail != "Z" {
        if tail.starts_with('+')
            || tail.starts_with('-')
            || tail.starts_with('z')
            || tail.is_empty()
        {
            return Err(KitxError::invalid(
                "not_utc",
                "datetime must be UTC with trailing Z",
            ));
        }
        return Err(KitxError::type_mismatch("datetime must end with Z"));
    }

    let allowed_frac = match granularity {
        Some("ns") => 9usize,
        Some("us") => 6usize,
        _ => 3usize,
    };
    if frac_digits > allowed_frac {
        return Err(KitxError::invalid(
            "constraint_violation",
            "datetime fractional seconds exceed declared granularity",
        ));
    }

    if year < 1 || year > 9999 {
        return Err(KitxError::out_of_range("year out of range"));
    }
    if month < 1 || month > 12 {
        return Err(KitxError::out_of_range("month out of range"));
    }
    if day < 1 || day > days_in_month(year, month) {
        return Err(KitxError::out_of_range("day out of range"));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(KitxError::out_of_range("time of day out of range"));
    }
    Ok(())
}
