//! Sortable prefixed identifiers for company entities.

use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn now_ms() -> u64 {
    let ms = crate::util::effective_now_ms();
    u64::try_from(ms).unwrap_or(u64::MAX)
}

/// `<prefix>_<13 hex ms><4 hex pid><4 hex counter>` — unique per process and sortable by creation time.
pub fn new_id(prefix: &str) -> String {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let pid = (std::process::id() as u64) & 0xffff;
    format!(
        "{prefix}_{:013x}{:04x}{:04x}",
        now_ms() & 0x1_ffff_ffff_ffff,
        pid,
        n & 0xffff
    )
}

pub fn token(prefix: &str) -> String {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id() as u64;
    let seed = format!(
        "{}:{}:{}:{}:{}",
        prefix,
        now_ms(),
        pid,
        n,
        crate::util::effective_now_ms()
    );
    let a = crate::util::sha256_hex(seed.as_bytes());
    let b = crate::util::sha256_hex(format!("{a}:extra").as_bytes());
    format!("{prefix}{}{}", &a[..24], &b[..24])
}

pub fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in input.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_prefixed_and_unique() {
        let a = new_id("tsk");
        let b = new_id("tsk");
        assert!(a.starts_with("tsk_"));
        assert_ne!(a, b);
        assert_eq!(a.len(), 4 + 13 + 4 + 4);
    }

    #[test]
    fn slugify_basic() {
        assert_eq!(slugify("My Company!"), "my-company");
        assert_eq!(slugify("   "), "default");
    }
}
