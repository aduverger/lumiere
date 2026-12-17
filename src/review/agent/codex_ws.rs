//! Minimal RFC 6455 WebSocket client over Unix domain sockets for connecting
//! directly to the shared local `codex app-server` daemon socket.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

const MAX_HANDSHAKE_BYTES: usize = 16 * 1024;
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const OPCODE_CONTINUATION: u8 = 0x0;
const OPCODE_TEXT: u8 = 0x1;
const OPCODE_CLOSE: u8 = 0x8;
const OPCODE_PING: u8 = 0x9;
const OPCODE_PONG: u8 = 0xA;

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(super) struct UnixWsWriter {
    stream: UnixStream,
}

impl UnixWsWriter {
    pub fn write_text(&mut self, text: &str) -> io::Result<()> {
        write_client_frame(&mut self.stream, OPCODE_TEXT, text.as_bytes())
    }

    pub fn write_pong(&mut self, payload: &[u8]) -> io::Result<()> {
        write_client_frame(&mut self.stream, OPCODE_PONG, payload)
    }

    pub fn shutdown(&mut self) {
        let _ = write_client_frame(&mut self.stream, OPCODE_CLOSE, &[]);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

pub(super) struct UnixWsReader {
    reader: BufReader<UnixStream>,
}

impl UnixWsReader {
    /// Reads the next complete UTF-8 text message, automatically replying to
    /// server `Ping` frames and reassembling fragmented text frames.
    /// Returns `Ok(None)` on WebSocket `Close` or EOF.
    pub fn read_text_message(
        &mut self,
        pong_sink: &mut impl FnMut(&[u8]),
    ) -> io::Result<Option<String>> {
        let mut assembled: Option<Vec<u8>> = None;
        loop {
            let Some(frame) = read_frame(&mut self.reader)? else {
                return Ok(None);
            };
            match frame.opcode {
                OPCODE_TEXT => {
                    if frame.fin {
                        return Ok(Some(String::from_utf8_lossy(&frame.payload).into_owned()));
                    }
                    assembled = Some(frame.payload);
                }
                OPCODE_CONTINUATION => {
                    let Some(buf) = assembled.as_mut() else {
                        continue;
                    };
                    if buf.len().saturating_add(frame.payload.len()) > MAX_MESSAGE_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "websocket message exceeds size limit",
                        ));
                    }
                    buf.extend_from_slice(&frame.payload);
                    if frame.fin {
                        let bytes = assembled.take().unwrap_or_default();
                        return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
                    }
                }
                OPCODE_PING => pong_sink(&frame.payload),
                OPCODE_CLOSE => return Ok(None),
                _ => {}
            }
        }
    }
}

pub(super) fn connect_unix_websocket(
    socket_path: &Path,
    handshake_timeout: Duration,
) -> Result<(UnixWsWriter, UnixWsReader), String> {
    let mut stream = UnixStream::connect(socket_path)
        .map_err(|err| format!("cannot connect to {}: {err}", socket_path.display()))?;
    let _ = stream.set_read_timeout(Some(handshake_timeout));
    let _ = stream.set_write_timeout(Some(handshake_timeout));

    let key = generate_ws_key();
    let request = format!(
        "GET / HTTP/1.1\r\n\
         Host: localhost\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\
         \r\n"
    );
    stream
        .write_all(request.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|err| format!("websocket handshake write failed: {err}"))?;

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|err| format!("cannot clone unix socket: {err}"))?,
    );
    verify_handshake_response(&mut reader)?;

    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok((UnixWsWriter { stream }, UnixWsReader { reader }))
}

