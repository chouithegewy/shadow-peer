use std::io;
use std::path::Path;

use axum::body::Body;
use axum::http::header::{ACCEPT_RANGES, CONTENT_RANGE, CONTENT_TYPE};
use axum::http::{Response, StatusCode};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio_util::io::ReaderStream;

#[derive(Debug, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

pub fn parse_range_header(header: &str, len: u64) -> Option<ByteRange> {
    if len == 0 {
        return None;
    }

    let range = header.trim().strip_prefix("bytes=")?;
    let first = range.split(',').next()?.trim();
    let (start, end) = first.split_once('-')?;

    if start.is_empty() {
        let suffix_len = end.parse::<u64>().ok()?;
        if suffix_len == 0 {
            return None;
        }
        let start = len.saturating_sub(suffix_len);
        return Some(ByteRange {
            start,
            end: len - 1,
        });
    }

    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        len - 1
    } else {
        end.parse::<u64>().ok()?.min(len - 1)
    };

    if start > end || start >= len {
        return None;
    }

    Some(ByteRange { start, end })
}

pub async fn read_file_response(path: &Path, range: Option<&str>) -> io::Result<Response<Body>> {
    let mut file = File::open(path).await?;
    let len = file.metadata().await?.len();
    let mime = content_type_for(path);

    if let Some(range) = range.and_then(|header| parse_range_header(header, len)) {
        file.seek(SeekFrom::Start(range.start)).await?;
        let byte_len = range.end - range.start + 1;
        let stream = ReaderStream::new(file.take(byte_len));
        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(CONTENT_TYPE, mime)
            .header(ACCEPT_RANGES, "bytes")
            .header(
                CONTENT_RANGE,
                format!("bytes {}-{}/{}", range.start, range.end, len),
            )
            .body(Body::from_stream(stream))
            .map_err(|error| io::Error::other(error.to_string()));
    }

    let stream = ReaderStream::new(file);
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, mime)
        .header(ACCEPT_RANGES, "bytes")
        .body(Body::from_stream(stream))
        .map_err(|error| io::Error::other(error.to_string()))
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_byte_ranges() {
        assert_eq!(
            parse_range_header("bytes=10-19", 100),
            Some(ByteRange { start: 10, end: 19 })
        );
        assert_eq!(
            parse_range_header("bytes=90-", 100),
            Some(ByteRange { start: 90, end: 99 })
        );
        assert_eq!(
            parse_range_header("bytes=-5", 100),
            Some(ByteRange { start: 95, end: 99 })
        );
        assert_eq!(parse_range_header("bytes=120-130", 100), None);
    }
}
