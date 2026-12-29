//! Minimal five-field cron evaluator (UTC) for M1b routines.

use crate::util::iso_from_secs;

#[derive(Clone, Debug)]
struct CronSpec {
    minutes: Vec<u32>,
    hours: Vec<u32>,
    doms: Vec<u32>,
    months: Vec<u32>,
    dows: Vec<u32>,
    dom_any: bool,
    dow_any: bool,
}

fn parse_field(field: &str, min: u32, max: u32, name: &str) -> Result<(Vec<u32>, bool), String> {
    let raw = field.trim();
    if raw.is_empty() {
        return Err(format!("empty cron {name} field"));
    }
    let any = raw == "*";
    let mut values = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("empty cron {name} list item"));
        }
        let (base, step) = match part.split_once('/') {
            Some((b, s)) => {
                let step: u32 = s.parse().map_err(|_| format!("invalid cron step `{s}`"))?;
                if step == 0 {
                    return Err("cron step must be positive".to_string());
                }
                (b, Some(step))
            }
            None => (part, None),
        };
        let (start, end) = if base == "*" {
            (min, max)
        } else if let Some((a, b)) = base.split_once('-') {
            let a: u32 = a
                .parse()
                .map_err(|_| format!("invalid cron number `{a}`"))?;
            let b: u32 = b
                .parse()
                .map_err(|_| format!("invalid cron number `{b}`"))?;
            if a > b || a < min || b > max {
                return Err(format!("cron range {a}-{b} outside {min}-{max}"));
            }
            (a, b)
        } else {
            let n: u32 = base
                .parse()
                .map_err(|_| format!("invalid cron number `{base}`"))?;
            if n < min || n > max {
                return Err(format!("cron value {n} outside {min}-{max}"));
            }
            if step.is_some() { (n, max) } else { (n, n) }
        };
        let step = step.unwrap_or(1);
        let mut n = start;
        while n <= end {
            values.push(n);
            n = n.saturating_add(step);
        }
    }
    values.sort_unstable();
    values.dedup();
    if values.is_empty() {
        return Err(format!("cron {name} field matched no values"));
    }
    Ok((values, any))
}

fn parse_cron(expr: &str) -> Result<CronSpec, String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "cron must have 5 fields (minute hour day month weekday), got {}",
            fields.len()
        ));
    }
    let (minutes, _) = parse_field(fields[0], 0, 59, "minute")?;
    let (hours, _) = parse_field(fields[1], 0, 23, "hour")?;
    let (doms, dom_any) = parse_field(fields[2], 1, 31, "day-of-month")?;
    let (months, _) = parse_field(fields[3], 1, 12, "month")?;
    let (dows, dow_any) = parse_field(fields[4], 0, 7, "weekday")?;
    Ok(CronSpec {
        minutes,
        hours,
        doms,
        months,
        dows,
        dom_any,
        dow_any,
    })
}

pub fn validate_cron(expr: &str) -> Result<(), String> {
    parse_cron(expr).map(|_| ())
}

/// First matching minute strictly after `from_ms` (UTC; timezone is stored but not applied in M1b).
pub fn cron_next_after(from_ms: u64, expr: &str) -> Result<u64, String> {
    let spec = parse_cron(expr)?;
    let mut secs = (from_ms / 1000 / 60 + 1) * 60;
    // A year of minutes; avoids unbounded scans for impossible schedules (e.g. Feb 31).
    for _ in 0..(366 * 24 * 60) {
        let iso = iso_from_secs(secs);
        let month: u32 = iso
            .get(5..7)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| "cron time formatting failed".to_string())?;
        let day: u32 = iso.get(8..10).and_then(|s| s.parse().ok()).unwrap_or(0);
        let hour: u32 = iso.get(11..13).and_then(|s| s.parse().ok()).unwrap_or(99);
        let minute: u32 = iso.get(14..16).and_then(|s| s.parse().ok()).unwrap_or(99);
        let days = (secs / 86_400) as i64;
        let dow = ((days + 4).rem_euclid(7)) as u32; // 0 = Sunday
        let dom_ok = spec.doms.contains(&day);
        let dow_ok = spec.dows.contains(&dow) || (dow == 0 && spec.dows.contains(&7));
        let day_ok = if spec.dom_any && spec.dow_any {
            true
        } else if spec.dom_any {
            dow_ok
        } else if spec.dow_any {
            dom_ok
        } else {
            dom_ok || dow_ok
        };
        if spec.months.contains(&month)
            && day_ok
            && spec.hours.contains(&hour)
            && spec.minutes.contains(&minute)
        {
            return Ok(secs * 1000);
        }
        secs += 60;
    }
    Err(format!("cron `{expr}` has no matching time within a year"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_fields_and_errors() {
        assert!(validate_cron("*/5 * * * *").is_ok());
        assert!(validate_cron("0 9 * * 1-5").is_ok());
        assert!(validate_cron("not a cron").is_err());
        assert!(validate_cron("61 * * * *").is_err());
        assert!(validate_cron("* * * *").is_err());
    }

    #[test]
    fn next_after_matches_expected_minute() {
        // 2026-12-29T12:34:00Z
        let base = 1_798_547_640_000u64;
        let next = cron_next_after(base, "*/5 * * * *").unwrap();
        assert_eq!(next, 1_798_547_700_000); // 12:35:00Z
        let tomorrow = cron_next_after(base, "0 9 * * *").unwrap();
        let iso = iso_from_secs(tomorrow / 1000);
        assert!(iso.ends_with("T09:00:00Z"), "iso={iso}");
    }
}
