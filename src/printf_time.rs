use std::time::{SystemTime, UNIX_EPOCH};

static SHELL_START: std::sync::OnceLock<i64> = std::sync::OnceLock::new();

pub fn mark_shell_start() {
    let _ = SHELL_START.set(now());
}

pub fn shell_start() -> i64 {
    *SHELL_START.get_or_init(now)
}

struct Zone {
    std_name: String,
    std_offset: i64,
    dst_name: Option<String>,
    dst_offset: i64,
}

struct Broken {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    weekday: u32,
    yearday: u32,
    epoch: i64,
    offset: i64,
    zone: String,
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = i64::from(month) + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    (year + i64::from(month <= 2), month as u32, day as u32)
}

fn parse_component(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    let (hours, minutes, seconds) = if let Some((hours, rest)) = text.split_once(':') {
        let (minutes, seconds) = rest
            .split_once(':')
            .map_or((rest, "0"), |(minutes, seconds)| (minutes, seconds));
        (hours, minutes, seconds)
    } else {
        (text, "0", "0")
    };
    Some(
        hours.parse::<i64>().ok()? * 3600
            + minutes.parse::<i64>().ok()? * 60
            + seconds.parse::<i64>().ok()?,
    )
}

fn parse_tz() -> Zone {
    let Ok(value) = std::env::var("TZ") else {
        return Zone {
            std_name: "UTC".to_owned(),
            std_offset: 0,
            dst_name: None,
            dst_offset: 0,
        };
    };
    let value = value.strip_prefix(':').unwrap_or(&value);
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
        index += 1;
    }
    if index < 3 {
        return Zone {
            std_name: "UTC".to_owned(),
            std_offset: 0,
            dst_name: None,
            dst_offset: 0,
        };
    }
    let std_name = value[..index].to_owned();
    let offset_start = index;
    while index < bytes.len()
        && (bytes[index].is_ascii_digit() || matches!(bytes[index], b':' | b'+' | b'-'))
    {
        index += 1;
    }
    let Some(posix_seconds) = parse_component(&value[offset_start..index]) else {
        return Zone {
            std_name: "UTC".to_owned(),
            std_offset: 0,
            dst_name: None,
            dst_offset: 0,
        };
    };
    let std_offset = -posix_seconds;
    let dst_start = index;
    while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
        index += 1;
    }
    if index == dst_start {
        return Zone {
            std_name,
            std_offset,
            dst_name: None,
            dst_offset: std_offset,
        };
    }
    let dst_name = value[dst_start..index].to_owned();
    let dst_offset = if index < bytes.len() && !bytes[index].is_ascii_alphabetic() {
        let start = index;
        while index < bytes.len()
            && (bytes[index].is_ascii_digit() || matches!(bytes[index], b':' | b'+' | b'-'))
        {
            index += 1;
        }
        parse_component(&value[start..index]).map_or(std_offset + 3600, |seconds| -seconds)
    } else {
        std_offset + 3600
    };
    Zone {
        std_name,
        std_offset,
        dst_name: Some(dst_name),
        dst_offset,
    }
}

fn us_dst_bounds(year: i64, zone: &Zone) -> (i64, i64) {
    let march_first = days_from_civil(year, 3, 1);
    let march_weekday = (march_first + 4).rem_euclid(7);
    let second_sunday = 1 + (7 - march_weekday) % 7 + 7;
    let november_first = days_from_civil(year, 11, 1);
    let november_weekday = (november_first + 4).rem_euclid(7);
    let first_sunday = 1 + (7 - november_weekday) % 7;
    let start =
        days_from_civil(year, 3, second_sunday as u32) * 86_400 + 2 * 3600 - zone.std_offset;
    let end = days_from_civil(year, 11, first_sunday as u32) * 86_400 + 2 * 3600 - zone.dst_offset;
    (start, end)
}

fn offset_at(epoch: i64, zone: &Zone) -> (i64, String) {
    let Some(dst_name) = &zone.dst_name else {
        return (zone.std_offset, zone.std_name.clone());
    };
    let standard_year = civil_from_days((epoch + zone.std_offset).div_euclid(86_400)).0;
    let (start, end) = us_dst_bounds(standard_year, zone);
    if epoch >= start && epoch < end {
        (zone.dst_offset, dst_name.clone())
    } else {
        (zone.std_offset, zone.std_name.clone())
    }
}

