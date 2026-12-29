//! `apps/server/src/device/mjpegStillFrame.ts`: browsers show a frame of an MJPEG stream only once
//! the next one begins, so the last frame of a picture that stands still is sent twice.

use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::Duration;

use axum::body::Bytes;
use futures::stream::{self, BoxStream};
use futures::{Stream, StreamExt as _};
use regex::Regex;

const STILL_FRAME_DELAY: Duration = Duration::from_millis(100);
const HEADER_END: &[u8] = b"\r\n\r\n";
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Simulator frames are far smaller; a larger claim is unknown framing, not something to keep.
const MAX_PART_BYTES: usize = 16 * 1024 * 1024;

fn part_length(head: &[u8]) -> Option<usize> {
    static LENGTH: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?im)^content-length:\s*(\d+)\s*$").ok());
    if !head.starts_with(b"--") {
        return None;
    }
    let head = String::from_utf8_lossy(head);
    let length = LENGTH.as_ref()?.captures(&head)?[1].parse().ok()?;
    (length <= MAX_PART_BYTES).then_some(length)
}

/// Follows the hub's framing (`--frame`, `Content-Length`, an empty line, the body, a line end) and
/// keeps the last complete part as pieces of what passed, so frames are never copied. Any other
/// framing turns it off, and the rest just passes.
#[derive(Default)]
struct Parts {
    pieces: Vec<Bytes>,
    size: usize,
    end: Option<usize>,
    is_lost: bool,
    /// The last complete part, while the stream is between two.
    still: Option<Vec<Bytes>>,
}

impl Parts {
    /// Where the part that `rest` goes on with ends. `None` while its head is not complete.
    fn end(&self, rest: &[u8]) -> Result<Option<usize>, ()> {
        let mut head = self.pieces.concat();
        head.extend(&rest[..rest.len().min(MAX_HEADER_BYTES + HEADER_END.len())]);
        let found = head
            .windows(HEADER_END.len())
            .position(|bytes| bytes == HEADER_END);
        match found {
            None if head.len() <= MAX_HEADER_BYTES => Ok(None),
            Some(at) if at <= MAX_HEADER_BYTES => {
                let length = part_length(&head[..at]).ok_or(())?;
                Ok(Some(at + HEADER_END.len() + length + 2))
            }
            _ => Err(()),
        }
    }

    fn ends_with_line(&self) -> bool {
        let mut last = self
            .pieces
            .iter()
            .rev()
            .flat_map(|piece| piece.iter().rev());
        last.next() == Some(&b'\n') && last.next() == Some(&b'\r')
    }

    /// The last part that `rest` completes.
    fn follow(&mut self, mut rest: Bytes) -> Result<Option<Vec<Bytes>>, ()> {
        let mut part = None;
        while !rest.is_empty() {
            if self.end.is_none() {
                self.end = self.end(&rest)?;
            }
            let wanted = self
                .end
                .map_or(rest.len(), |end| end.saturating_sub(self.size));
            let taken = rest.split_to(wanted.min(rest.len()));
            self.size += taken.len();
            self.pieces.push(taken);
            if self.end.is_none_or(|end| self.size < end) {
                break;
            }
            if !self.ends_with_line() {
                return Err(());
            }
            part = Some(std::mem::take(&mut self.pieces));
            self.size = 0;
            self.end = None;
        }
        Ok(part)
    }

    fn feed(&mut self, chunk: &Bytes) {
        if self.is_lost {
            return;
        }
        match self.follow(chunk.clone()) {
            Ok(part) if self.size == 0 => self.still = part.or(self.still.take()),
            Ok(_) => self.still = None,
            Err(()) => {
                *self = Self {
                    is_lost: true,
                    ..Self::default()
                };
            }
        }
    }
}

/// `repeatStillFrame`: sends the last frame again, once, when the stream goes quiet between frames.
pub(super) fn repeat_still_frame<E: Send + 'static>(
    body: BoxStream<'static, Result<Bytes, E>>,
) -> impl Stream<Item = Result<Bytes, E>> + Send + 'static {
    let start = (body, Parts::default(), VecDeque::new());
    stream::unfold(start, |(mut body, mut parts, mut again)| async move {
        loop {
            if let Some(piece) = again.pop_front() {
                return Some((Ok(piece), (body, parts, again)));
            }
            let next = if parts.still.is_none() {
                body.next().await
            } else {
                match tokio::time::timeout(STILL_FRAME_DELAY, body.next()).await {
                    Ok(next) => next,
                    Err(_) => {
                        again.extend(parts.still.take().into_iter().flatten());
                        continue;
                    }
                }
            };
            let chunk = next?;
            if let Ok(chunk) = &chunk {
                parts.feed(chunk);
            }
            return Some((chunk, (body, parts, again)));
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::convert::Infallible;

    use futures::channel::mpsc;
    use pretty_assertions::assert_eq;

    use super::*;

    fn part(body: &str) -> String {
        let length = body.len();
        format!("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {length}\r\n\r\n{body}\r\n")
    }

    fn texts(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    /// What passes when each of `chunks` comes a second after the one before.
    async fn passed(chunks: &[&str]) -> Vec<String> {
        let (sender, receiver) = mpsc::unbounded::<Result<Bytes, Infallible>>();
        let chunks: Vec<Bytes> = chunks
            .iter()
            .map(|chunk| Bytes::from((*chunk).to_owned()))
            .collect();
        tokio::spawn(async move {
            for chunk in chunks {
                sender.unbounded_send(Ok(chunk)).unwrap();
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        let passed = repeat_still_frame(receiver.boxed());
        let passed: Vec<_> = passed.collect().await;
        passed
            .into_iter()
            .map(|chunk| String::from_utf8(chunk.unwrap().to_vec()).unwrap())
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn sends_a_frame_that_stands_still_once_more() {
        let (one, two) = (part("one"), part("two"));
        assert_eq!(
            passed(&[&one, &two]).await,
            texts(&[&one, &one, &two, &two])
        );
        // Only the last of several at once.
        let both = format!("{one}{two}");
        assert_eq!(passed(&[&both]).await, texts(&[&both, &two]));
        // In the pieces that it came in, and not while one is under way.
        let (head, tail) = one.split_at(20);
        assert_eq!(
            passed(&[head, tail]).await,
            texts(&[head, tail, head, tail])
        );
        let (start, end) = two.split_at(two.len() - 1);
        let joined = format!("{one}{start}");
        assert_eq!(
            passed(&[&joined, end]).await,
            texts(&[&joined, end, start, end])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn only_passes_what_it_does_not_know() {
        let one = part("one");
        for other in [
            "no part\r\n\r\n",
            "--frame\r\n\r\nno length",
            "--frame\r\nContent-Length: 99999999\r\n\r\n",
            "--frame\r\nContent-Length: 1\r\n\r\nabc",
        ] {
            assert_eq!(
                passed(&[other, &one]).await,
                texts(&[other, &one]),
                "{other}"
            );
        }
        let long = "-".repeat(MAX_HEADER_BYTES + 1);
        assert_eq!(passed(&[&long, &one]).await, texts(&[&long, &one]));
    }
}
