//! How numbers, sizes and times are written, in one place.

use wasm_bindgen::JsValue;

pub fn fraction(used: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        used as f64 / total as f64
    }
}

const MB: f64 = 1_048_576.0;
const GB: f64 = 1_073_741_824.0;

/// `used` in the unit that suits `total`, and that unit.
pub fn scaled(used: u64, total: u64) -> (f64, &'static str) {
    if total as f64 >= 1024.0 * GB {
        (used as f64 / (1024.0 * GB), "TB")
    } else {
        (used as f64 / GB, "GB")
    }
}

pub fn bytes(amount: u64, unit: &str) -> String {
    let value = amount as f64 / if unit == "TB" { 1024.0 * GB } else { GB };
    let digits = if value < 10.0 && value.fract() > 0.05 {
        1
    } else {
        0
    };
    format!("{value:.digits$} {unit}")
}

/// A size on its own, in whichever unit reads best: "812 KB", "1.4 GB".
pub fn size(amount: u64) -> String {
    let amount = amount as f64;
    if amount >= 1024.0 * GB {
        format!("{:.1} TB", amount / (1024.0 * GB))
    } else if amount >= GB {
        format!("{:.1} GB", amount / GB)
    } else if amount >= MB {
        format!("{:.0} MB", amount / MB)
    } else if amount >= 1024.0 {
        format!("{:.0} KB", amount / 1024.0)
    } else {
        format!("{amount:.0} B")
    }
}

/// A whole number with its thousands apart: "214,880".
pub fn count(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Bytes per second as a network speed in bits.
pub fn rate(bytes_per_second: f64) -> String {
    let megabits = bytes_per_second * 8.0 / 1e6;
    if megabits < 1.0 {
        format!("{:.0} kb/s", megabits * 1000.0)
    } else if megabits < 10.0 {
        format!("{megabits:.1} Mb/s")
    } else {
        format!("{megabits:.0} Mb/s")
    }
}

pub fn plural(count: usize, word: &str) -> String {
    format!("{count} {word}{}", if count == 1 { "" } else { "s" })
}

pub fn duration(seconds: u64) -> String {
    match seconds {
        s if s >= 86_400 => plural((s / 86_400) as usize, "day"),
        s if s >= 3_600 => plural((s / 3_600) as usize, "hour"),
        s => plural((s / 60).max(1) as usize, "minute"),
    }
}

fn date(unix_seconds: u64) -> js_sys::Date {
    js_sys::Date::new(&JsValue::from_f64(unix_seconds as f64 * 1000.0))
}

/// A Unix time as the viewer's local HH:MM.
pub fn clock(unix_seconds: u64) -> String {
    let date = date(unix_seconds);
    format!("{:02}:{:02}", date.get_hours(), date.get_minutes())
}

/// A Unix time as a local day and time: "14 Nov 21:04".
pub fn day_time(unix_seconds: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let date = date(unix_seconds);
    let month = MONTHS[(date.get_month() as usize).min(11)];
    format!("{} {month} {}", date.get_date(), clock(unix_seconds))
}

/// When something happened: the time if that was today, else the day too.
pub fn when(unix_seconds: u64) -> String {
    let now = js_sys::Date::now() as u64 / 1000;
    if day(now) == day(unix_seconds) {
        clock(unix_seconds)
    } else {
        day_time(unix_seconds)
    }
}

/// A Unix time as its local day: "Wednesday 23 December".
pub fn day(unix_seconds: u64) -> String {
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let date = date(unix_seconds);
    format!(
        "{} {} {}",
        DAYS[(date.get_day() as usize).min(6)],
        date.get_date(),
        MONTHS[(date.get_month() as usize).min(11)]
    )
}

/// A Unix time as a short local weekday: "Sat".
pub fn weekday(unix_seconds: u64) -> &'static str {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    DAYS[(date(unix_seconds).get_day() as usize).min(6)]
}