fn breakdown(epoch: i64, zone: &Zone) -> Broken {
    let (offset, zone_name) = offset_at(epoch, zone);
    let local = epoch + offset;
    let days = local.div_euclid(86_400);
    let seconds = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let weekday = (days + 4).rem_euclid(7) as u32;
    let yearday = (days - days_from_civil(year, 1, 1)) as u32;
    Broken {
        year,
        month,
        day,
        hour: (seconds / 3600) as u32,
        minute: (seconds % 3600 / 60) as u32,
        second: (seconds % 60) as u32,
        weekday,
        yearday,
        epoch,
        offset,
        zone: zone_name,
    }
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAYS_LONG: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTHS_LONG: [&str; 12] = [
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

fn padded(value: i64, width: usize, pad: u8) -> String {
    let text = value.unsigned_abs().to_string();
    let sign = if value < 0 { "-" } else { "" };
    if text.len() >= width {
        format!("{sign}{text}")
    } else {
        format!(
            "{sign}{}{text}",
            String::from_utf8(vec![pad; width - text.len()]).unwrap_or_default()
        )
    }
}

fn expand(directive: u8, time: &Broken, pad: u8, width: Option<usize>) -> String {
    let width_or = |default: usize| width.unwrap_or(default);
    match directive {
        b'a' => WEEKDAYS[time.weekday as usize].to_owned(),
        b'A' => WEEKDAYS_LONG[time.weekday as usize].to_owned(),
        b'b' | b'h' => MONTHS[(time.month - 1) as usize].to_owned(),
        b'B' => MONTHS_LONG[(time.month - 1) as usize].to_owned(),
        b'd' => padded(i64::from(time.day), width_or(2), pad),
        b'e' => padded(
            i64::from(time.day),
            width_or(2),
            if pad == b'0' { b' ' } else { pad },
        ),
        b'H' => padded(i64::from(time.hour), width_or(2), pad),
        b'I' => padded(i64::from((time.hour + 11) % 12 + 1), width_or(2), pad),
        b'j' => padded(i64::from(time.yearday + 1), width_or(3), pad),
        b'k' => padded(i64::from(time.hour), width_or(2), b' '),
        b'l' => padded(i64::from((time.hour + 11) % 12 + 1), width_or(2), b' '),
        b'm' => padded(i64::from(time.month), width_or(2), pad),
        b'M' => padded(i64::from(time.minute), width_or(2), pad),
        b'p' => (if time.hour < 12 { "AM" } else { "PM" }).to_owned(),
        b'P' => (if time.hour < 12 { "am" } else { "pm" }).to_owned(),
        b'S' => padded(i64::from(time.second), width_or(2), pad),
        b'u' => (if time.weekday == 0 { 7 } else { time.weekday }).to_string(),
        b'w' => time.weekday.to_string(),
        b'y' => padded(time.year.rem_euclid(100), width_or(2), pad),
        b'Y' => padded(time.year, width_or(4), pad),
        b'z' => {
            let sign = if time.offset < 0 { '-' } else { '+' };
            let offset = time.offset.unsigned_abs();
            format!("{sign}{:02}{:02}", offset / 3600, offset % 3600 / 60)
        }
        b'Z' => time.zone.clone(),
        b's' => time.epoch.to_string(),
        b'F' => format!("{:04}-{:02}-{:02}", time.year, time.month, time.day),
        b'D' | b'x' => format!(
            "{:02}/{:02}/{:02}",
            time.month,
            time.day,
            time.year.rem_euclid(100)
        ),
        b'R' => format!("{:02}:{:02}", time.hour, time.minute),
        b'T' | b'X' => format!("{:02}:{:02}:{:02}", time.hour, time.minute, time.second),
        b'r' => format!(
            "{:02}:{:02}:{:02} {}",
            (time.hour + 11) % 12 + 1,
            time.minute,
            time.second,
            if time.hour < 12 { "AM" } else { "PM" }
        ),
        b'c' => format!(
            "{} {} {:2} {:02}:{:02}:{:02} {}",
            WEEKDAYS[time.weekday as usize],
            MONTHS[(time.month - 1) as usize],
            time.day,
            time.hour,
            time.minute,
            time.second,
            time.year
        ),
        b'n' => "\n".to_owned(),
        b't' => "\t".to_owned(),
        b'%' => "%".to_owned(),
        _ => String::new(),
    }
}

pub fn format(specification: &str, epoch: i64) -> String {
    let specification = if specification.is_empty() {
        "%X"
    } else {
        specification
    };
    let zone = parse_tz();
    let time = breakdown(epoch, &zone);
    let bytes = specification.as_bytes();
    let mut output = String::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            output.push(bytes[index] as char);
            index += 1;
            continue;
        }
        index += 1;
        if index >= bytes.len() {
            output.push('%');
            break;
        }
        let mut pad = 0;
        let mut width = None;
        let mut upper = false;
        let mut no_pad = false;
        let mut space_pad = false;
        while index < bytes.len() && matches!(bytes[index], b'-' | b'_' | b'0' | b'^' | b'#' | b':')
        {
            match bytes[index] {
                b'0' => pad = b'0',
                b'_' => space_pad = true,
                b'-' => no_pad = true,
                b'^' => upper = true,
                _ => {}
            }
            index += 1;
        }
        let digits_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index > digits_start
            && let Ok(parsed) = specification[digits_start..index].parse::<usize>()
        {
            width = Some(parsed);
        }
        if index >= bytes.len() {
            break;
        }
        let directive = bytes[index];
        index += 1;
        if directive == b'E' || directive == b'O' {
            if index >= bytes.len() {
                break;
            }
            let inner = bytes[index];
            index += 1;
            let text = expand(inner, &time, if pad == 0 { b'0' } else { pad }, width);
            output.push_str(&text);
            continue;
        }
        let chosen_pad = if no_pad || space_pad {
            b' '
        } else if pad != 0 {
            pad
        } else {
            b'0'
        };
        let mut text = expand(directive, &time, chosen_pad, width);
        if no_pad {
            text = text.trim_start().to_owned();
        }
        if upper {
            text = text.to_ascii_uppercase();
        }
        output.push_str(&text);
    }
    output
}
