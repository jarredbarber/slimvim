/// Incrementally decodes UTF-8 byte chunks, buffering incomplete trailing sequences across reads.
pub(crate) fn decode_utf8_chunk(pending: &mut Vec<u8>, chunk: &[u8]) -> String {
    pending.extend_from_slice(chunk);
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(valid) => {
                out.push_str(valid);
                pending.clear();
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if let Some(prefix) = pending.get(..valid_len)
                    && let Ok(valid) = std::str::from_utf8(prefix)
                {
                    out.push_str(valid);
                }
                if let Some(invalid_len) = err.error_len() {
                    out.push('\u{FFFD}');
                    let drain_to = valid_len.saturating_add(invalid_len).min(pending.len());
                    pending.drain(..drain_to);
                } else {
                    pending.drain(..valid_len);
                    break;
                }
            }
        }
    }
    out
}

/// Flushes any trailing incomplete UTF-8 sequence as replacement characters at EOF.
pub(crate) fn flush_pending_lossy(pending: &mut Vec<u8>) -> String {
    if pending.is_empty() {
        return String::new();
    }
    let out = String::from_utf8_lossy(pending).into_owned();
    pending.clear();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_utf8_chunk_handles_split_multibyte_sequences() {
        let mut pending = Vec::new();
        // '🦀' is 4 bytes: F0 9F A6 80
        let crab = "🦀".as_bytes();
        let part1 = crab.get(..2).unwrap_or(&[]);
        let part2 = crab.get(2..).unwrap_or(&[]);

        assert_eq!(decode_utf8_chunk(&mut pending, part1), "");
        assert_eq!(decode_utf8_chunk(&mut pending, part2), "🦀");
        assert!(pending.is_empty());

        // Trailing incomplete sequence flushes as replacement character on EOF.
        assert_eq!(decode_utf8_chunk(&mut pending, part1), "");
        assert_eq!(flush_pending_lossy(&mut pending), "\u{FFFD}");
        assert!(pending.is_empty());
    }
}
