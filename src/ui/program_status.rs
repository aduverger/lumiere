//! Program Status Protocol (OSC 7501) reporting for the host terminal.

use std::io::{self, Write};

const APP_NAME: &str = "lumiere";
const RECORD_ID: &str = APP_NAME;
const OSC_CLEAR: &[u8] = b"\x1b]7501;state=clear:id=lumiere\x1b\\";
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
            Self::Idle => format!("\x1b]7501;state=idle:id={RECORD_ID}:app={APP_NAME}\x1b\\"),
            Self::UnreadReplies(count) => {
                let noun = if count == 1 { "reply" } else { "replies" };
                let msg = format!("{count} unread {noun}");
                let encoded = encode_base64(msg.as_bytes());
                format!("\x1b]7501;state=done:id={RECORD_ID}:app={APP_NAME}:msg={encoded}\x1b\\")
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
    fn test_format_osc_7501_wire_sequences() {
        assert_eq!(
            ProgramStatus::from_unread_count(0).format_osc_7501(),
            "\x1b]7501;state=idle:id=lumiere:app=lumiere\x1b\\"
        );
        // Covers all three RFC 4648 base64 padding remainders (len % 3 == 2, 1, 0).
        assert_eq!(
            ProgramStatus::from_unread_count(1).format_osc_7501(),
            "\x1b]7501;state=done:id=lumiere:app=lumiere:msg=MSB1bnJlYWQgcmVwbHk=\x1b\\"
        );
        assert_eq!(
            ProgramStatus::from_unread_count(3).format_osc_7501(),
            "\x1b]7501;state=done:id=lumiere:app=lumiere:msg=MyB1bnJlYWQgcmVwbGllcw==\x1b\\"
        );
        assert_eq!(
            ProgramStatus::from_unread_count(100).format_osc_7501(),
            "\x1b]7501;state=done:id=lumiere:app=lumiere:msg=MTAwIHVucmVhZCByZXBsaWVz\x1b\\"
        );

        let mut buf = Vec::new();
        write_clear(&mut buf).unwrap();
        assert_eq!(buf, b"\x1b]7501;state=clear:id=lumiere\x1b\\");
    }

    #[test]
    fn test_tracker_deduplicates_retries_failed_writes_and_reemits_after_reset() {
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
        // A failed write must not suppress the subsequent retry.
        tracker.sync(&mut buf, ProgramStatus::Idle).unwrap();
        assert_eq!(buf, b"\x1b]7501;state=idle:id=lumiere:app=lumiere\x1b\\");

        // Repeating the same state writes nothing.
        buf.clear();
        tracker.sync(&mut buf, ProgramStatus::Idle).unwrap();
        assert!(buf.is_empty());

        // Transitioning to unread replies emits done; unchanged count stays silent; new count re-emits.
        tracker
            .sync(&mut buf, ProgramStatus::UnreadReplies(1))
            .unwrap();
        assert_eq!(
            buf,
            b"\x1b]7501;state=done:id=lumiere:app=lumiere:msg=MSB1bnJlYWQgcmVwbHk=\x1b\\"
        );

        buf.clear();
        tracker
            .sync(&mut buf, ProgramStatus::UnreadReplies(1))
            .unwrap();
        assert!(buf.is_empty());

        tracker
            .sync(&mut buf, ProgramStatus::UnreadReplies(3))
            .unwrap();
        assert_eq!(
            buf,
            b"\x1b]7501;state=done:id=lumiere:app=lumiere:msg=MyB1bnJlYWQgcmVwbGllcw==\x1b\\"
        );

        // Resetting (after $EDITOR suspend/resume) forces re-emission of the same status.
        buf.clear();
        tracker.reset();
        tracker
            .sync(&mut buf, ProgramStatus::UnreadReplies(3))
            .unwrap();
        assert_eq!(
            buf,
            b"\x1b]7501;state=done:id=lumiere:app=lumiere:msg=MyB1bnJlYWQgcmVwbGllcw==\x1b\\"
        );

        buf.clear();
        tracker.sync(&mut buf, ProgramStatus::Idle).unwrap();
        assert_eq!(buf, b"\x1b]7501;state=idle:id=lumiere:app=lumiere\x1b\\");
    }
}
