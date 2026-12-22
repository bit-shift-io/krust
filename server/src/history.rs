//! The retained output log, and the boundaries it may be cut at.
//!
//! The client is a stateful VT parser, so a replay must never start or stop
//! inside an escape sequence or a UTF-8 character: whatever follows would be
//! parsed as something else (literal `;255m` painted into the grid).

use std::collections::VecDeque;

/// Keep 512 KB scrollback buffer per session.
pub(crate) const MAX_HISTORY_BYTES: usize = 1024 * 512;

/// Longest unfinished sequence held back before it is published anyway.
const MAX_HELD_BYTES: usize = 64 * 1024;

/// A byte offset into a session's PTY output stream.
///
/// The stream is the concatenation of every byte the PTY has ever produced,
/// numbered from 0. Both the retained log and each client connection track a
/// position in it, so a client that falls behind can be handed exactly the
/// bytes it missed instead of a re-run of bytes it already parsed.
pub(crate) type StreamOffset = u64;

/// Just enough of a VT parser to know when one is between sequences.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Scan {
    #[default]
    Ground,
    /// Inside a UTF-8 character with this many bytes to come.
    Utf8(u8),
    Escape,
    EscapeIntermediate,
    Csi,
    Osc,
    /// DCS, SOS, PM or APC: ended by `ESC \`, not by BEL.
    Str,
}

impl Scan {
    fn step(self, b: u8) -> Scan {
        match (self, b) {
            (Scan::Utf8(n), 0x80..=0xbf) => {
                if n > 1 {
                    Scan::Utf8(n - 1)
                } else {
                    Scan::Ground
                }
            }
            (Scan::Ground | Scan::Utf8(_), _) => match b {
                0x1b => Scan::Escape,
                0xc2..=0xdf => Scan::Utf8(1),
                0xe0..=0xef => Scan::Utf8(2),
                0xf0..=0xf4 => Scan::Utf8(3),
                _ => Scan::Ground,
            },
            (_, 0x1b) => Scan::Escape,
            (_, 0x18 | 0x1a) => Scan::Ground,
            (Scan::Osc, 0x07) => Scan::Ground,
            (Scan::Osc | Scan::Str, _) => self,
            // Other control characters act without ending the sequence.
            (_, 0x00..=0x1f | 0x7f) => self,
            (Scan::Escape, b'[') => Scan::Csi,
            (Scan::Escape, b']') => Scan::Osc,
            (Scan::Escape, b'P' | b'X' | b'^' | b'_') => Scan::Str,
            (Scan::Escape | Scan::EscapeIntermediate, 0x20..=0x2f) => Scan::EscapeIntermediate,
            (Scan::Csi, 0x20..=0x3f) => Scan::Csi,
            _ => Scan::Ground,
        }
    }
}

/// Holds back the unfinished tail of each PTY read, so everything published
/// ends between sequences.
#[derive(Default)]
pub(crate) struct Splitter {
    scan: Scan,
    held: Vec<u8>,
}

impl Splitter {
    /// Add a read; returns what is now ready to publish.
    pub(crate) fn push(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        let before = self.held.len();
        let mut cut = None;
        for (i, &b) in data.iter().enumerate() {
            self.scan = self.scan.step(b);
            if self.scan == Scan::Ground {
                cut = Some(before + i + 1);
            }
        }
        self.held.extend_from_slice(data);
        match cut {
            Some(cut) => {
                let rest = self.held.split_off(cut);
                Some(std::mem::replace(&mut self.held, rest))
            }
            None if self.held.len() > MAX_HELD_BYTES => self.flush(),
            None => None,
        }
    }

    /// Whatever is still held, for when the stream ends.
    pub(crate) fn flush(&mut self) -> Option<Vec<u8>> {
        (!self.held.is_empty()).then(|| std::mem::take(&mut self.held))
    }
}

/// What a client that has consumed up to some offset still needs before the
/// stream it is parsing is contiguous again.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Resync {
    /// Already current; nothing to send.
    UpToDate,
    /// Exactly the missing tail. It continues the client's own bytes, so the
    /// parser resumes exactly where it left off.
    Tail(Vec<u8>),
    /// The client's position has aged out of the retained window, so no
    /// contiguous tail exists. It must drop its parser state and start over.
    FullReset,
}

/// The last `max` bytes (or a little fewer) of a session's output.
pub(crate) struct History {
    bytes: VecDeque<u8>,
    /// Absolute offset of `bytes[0]`.
    start: StreamOffset,
    /// Parser state just before `bytes[0]`; ground except after a sequence
    /// longer than the whole window.
    head: Scan,
    max: usize,
}

