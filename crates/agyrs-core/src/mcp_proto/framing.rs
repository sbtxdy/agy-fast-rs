//! Bounded NDJSON and Content-Length framing for the bidirectional MCP JSON-RPC 2.0 peer.

use super::RpcError;
use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WireFormat {
    Ndjson,
    ContentLength,
}

impl WireFormat {
    pub(super) fn encode(self, mut json: String) -> String {
        match self {
            Self::Ndjson => {
                json.push('\n');
                json
            }
            Self::ContentLength => {
                use std::fmt::Write;
                let mut out = String::with_capacity(32 + json.len());
                let _ = write!(out, "Content-Length: {}\r\n\r\n{}", json.len(), json);
                out
            }
        }
    }
}

pub(super) enum ReadFrame {
    Eof,
    Message(WireFormat),
    Invalid(WireFormat, RpcError),
}

fn too_large(format: WireFormat) -> ReadFrame {
    ReadFrame::Invalid(
        format,
        RpcError::invalid_request("JSON-RPC message exceeds maximum frame size (16 MiB)."),
    )
}

pub(super) async fn read_frame<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> io::Result<ReadFrame> {
    match read_bounded_line(reader, buf, max).await? {
        BoundedLine::Eof => return Ok(ReadFrame::Eof),
        BoundedLine::TooLarge => return Ok(too_large(WireFormat::Ndjson)),
        BoundedLine::Line => {}
    }
    let header = buf.split(|b| *b == b':').next().unwrap_or_default();
    if ![b"Content-Length".as_slice(), b"Content-Type"]
        .iter()
        .any(|name| header.eq_ignore_ascii_case(name))
    {
        return Ok(ReadFrame::Message(WireFormat::Ndjson));
    }

    let format = WireFormat::ContentLength;
    let mut length = None;
    let mut valid = true;
    let mut header_bytes = 0usize;
    loop {
        header_bytes = header_bytes.saturating_add(buf.len());
        if header_bytes > 8192 || !buf.is_ascii() {
            valid = false;
        }
        let line = std::str::from_utf8(buf).unwrap_or("").trim();
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("Content-Length") {
                let value = value.trim();
                valid &= length.is_none()
                    && !value.is_empty()
                    && value.bytes().all(|b| b.is_ascii_digit());
                length = value.parse::<u64>().ok();
            }
        } else if !line.is_empty() {
            valid = false;
        }
        buf.clear();
        match read_bounded_line(reader, buf, 8192).await? {
            BoundedLine::TooLarge => valid = false,
            BoundedLine::Eof => return Ok(ReadFrame::Eof),
            BoundedLine::Line if buf == b"\r\n" || buf == b"\n" => break,
            BoundedLine::Line => {}
        }
    }

    let Some(length) = length else {
        return Ok(ReadFrame::Invalid(
            format,
            RpcError::parse_error("Invalid Content-Length header."),
        ));
    };
    buf.clear();
    if !valid || length > max as u64 {
        tokio::io::copy(&mut reader.take(length), &mut tokio::io::sink()).await?;
        return Ok(if valid {
            too_large(format)
        } else {
            ReadFrame::Invalid(
                format,
                RpcError::parse_error("Invalid Content-Length header."),
            )
        });
    }
    buf.resize(length as usize, 0);
    reader.read_exact(buf).await?;
    Ok(ReadFrame::Message(format))
}

pub(super) enum BoundedLine {
    Eof,
    Line,
    TooLarge,
}

pub(super) async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<BoundedLine> {
    let mut overflow = false;
    loop {
        let avail = reader.fill_buf().await?;
        if avail.is_empty() {
            return Ok(if overflow {
                BoundedLine::TooLarge
            } else if buf.is_empty() {
                BoundedLine::Eof
            } else {
                BoundedLine::Line
            });
        }
        let (take, found_nl) = match avail.iter().position(|&b| b == b'\n') {
            Some(idx) => (idx + 1, true),
            None => (avail.len(), false),
        };
        if !overflow {
            if buf.len().saturating_add(take) > max_bytes {
                overflow = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&avail[..take]);
            }
        }
        reader.consume(take);
        if found_nl {
            return Ok(if overflow {
                BoundedLine::TooLarge
            } else {
                BoundedLine::Line
            });
        }
    }
}
