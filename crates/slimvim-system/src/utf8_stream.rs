use std::io;

use tokio::io::{AsyncRead, AsyncReadExt};

pub(crate) const DEFAULT_STREAM_CHUNK_SIZE: usize = 8 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PipeRead {
    /// Read `raw_bytes` from the stream; `text` is `Some` when complete UTF-8 scalar(s) decoded.
    Data {
        raw_bytes: usize,
        text: Option<String>,
    },
    /// Stream reached EOF or errored; `tail` is `Some` if trailing bytes flushed lossily on EOF.
    Closed { tail: Option<String> },
}

/// Incrementally reads and UTF-8 decodes an optional `AsyncRead` stream.
pub(crate) struct Utf8Pipe<R, const BUF_SIZE: usize = DEFAULT_STREAM_CHUNK_SIZE> {
    reader: Option<R>,
    pending: Vec<u8>,
    buf: [u8; BUF_SIZE],
}

impl<R, const BUF_SIZE: usize> Utf8Pipe<R, BUF_SIZE> {
    pub(crate) fn new(reader: Option<R>) -> Self {
        Self {
            reader,
            pending: Vec::new(),
            buf: [0_u8; BUF_SIZE],
        }
    }

    pub(crate) const fn is_open(&self) -> bool {
        self.reader.is_some()
    }
}

impl<R: AsyncRead + Unpin, const BUF_SIZE: usize> Utf8Pipe<R, BUF_SIZE> {
    /// Reads the next chunk from the underlying stream, decoding incremental UTF-8.
    ///
    /// Cancel-safe for use inside `tokio::select!`: the only `.await` is `reader.read(...)`,
    /// and internal state (`reader`, `pending`) is mutated only after `read` completes.
    pub(crate) async fn next_chunk(&mut self) -> PipeRead {
        match read_stream(&mut self.reader, &mut self.buf).await {
            Ok(0) => {
                self.reader = None;
                let tail = flush_pending_lossy(&mut self.pending);
                PipeRead::Closed {
                    tail: (!tail.is_empty()).then_some(tail),
                }
            }
            Ok(n) => {
                let text = self
                    .buf
                    .get(..n)
                    .map(|chunk| decode_utf8_chunk(&mut self.pending, chunk))
                    .filter(|decoded| !decoded.is_empty());
                PipeRead::Data { raw_bytes: n, text }
            }
            Err(_) => {
                self.reader = None;
                PipeRead::Closed { tail: None }
            }
        }
    }
}

pub(crate) async fn read_stream<R: AsyncRead + Unpin>(
    stream: &mut Option<R>,
    buf: &mut [u8],
) -> io::Result<usize> {
    match stream.as_mut() {
        Some(reader) => reader.read(buf).await,
        None => Ok(0),
    }
}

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

    #[tokio::test]
    async fn utf8_pipe_decodes_split_chunks_and_flushes_on_eof() {
        use tokio::io::AsyncWriteExt;

        let (mut writer, reader) = tokio::io::duplex(64);
        let mut pipe: Utf8Pipe<_> = Utf8Pipe::new(Some(reader));
        assert!(pipe.is_open());

        let crab = "🦀".as_bytes();
        let part1 = crab.get(..2).unwrap_or(&[]);
        let part2 = crab.get(2..).unwrap_or(&[]);

        writer
            .write_all(part1)
            .await
            .unwrap_or_else(|e| panic!("write part1: {e}"));
        assert_eq!(
            pipe.next_chunk().await,
            PipeRead::Data {
                raw_bytes: 2,
                text: None
            }
        );

        writer
            .write_all(part2)
            .await
            .unwrap_or_else(|e| panic!("write part2: {e}"));
        assert_eq!(
            pipe.next_chunk().await,
            PipeRead::Data {
                raw_bytes: 2,
                text: Some("🦀".to_owned())
            }
        );

        // Incomplete trailing bytes flush lossily on EOF and mark pipe closed.
        writer
            .write_all(part1)
            .await
            .unwrap_or_else(|e| panic!("write trailing part1: {e}"));
        assert_eq!(
            pipe.next_chunk().await,
            PipeRead::Data {
                raw_bytes: 2,
                text: None
            }
        );
        drop(writer);

        assert_eq!(
            pipe.next_chunk().await,
            PipeRead::Closed {
                tail: Some("\u{FFFD}".to_owned())
            }
        );
        assert!(!pipe.is_open());
    }
}