fn verify_handshake_response<R: BufRead>(reader: &mut R) -> Result<(), String> {
    let mut status_line = String::new();
    let read = read_bounded_line(reader, &mut status_line, MAX_HANDSHAKE_BYTES)
        .map_err(|err| format!("websocket handshake read failed: {err}"))?;
    if read == 0 {
        return Err("codex daemon closed connection during handshake".to_string());
    }
    if !status_line.starts_with("HTTP/1.1 101") && !status_line.starts_with("HTTP/1.0 101") {
        return Err(format!(
            "unexpected websocket handshake status: {}",
            status_line.trim()
        ));
    }

    let mut total = read;
    let mut has_upgrade = false;
    loop {
        let mut line = String::new();
        let n = read_bounded_line(reader, &mut line, MAX_HANDSHAKE_BYTES.saturating_sub(total))
            .map_err(|err| format!("websocket header read failed: {err}"))?;
        if n == 0 {
            return Err("truncated websocket handshake headers".to_string());
        }
        total += n;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("upgrade")
                && value.trim().eq_ignore_ascii_case("websocket")
            {
                has_upgrade = true;
            }
        }
    }
    if !has_upgrade {
        return Err("websocket handshake missing Upgrade: websocket header".to_string());
    }
    Ok(())
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    out: &mut String,
    limit: usize,
) -> io::Result<usize> {
    let mut bytes = Vec::new();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.map_or(available.len(), |idx| idx + 1);
        if total + take > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "websocket handshake header exceeds limit",
            ));
        }
        bytes.extend_from_slice(&available[..take]);
        reader.consume(take);
        total += take;
        if newline.is_some() {
            break;
        }
    }
    out.push_str(&String::from_utf8_lossy(&bytes));
    Ok(total)
}

struct WsFrame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

fn read_frame<R: Read>(reader: &mut R) -> io::Result<Option<WsFrame>> {
    let mut header = [0u8; 2];
    if !read_exact_or_eof(reader, &mut header)? {
        return Ok(None);
    }
    let fin = (header[0] & 0x80) != 0;
    let opcode = header[0] & 0x0F;
    let masked = (header[1] & 0x80) != 0;
    let len_code = header[1] & 0x7F;

    let payload_len: usize = match len_code {
        0..=125 => usize::from(len_code),
        126 => {
            let mut ext = [0u8; 2];
            reader.read_exact(&mut ext)?;
            usize::from(u16::from_be_bytes(ext))
        }
        _ => {
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext)?;
            let raw = u64::from_be_bytes(ext);
            usize::try_from(raw).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "websocket frame too large")
            })?
        }
    };
    if payload_len > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "websocket frame exceeds size limit",
        ));
    }

    let mask = if masked {
        let mut key = [0u8; 4];
        reader.read_exact(&mut key)?;
        Some(key)
    } else {
        None
    };

    let mut payload = vec![0u8; payload_len];
    reader.read_exact(&mut payload)?;
    if let Some(key) = mask {
        for (idx, byte) in payload.iter_mut().enumerate() {
            *byte ^= key[idx & 3];
        }
    }

    Ok(Some(WsFrame {
        fin,
        opcode,
        payload,
    }))
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated websocket frame header",
                ));
            }
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

fn write_client_frame<W: Write>(writer: &mut W, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mask = next_mask_key();
    let mut header = Vec::with_capacity(14);
    header.push(0x80 | opcode);
    let len = payload.len();
    if len < 126 {
        header.push(0x80 | u8::try_from(len).unwrap_or(0));
    } else if let Ok(len16) = u16::try_from(len) {
        header.push(0x80 | 0x7E);
        header.extend_from_slice(&len16.to_be_bytes());
    } else {
        header.push(0x80 | 0x7F);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    header.extend_from_slice(&mask);

    let mut masked = Vec::with_capacity(len);
    for (idx, &byte) in payload.iter().enumerate() {
        masked.push(byte ^ mask[idx & 3]);
    }
    writer.write_all(&header)?;
    writer.write_all(&masked)?;
    writer.flush()
}

fn next_mask_key() -> [u8; 4] {
    let digest = hash_nonce();
    [digest[0], digest[1], digest[2], digest[3]]
}

fn generate_ws_key() -> String {
    let digest = hash_nonce();
    base64_encode(&digest[..16])
}

fn hash_nonce() -> [u8; 32] {
    let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut hasher = Sha256::new();
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(seq.to_le_bytes());
    hasher.update(now.to_le_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&hasher.finalize());
    out
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}
