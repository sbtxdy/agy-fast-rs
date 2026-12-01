//! Multi-encoding text decoding/encoding with UTF-16 BOM, GB18030, and EOL preservation.

use std::borrow::Cow;
use std::io::Read;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Gb18030,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestedEncoding {
    Auto,
    Utf8,
    Utf16Le,
    Utf16Be,
    Gb18030,
    Gbk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Utf16BomKind {
    Le,
    Be,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedText {
    pub encoding: DetectedEncoding,
    pub has_bom: bool,
    /// BOM-stripped text retaining original line endings.
    pub raw_content: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EolInfo {
    pub eol: &'static str,
    pub mixed_eol: bool,
}

#[derive(Debug, Error)]
pub enum TextEncodingError {
    #[error("Binary file cannot be read as text: {0}")]
    BinaryFile(String),
    #[error("{0}")]
    Encoding(String),
    #[error("Failed to read file {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

pub fn has_utf8_bom(buf: &[u8]) -> bool {
    buf.len() >= 3 && buf[0] == 0xEF && buf[1] == 0xBB && buf[2] == 0xBF
}

pub fn detect_utf16_bom(buf: &[u8]) -> Option<Utf16BomKind> {
    if buf.len() < 2 {
        return None;
    }
    if buf[0] == 0xFF && buf[1] == 0xFE {
        // Distinguish UTF-32 LE BOM (FF FE 00 00) from UTF-16 LE.
        if buf.len() >= 4 && buf[2] == 0x00 && buf[3] == 0x00 {
            return None;
        }
        return Some(Utf16BomKind::Le);
    }
    if buf[0] == 0xFE && buf[1] == 0xFF {
        return Some(Utf16BomKind::Be);
    }
    None
}

pub fn is_likely_binary(buf: &[u8]) -> bool {
    let limit = buf.len().min(8192);
    buf[..limit].contains(&0)
}

fn has_utf16_nul_code_unit(payload: &[u8]) -> bool {
    let limit = (payload.len() - (payload.len() % 2)).min(8192);
    payload[..limit]
        .as_chunks::<2>()
        .0
        .iter()
        .any(|pair| pair[0] == 0 && pair[1] == 0)
}

pub fn is_likely_binary_text_buffer(
    buf: &[u8],
    encoding: Option<RequestedEncoding>,
    file_size: Option<usize>,
) -> bool {
    let total_len = file_size.unwrap_or(buf.len());
    match encoding {
        Some(RequestedEncoding::Utf16Le) | Some(RequestedEncoding::Utf16Be) => {
            if !total_len.is_multiple_of(2) {
                return true;
            }
            if encoding == Some(RequestedEncoding::Utf16Le)
                && buf.len() >= 4
                && buf[..4] == [0xFF, 0xFE, 0x00, 0x00]
            {
                return true;
            }
            let bom = detect_utf16_bom(buf);
            let has_matching = (encoding == Some(RequestedEncoding::Utf16Le)
                && bom == Some(Utf16BomKind::Le))
                || (encoding == Some(RequestedEncoding::Utf16Be) && bom == Some(Utf16BomKind::Be));
            has_utf16_nul_code_unit(if has_matching { &buf[2..] } else { buf })
        }
        Some(RequestedEncoding::Utf8 | RequestedEncoding::Gb18030 | RequestedEncoding::Gbk) => {
            is_likely_binary(buf)
        }
        None | Some(RequestedEncoding::Auto) => {
            if detect_utf16_bom(buf).is_some() {
                if !total_len.is_multiple_of(2) {
                    return true;
                }
                has_utf16_nul_code_unit(&buf[2..])
            } else {
                is_likely_binary(buf)
            }
        }
    }
}

pub fn normalize_requested_encoding(raw: &str) -> Option<RequestedEncoding> {
    let cleaned = raw.trim().to_ascii_lowercase().replace('_', "-");
    match cleaned.as_str() {
        "auto" => Some(RequestedEncoding::Auto),
        "utf-8" | "utf8" => Some(RequestedEncoding::Utf8),
        "utf-16le" | "utf16le" => Some(RequestedEncoding::Utf16Le),
        "utf-16be" | "utf16be" => Some(RequestedEncoding::Utf16Be),
        "gb18030" => Some(RequestedEncoding::Gb18030),
        "gbk" => Some(RequestedEncoding::Gbk),
        _ => None,
    }
}

fn decode_utf16_payload(
    buf: &[u8],
    encoding: DetectedEncoding,
    has_bom: bool,
    file_path: &str,
) -> Result<DecodedText, TextEncodingError> {
    let payload = if has_bom { &buf[2..] } else { buf };
    let label = match encoding {
        DetectedEncoding::Utf16Le => "UTF-16LE",
        DetectedEncoding::Utf16Be => "UTF-16BE",
        _ => "UTF-16",
    };
    if !payload.len().is_multiple_of(2) {
        return Err(TextEncodingError::Encoding(format!(
            "Invalid {label} byte length (odd byte count): {file_path}"
        )));
    }
    if has_utf16_nul_code_unit(payload) {
        return Err(TextEncodingError::BinaryFile(file_path.to_string()));
    }
    let units: Vec<u16> = payload
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| match encoding {
            DetectedEncoding::Utf16Le => u16::from_le_bytes(pair),
            _ => u16::from_be_bytes(pair),
        })
        .collect();
    let raw_content = String::from_utf16(&units).map_err(|e| {
        TextEncodingError::Encoding(format!("Failed to decode {label} file ({e}): {file_path}"))
    })?;
    Ok(DecodedText {
        encoding,
        has_bom,
        raw_content,
    })
}

pub fn decode_text_buffer(
    buf: &[u8],
    file_path: &str,
    requested: RequestedEncoding,
    fatal_non_utf8: bool,
) -> Result<DecodedText, TextEncodingError> {
    let utf16_bom = detect_utf16_bom(buf);

    match requested {
        RequestedEncoding::Utf16Le => {
            return decode_utf16_payload(
                buf,
                DetectedEncoding::Utf16Le,
                utf16_bom == Some(Utf16BomKind::Le),
                file_path,
            );
        }
        RequestedEncoding::Utf16Be => {
            return decode_utf16_payload(
                buf,
                DetectedEncoding::Utf16Be,
                utf16_bom == Some(Utf16BomKind::Be),
                file_path,
            );
        }
        RequestedEncoding::Gb18030 | RequestedEncoding::Gbk => {
            if is_likely_binary(buf) {
                return Err(TextEncodingError::BinaryFile(file_path.to_string()));
            }
            let (cow, actual_encoding, had_errors) = encoding_rs::GB18030.decode(buf);
            if had_errors {
                let label = if requested == RequestedEncoding::Gbk {
                    "GBK"
                } else {
                    "GB18030"
                };
                return Err(TextEncodingError::Encoding(format!(
                    "Failed to decode {label} file (invalid byte sequence): {file_path}"
                )));
            }
            let (encoding, has_bom) = if actual_encoding == encoding_rs::UTF_8 {
                (DetectedEncoding::Utf8, has_utf8_bom(buf))
            } else {
                (DetectedEncoding::Gb18030, false)
            };
            return Ok(DecodedText {
                encoding,
                has_bom,
                raw_content: cow.into_owned(),
            });
        }
        RequestedEncoding::Auto => {
            if let Some(kind) = utf16_bom {
                let enc = match kind {
                    Utf16BomKind::Le => DetectedEncoding::Utf16Le,
                    Utf16BomKind::Be => DetectedEncoding::Utf16Be,
                };
                return decode_utf16_payload(buf, enc, true, file_path);
            }
        }
        RequestedEncoding::Utf8 => {}
    }

    if is_likely_binary(buf) {
        return Err(TextEncodingError::BinaryFile(file_path.to_string()));
    }

    let valid_utf8 = std::str::from_utf8(buf).is_ok();
    if !valid_utf8 && fatal_non_utf8 {
        return Err(TextEncodingError::Encoding(format!(
            "File is not valid UTF-8 (pass encoding: \"gb18030\" or convert to UTF-8): {file_path}"
        )));
    }
    let has_bom = valid_utf8 && has_utf8_bom(buf);
    let slice = if has_bom { &buf[3..] } else { buf };
    let raw_content = String::from_utf8_lossy(slice).into_owned();
    Ok(DecodedText {
        encoding: DetectedEncoding::Utf8,
        has_bom,
        raw_content,
    })
}

pub fn encode_text_buffer(
    text_without_bom: &str,
    encoding: DetectedEncoding,
    has_bom: bool,
) -> Vec<u8> {
    let body = text_without_bom
        .strip_prefix('\u{FEFF}')
        .unwrap_or(text_without_bom);
    match encoding {
        DetectedEncoding::Utf8 => {
            let mut out = Vec::with_capacity(body.len() + if has_bom { 3 } else { 0 });
            if has_bom {
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            out.extend_from_slice(body.as_bytes());
            out
        }
        DetectedEncoding::Utf16Le => {
            let mut out = Vec::with_capacity(body.len() * 2 + if has_bom { 2 } else { 0 });
            if has_bom {
                out.extend_from_slice(&[0xFF, 0xFE]);
            }
            for u in body.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            out
        }
        DetectedEncoding::Utf16Be => {
            let mut out = Vec::with_capacity(body.len() * 2 + if has_bom { 2 } else { 0 });
            if has_bom {
                out.extend_from_slice(&[0xFE, 0xFF]);
            }
            for u in body.encode_utf16() {
                out.extend_from_slice(&u.to_be_bytes());
            }
            out
        }
        DetectedEncoding::Gb18030 => {
            let (cow, _, _) = encoding_rs::GB18030.encode(body);
            cow.into_owned()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedTextRead {
    Ok(DecodedText),
    TooLarge(u64),
    NotRegularFile,
}

/// Normalizes `\r\n` to `\n` without allocating when no `\r` byte is present.
pub fn normalize_crlf_cow(text: &str) -> Cow<'_, str> {
    if text.contains('\r') {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

pub fn decode_text_vec(
    buf: Vec<u8>,
    file_path: &str,
    requested: RequestedEncoding,
    fatal_non_utf8: bool,
) -> Result<DecodedText, TextEncodingError> {
    if matches!(requested, RequestedEncoding::Auto | RequestedEncoding::Utf8)
        && detect_utf16_bom(&buf).is_none()
        && !has_utf8_bom(&buf)
    {
        if is_likely_binary(&buf) {
            return Err(TextEncodingError::BinaryFile(file_path.to_string()));
        }
        return match String::from_utf8(buf) {
            Ok(raw_content) => Ok(DecodedText {
                encoding: DetectedEncoding::Utf8,
                has_bom: false,
                raw_content,
            }),
            Err(err) => {
                if fatal_non_utf8 {
                    return Err(TextEncodingError::Encoding(format!(
                        "File is not valid UTF-8 (pass encoding: \"gb18030\" or convert to UTF-8): {file_path}"
                    )));
                }
                let raw_content = String::from_utf8_lossy(err.as_bytes()).into_owned();
                Ok(DecodedText {
                    encoding: DetectedEncoding::Utf8,
                    has_bom: false,
                    raw_content,
                })
            }
        };
    }
    decode_text_buffer(&buf, file_path, requested, fatal_non_utf8)
}

pub fn read_text_file(
    path: &Path,
    requested: RequestedEncoding,
    fatal_non_utf8: bool,
) -> Result<DecodedText, TextEncodingError> {
    let buf = std::fs::read(path).map_err(|source| TextEncodingError::Io {
        path: path.display().to_string(),
        source,
    })?;
    decode_text_vec(buf, &path.display().to_string(), requested, fatal_non_utf8)
}

/// Opens `path` once, checks regular-file type and byte limit on the open handle,
/// and decodes without a separate `stat` round-trip.
pub fn read_text_file_bounded(
    path: &Path,
    max_bytes: u64,
    requested: RequestedEncoding,
    fatal_non_utf8: bool,
) -> Result<BoundedTextRead, TextEncodingError> {
    let mut file = std::fs::File::open(path).map_err(|source| TextEncodingError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let meta = file.metadata().map_err(|source| TextEncodingError::Io {
        path: path.display().to_string(),
        source,
    })?;
    if !meta.is_file() {
        return Ok(BoundedTextRead::NotRegularFile);
    }
    let len = meta.len();
    if len > max_bytes {
        return Ok(BoundedTextRead::TooLarge(len));
    }
    let mut buf = Vec::with_capacity((len as usize).saturating_add(1));
    file.read_to_end(&mut buf)
        .map_err(|source| TextEncodingError::Io {
            path: path.display().to_string(),
            source,
        })?;
    if buf.len() as u64 > max_bytes {
        return Ok(BoundedTextRead::TooLarge(buf.len() as u64));
    }
    let decoded = decode_text_vec(buf, &path.display().to_string(), requested, fatal_non_utf8)?;
    Ok(BoundedTextRead::Ok(decoded))
}

pub fn detect_eol_info(raw_content: &str) -> EolInfo {
    let bytes = raw_content.as_bytes();
    let mut crlf_count = 0usize;
    let mut lf_only_count = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            if i > 0 && bytes[i - 1] == b'\r' {
                crlf_count += 1;
            } else {
                lf_only_count += 1;
            }
        }
    }
    EolInfo {
        eol: if crlf_count > lf_only_count {
            "\r\n"
        } else {
            "\n"
        },
        mixed_eol: crlf_count > 0 && lf_only_count > 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_utf16le_bom_and_utf8_bom() {
        let orig = "hello 中文 🚀\r\nline2";
        let le_bytes = encode_text_buffer(orig, DetectedEncoding::Utf16Le, true);
        assert_eq!(&le_bytes[..2], &[0xFF, 0xFE]);
        let decoded = decode_text_buffer(&le_bytes, "test.txt", RequestedEncoding::Auto, true)
            .expect("decode utf16le");
        assert_eq!(decoded.encoding, DetectedEncoding::Utf16Le);
        assert!(decoded.has_bom);
        assert_eq!(decoded.raw_content, orig);

        let u8_bytes = encode_text_buffer(orig, DetectedEncoding::Utf8, true);
        let decoded_u8 = decode_text_buffer(&u8_bytes, "test.txt", RequestedEncoding::Auto, true)
            .expect("decode utf8 bom");
        assert_eq!(decoded_u8.encoding, DetectedEncoding::Utf8);
        assert!(decoded_u8.has_bom);
        assert_eq!(decoded_u8.raw_content, orig);
    }

    #[test]
    fn rejects_utf32_le_bom_and_binary_files() {
        assert_eq!(detect_utf16_bom(&[0xFF, 0xFE, 0x00, 0x00]), None);
        assert!(is_likely_binary_text_buffer(
            &[0xFF, 0xFE, 0x00, 0x00],
            Some(RequestedEncoding::Auto),
            Some(4)
        ));
    }

    #[test]
    fn preserves_utf8_bom_identity_under_gb18030_and_round_trips_utf16be_and_gbk() {
        let u8_bom = encode_text_buffer("中文 UTF-8", DetectedEncoding::Utf8, true);
        let decoded = decode_text_buffer(&u8_bom, "bom.txt", RequestedEncoding::Gb18030, true)
            .expect("decode utf8 bom under gb18030");
        assert_eq!(decoded.encoding, DetectedEncoding::Utf8);
        assert!(decoded.has_bom);
        assert_eq!(decoded.raw_content, "中文 UTF-8");
        assert_eq!(
            encode_text_buffer(&decoded.raw_content, decoded.encoding, decoded.has_bom),
            u8_bom
        );

        let be_bytes = encode_text_buffer("hello 中文\r\n", DetectedEncoding::Utf16Be, true);
        let decoded_be = decode_text_buffer(&be_bytes, "be.txt", RequestedEncoding::Auto, true)
            .expect("decode utf16be");
        assert_eq!(decoded_be.encoding, DetectedEncoding::Utf16Be);
        assert!(decoded_be.has_bom);
        assert_eq!(decoded_be.raw_content, "hello 中文\r\n");

        let gbk_bytes = encode_text_buffer("中文 GBK", DetectedEncoding::Gb18030, false);
        let decoded_gbk = decode_text_buffer(&gbk_bytes, "gbk.txt", RequestedEncoding::Gbk, true)
            .expect("decode gbk");
        assert_eq!(decoded_gbk.encoding, DetectedEncoding::Gb18030);
        assert!(!decoded_gbk.has_bom);
        assert_eq!(decoded_gbk.raw_content, "中文 GBK");
    }
}