impl History {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            start: 0,
            head: Scan::Ground,
            max,
        }
    }

    pub(crate) fn push(&mut self, data: &[u8]) {
        self.bytes.extend(data);
        if self.bytes.len() > self.max {
            self.trim();
        }
    }

    /// Drop the oldest bytes, cutting between sequences.
    fn trim(&mut self) {
        let need = self.bytes.len() - self.max;
        let mut cut = 0;
        for &b in &self.bytes {
            if cut >= need && self.head == Scan::Ground {
                break;
            }
            self.head = self.head.step(b);
            cut += 1;
        }
        self.bytes.drain(..cut);
        self.start += cut as StreamOffset;
    }

    /// Absolute offset just past the last retained byte.
    pub(crate) fn end(&self) -> StreamOffset {
        self.start + self.bytes.len() as StreamOffset
    }

    fn copy(&self, from: usize, to: usize) -> Vec<u8> {
        let (a, b) = self.bytes.as_slices();
        let mut out = Vec::with_capacity(to - from);
        out.extend_from_slice(&a[from.min(a.len())..to.min(a.len())]);
        out.extend_from_slice(&b[from.saturating_sub(a.len())..to.saturating_sub(a.len())]);
        out
    }

    /// The retained bytes before `upto`, starting between sequences: what a
    /// freshly reset client can replay.
    pub(crate) fn before(&self, upto: StreamOffset) -> Vec<u8> {
        let to = (upto.saturating_sub(self.start) as usize).min(self.bytes.len());
        let mut head = self.head;
        let mut from = 0;
        for &b in &self.bytes {
            if head == Scan::Ground || from >= to {
                break;
            }
            head = head.step(b);
            from += 1;
        }
        self.copy(from, to)
    }

    /// Plan the catch-up for a client at `sent_upto`.
    pub(crate) fn resync(&self, sent_upto: StreamOffset) -> Resync {
        if sent_upto >= self.end() {
            Resync::UpToDate
        } else if sent_upto < self.start {
            Resync::FullReset
        } else {
            let from = (sent_upto - self.start) as usize;
            Resync::Tail(self.copy(from, self.bytes.len()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history(max: usize, pushes: &[&[u8]]) -> History {
        let mut h = History::new(max);
        for p in pushes {
            h.push(p);
        }
        h
    }

    fn all(h: &History) -> Vec<u8> {
        h.before(h.end())
    }

    fn split(reads: &[&[u8]]) -> Vec<Vec<u8>> {
        let mut s = Splitter::default();
        reads.iter().filter_map(|r| s.push(r)).collect()
    }

    #[test]
    fn output_is_published_only_between_sequences() {
        let cases: [(&[u8], &[u8]); 6] = [
            (b"a\x1b[38;5", b";1mb"),
            (b"a\x1b]0;title", b"\x07b"),
            (b"a\x1b]8;;u\x1b", b"\\b"),
            (b"a\x1bP+q", b"\x07\x1b\\b"),
            (b"a\x1b(", b"0b"),
            (b"a\xe2\x82", b"\xacb"),
        ];
        for (first, second) in cases {
            let out = split(&[first, second]);
            assert_eq!(out[0], b"a", "{first:?}");
            assert_eq!(out[1], [&first[1..], second].concat(), "{first:?}");
        }
    }

    #[test]
    fn invalid_utf8_and_cancelled_sequences_are_not_held() {
        assert_eq!(split(&[b"\xff\xe2a"]), [b"\xff\xe2a".to_vec()]);
        assert_eq!(split(&[b"\x1b[3\x18"]), [b"\x1b[3\x18".to_vec()]);
    }

    #[test]
    fn an_endless_sequence_is_published_eventually() {
        let mut s = Splitter::default();
        assert_eq!(s.push(b"\x1b]0;"), None);
        let out = s.push(&vec![b'x'; MAX_HELD_BYTES]).expect("published");
        assert_eq!(out.len(), MAX_HELD_BYTES + 4);
    }

    #[test]
    fn trim_never_starts_mid_escape_sequence() {
        let data: &[u8] = b"aaaa\x1b[?1006lbbbb";
        // A budget that would cut inside "\x1b[?1006l".
        let h = history(9, &[data]);
        assert_eq!(all(&h), b"bbbb");
        assert_eq!(h.end(), data.len() as u64);
    }

    #[test]
    fn trim_never_splits_a_utf8_scalar() {
        let h = history(9, &["éééééééé".as_bytes(), "é".as_bytes()]);
        assert_eq!(all(&h), "éééé".as_bytes());
    }

    #[test]
    fn the_window_stays_under_its_budget() {
        let mut h = History::new(4096);
        for _ in 0..200 {
            h.push(&[b'x'; 1024]);
        }
        assert_eq!(all(&h).len(), 4096);
        assert_eq!(h.end(), 200 * 1024);
    }

    #[test]
    fn a_window_left_inside_a_sequence_replays_from_the_next_boundary() {
        let mut h = History::new(8);
        h.push(b"\x1b]0;aaaaaaaaaaaa");
        h.push(b"bb\x07ok");
        assert_eq!(all(&h), b"ok");
    }

    #[test]
    fn resync_sends_only_the_missing_tail() {
        let h = history(4096, &[b"abc", b"def"]);
        assert_eq!(h.resync(2), Resync::Tail(b"cdef".to_vec()));
        assert_eq!(h.resync(0), Resync::Tail(b"abcdef".to_vec()));
        assert_eq!(h.resync(6), Resync::UpToDate);
        assert_eq!(h.resync(99), Resync::UpToDate);
    }

    #[test]
    fn resync_requests_a_reset_when_the_client_aged_out() {
        let h = history(4, &[b"abcdef"]);
        assert_eq!(h.resync(1), Resync::FullReset);
        assert_eq!(h.resync(2), Resync::Tail(b"cdef".to_vec()));
    }

    #[test]
    fn a_wrapped_buffer_is_copied_whole() {
        let mut h = History::new(8);
        for chunk in [b"abc", b"def", b"ghi", b"jkl", b"mno"] {
            h.push(chunk);
        }
        assert_eq!(all(&h), b"hijklmno");
        assert_eq!(h.before(h.end() - 3), b"hijkl");
        assert_eq!(h.resync(13), Resync::Tail(b"no".to_vec()));
    }
}
