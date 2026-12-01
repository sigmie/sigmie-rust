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
    let seconds = micros / 1_000_000;
    // Convert days since the Unix epoch to a Gregorian date using 400-year cycles.
    let days = seconds / 86_400 + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_offset = (5 * day_of_year + 2) / 153;
    let month = (month_offset + 2) % 12 + 1;
    let day = day_of_year - (153 * month_offset + 2) / 5 + 1;
    let year = year + u64::from(month <= 2);
    let hour = seconds / 3_600 % 24;
    let minute = seconds / 60 % 60;
    let second = seconds % 60;
    let fraction = micros % 1_000_000;
    format!("{year:04}{month:02}{day:02}{hour:02}{minute:02}{second:02}{fraction:06}")
}

// Match the PHP SHA-256 marker names so pending generations can be discovered on either client.
pub(super) fn marker(prefix: &str, name: &str) -> String {
    const ROUND: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut hash: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut bytes = name.as_bytes().to_vec();
    bytes.push(0x80);
    bytes.resize((bytes.len() + 8).next_multiple_of(64) - 8, 0);
    bytes.extend_from_slice(&(name.len() as u64 * 8).to_be_bytes());

    for block in bytes.chunks_exact(64) {
        let mut words = [0u32; 64];
        for (word, bytes) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes(bytes.try_into().expect("a word is four bytes"));
        }
        let mix = |word: u32, left, right, shift| {
            word.rotate_right(left) ^ word.rotate_right(right) ^ (word >> shift)
        };
        for i in 16..64 {
            words[i] = words[i - 16]
                .wrapping_add(mix(words[i - 15], 7, 18, 3))
                .wrapping_add(words[i - 7])
                .wrapping_add(mix(words[i - 2], 17, 19, 10));
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = hash;
        for (word, constant) in words.into_iter().zip(ROUND) {
            let choose = (e & f) ^ (!e & g);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let first = h
                .wrapping_add(e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
                .wrapping_add(choose)
                .wrapping_add(constant)
                .wrapping_add(word);
            let second = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22))
                .wrapping_add(majority);
            [a, b, c, d, e, f, g, h] = [
                first.wrapping_add(second), a, b, c, d.wrapping_add(first), e, f, g,
            ];
        }
        for (state, word) in hash.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *state = state.wrapping_add(word);
        }
    }

    let mut marker = format!("{prefix}-");
    for word in hash {
        write!(marker, "{word:08x}").expect("writing to a String cannot fail");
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
        assert_eq!(utc_timestamp(1_709_210_096_123_456), "20240229123456123456");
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
