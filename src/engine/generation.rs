use std::{
    borrow::Cow,
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use super::Error;

static LAST_GENERATION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn literal_name(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > 255
        || matches!(name, "." | "..")
        || name.starts_with(['-', '+', '_'])
        || name.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        || name.contains(['*', '?', ',', '#', ':', '/', '\\', '<', '>', '|', '"'])
    {
        return Err(Error::InvalidInput("expected a literal index or alias name"));
    }
    Ok(())
}

pub(super) fn generation_prefix(alias: &str) -> Cow<'_, str> {
    if alias.len() > 234 || alias.to_lowercase() != alias {
        return Cow::Owned(marker("sigmie", alias));
    }
    Cow::Borrowed(alias)
}

pub(super) fn next_generation(alias: &str) -> String {
    let micros = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock precedes the Unix epoch")
        .as_micros() as u64;
    let timestamp = reserve_generation(&LAST_GENERATION, micros);
    format!("{}_{}", generation_prefix(alias), utc_timestamp(timestamp))
}

fn reserve_generation(clock: &AtomicU64, micros: u64) -> u64 {
    clock.fetch_max(micros, Ordering::Relaxed);
    clock.fetch_add(1, Ordering::Relaxed)
}

fn utc_timestamp(micros: u64) -> String {
    let micros = i64::try_from(micros).expect("current time in signed epoch microseconds");
    chrono::DateTime::from_timestamp_micros(micros)
        .expect("current time is a representable UTC timestamp")
        .format("%Y%m%d%H%M%S%6f")
        .to_string()
}

// Match PHP's SHA-256 marker names so pending generations can be discovered on either client.
pub(super) fn marker(prefix: &str, name: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, name.as_bytes());
    let mut marker = format!("{prefix}-");
    for byte in digest.as_ref() {
        write!(marker, "{byte:02x}").expect("writing to a String cannot fail");
    }
    marker
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn php_generation_names_use_utc_microseconds_and_sha256() {
        // IndexUpdateTest::test_update_and_rebuild_get_a_new_index_while_the_clock_is_frozen
        let frozen = AtomicU64::new(0);
        let reading = 1_709_210_096_123_456;
        assert_eq!(reserve_generation(&frozen, reading), reading);
        assert_eq!(reserve_generation(&frozen, reading), reading + 1);
        assert_eq!(reserve_generation(&frozen, reading), reading + 2);
        assert_eq!(utc_timestamp(0), "19700101000000000000");
        // IndexBuilderTest::index_name_is_current_timestamp
        assert_eq!(utc_timestamp(1_577_923_199_000_000), "20200101235959000000");
        assert_eq!(utc_timestamp(1_709_210_096_123_456), "20240229123456123456");
        // IndexAddressedTest::test_physical_index_names_follow_utc_through_the_fall_dst_transition
        assert_eq!(utc_timestamp(1_730_613_599_000_000), "20241103055959000000");
        assert_eq!(utc_timestamp(1_730_613_600_000_000), "20241103060000000000");
        assert_eq!(
            marker("prefix", "abc"),
            "prefix-ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            marker("prefix", &"a".repeat(100)),
            "prefix-2816597888e4a0d3a36b82b83316ab32680eb8f00f8cd3b904d681246d285a0e"
        );
        assert!(next_generation("movies") < next_generation("movies"));
        assert_eq!(generation_prefix(&"é".repeat(117)).len(), 234);
        assert!(generation_prefix(&"é".repeat(118)).starts_with("sigmie-"));
        assert!(generation_prefix("Movies").starts_with("sigmie-"));
    }
}
