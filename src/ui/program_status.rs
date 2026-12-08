//! Program Status Protocol (OSC 7501) reporting for the host terminal.

use std::io::{self, Write};

const APP_NAME: &str = "lumiere";
const OSC_CLEAR: &[u8] = b"\x1b]7501;state=clear\x1b\\";
const MAX_MSG_DECODED_BYTES: usize = 2048;
const BASE64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramStatus {
    Idle,
    UnreadReplies(usize),
}

impl ProgramStatus {
    pub const fn from_unread_count(unread_threads: usize) -> Self {
        if unread_threads > 0 {
            Self::UnreadReplies(unread_threads)
        } else {
            Self::Idle
        }
    }

    pub fn format_osc_7501(self) -> String {
        match self {
            Self::Idle => format!("\x1b]7501;state=idle:app={APP_NAME}\x1b\\"),
            Self::UnreadReplies(count) => {
                let noun = if count == 1 { "reply" } else { "replies" };
                let msg = format!("{count} unread {noun}");
                let encoded = encode_msg(&msg);
                format!("\x1b]7501;state=done:app={APP_NAME}:msg={encoded}\x1b\\")
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct ProgramStatusTracker {
    last_emitted: Option<ProgramStatus>,
}

impl ProgramStatusTracker {
    pub const fn new() -> Self {
        Self { last_emitted: None }
    }

    pub fn reset(&mut self) {
        self.last_emitted = None;
    }

    pub fn sync<W: Write>(&mut self, writer: &mut W, status: ProgramStatus) -> io::Result<()> {
        if self.last_emitted == Some(status) {
            return Ok(());
        }
        let seq = status.format_osc_7501();
        writer.write_all(seq.as_bytes())?;
        writer.flush()?;
        self.last_emitted = Some(status);
        Ok(())
    }
}

pub fn write_clear<W: Write>(writer: &mut W) -> io::Result<()> {
    writer.write_all(OSC_CLEAR)?;
    writer.flush()
}

fn encode_msg(raw: &str) -> String {
    let mut clean = String::with_capacity(raw.len().min(MAX_MSG_DECODED_BYTES));
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        if clean.len() + ch.len_utf8() > MAX_MSG_DECODED_BYTES {
            break;
        }
        clean.push(ch);
    }
    encode_base64(clean.as_bytes())
}

fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);

        out.push(BASE64_TABLE[usize::from(b0 >> 2)] as char);
        out.push(BASE64_TABLE[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))] as char);
        if chunk.len() > 1 {
            out.push(BASE64_TABLE[usize::from(((b1 & 0x0f) << 2) | (b2 >> 6))] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_TABLE[usize::from(b2 & 0x3f)] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_base64_matches_rfc_4648_and_spec_example() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(
            encode_base64(b"Apply 3 to add, 1 to change, 0 to destroy?"),
            "QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/"
        );
    }

    #[test]
    fn test_encode_msg_strips_control_chars_and_enforces_byte_limit() {
        let with_controls = "hello\n\t\x1b\x7f\u{0085}world";
        assert_eq!(encode_msg(with_controls), encode_base64(b"helloworld"));

        let long_utf8 = "é".repeat(1500); // 3000 bytes (> 2048)
        let encoded = encode_msg(&long_utf8);
        assert!(encoded.len() <= 2732);
        assert_eq!(encoded, encode_base64("é".repeat(1024).as_bytes()));
    }

    #[test]
    fn test_format_osc_7501_states() {
        assert_eq!(
            ProgramStatus::from_unread_count(0).format_osc_7501(),
            "\x1b]7501;state=idle:app=lumiere\x1b\\"
        );
        assert_eq!(
            ProgramStatus::from_unread_count(1).format_osc_7501(),
            format!(
                "\x1b]7501;state=done:app=lumiere:msg={}\x1b\\",
                encode_base64(b"1 unread reply")
            )
        );
        assert_eq!(
            ProgramStatus::from_unread_count(3).format_osc_7501(),
            format!(
                "\x1b]7501;state=done:app=lumiere:msg={}\x1b\\",
                encode_base64(b"3 unread replies")
            )
        );
    }

    #[test]
    fn test_tracker_deduplicates_and_reemits_after_reset() {
        let mut buf: Vec<u8> = Vec::new();
        let mut tracker = ProgramStatusTracker::new();

        tracker.sync(&mut buf, ProgramStatus::Idle).unwrap();
        let after_first = buf.len();
        assert_eq!(buf, b"\x1b]7501;state=idle:app=lumiere\x1b\\");

        // Repeating the same state writes nothing.
        tracker.sync(&mut buf, ProgramStatus::Idle).unwrap();
        assert_eq!(buf.len(), after_first);

        // Transitioning to unread replies emits done, and count changes re-emit.
        buf.clear();
        tracker
            .sync(&mut buf, ProgramStatus::UnreadReplies(1))
            .unwrap();
        assert_eq!(
            String::from_utf8(buf.clone()).unwrap(),
            ProgramStatus::UnreadReplies(1).format_osc_7501()
        );

        buf.clear();
        tracker
            .sync(&mut buf, ProgramStatus::UnreadReplies(1))
            .unwrap();
        assert!(buf.is_empty());

        tracker
            .sync(&mut buf, ProgramStatus::UnreadReplies(2))
            .unwrap();
        assert_eq!(
            String::from_utf8(buf.clone()).unwrap(),
            ProgramStatus::UnreadReplies(2).format_osc_7501()
        );

        // Resetting (e.g. after $EDITOR suspend/resume) forces re-emission.
        buf.clear();
        tracker.reset();
        tracker
            .sync(&mut buf, ProgramStatus::UnreadReplies(2))
            .unwrap();
        assert_eq!(
            String::from_utf8(buf.clone()).unwrap(),
            ProgramStatus::UnreadReplies(2).format_osc_7501()
        );

        // Returning to 0 unread emits idle.
        buf.clear();
        tracker.sync(&mut buf, ProgramStatus::Idle).unwrap();
        assert_eq!(buf, b"\x1b]7501;state=idle:app=lumiere\x1b\\");

        // Clear emits the spec clear sequence.
        buf.clear();
        write_clear(&mut buf).unwrap();
        assert_eq!(buf, b"\x1b]7501;state=clear\x1b\\");
    }

    #[test]
    fn test_tracker_does_not_cache_status_when_write_fails() {
        struct FailingWriter;
        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut tracker = ProgramStatusTracker::new();
        assert!(tracker
            .sync(&mut FailingWriter, ProgramStatus::Idle)
            .is_err());

        let mut buf = Vec::new();
        tracker.sync(&mut buf, ProgramStatus::Idle).unwrap();
        assert_eq!(buf, b"\x1b]7501;state=idle:app=lumiere\x1b\\");
    }
}
