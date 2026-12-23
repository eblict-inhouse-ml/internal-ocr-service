//! Multipart upload intake (design D9, ocr-jobs spec "Configurable maximum upload size";
//! change add-handwritten-flag, ocr-jobs spec "Submission body shape").
//!
//! [`read_submission`] takes axum's lazy [`Multipart`] rather than being an
//! extractor itself, so the submit handler can acquire the upload semaphore
//! before any body bytes are read. The file part is read chunk by chunk and
//! the read stops as soon as it would exceed the limit, so an oversized upload
//! is never buffered whole. The multipart parser may read ahead of the chunk
//! it hands out, so the worst case held in memory is the global body limit
//! (`OCR_MAX_UPLOAD_BYTES` plus multipart overhead), which ends the read too.

use std::fmt;

use axum::extract::{
    multipart::{Field, MultipartError},
    Multipart,
};
use bytes::{Bytes, BytesMut};
use http::StatusCode;

use crate::error::{ApiError, ApiResult, ErrorCode};

/// The multipart part holding the document; exactly one per submission.
pub const FILE_FIELD: &str = "file";

/// The optional multipart part holding the handwritten flag (`true` or `false`).
pub const HANDWRITTEN_FIELD: &str = "isHandWritten";

/// Longest flag value read before the part is rejected; `false` is 5 bytes.
const MAX_FLAG_BYTES: usize = 16;

/// Longest filename (in characters) kept after sanitization.
pub const MAX_FILENAME_CHARS: usize = 200;

/// Used when the client sends no usable filename.
pub const FALLBACK_FILENAME: &str = "document";

const SHAPE_MESSAGE: &str = "The upload must contain one part named \"file\" and, optionally, \
     one part named \"isHandWritten\" with the value true or false.";

/// A received document. The bytes live only in memory for the length of the
/// request; `Debug` prints the size, never the content.
pub struct UploadedFile {
    /// Sanitized display name ([`sanitize_filename`]); never a filesystem path.
    pub filename: String,
    pub bytes: Bytes,
}

impl fmt::Debug for UploadedFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadedFile")
            .field("filename", &self.filename)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// A parsed submission body: the document and the handwritten flag.
#[derive(Debug)]
pub struct Submission {
    pub file: UploadedFile,
    /// The `isHandWritten` part; `false` when the part is absent.
    pub handwritten: bool,
}

/// Which part of a submission a multipart field is.
enum PartKind {
    File,
    Handwritten,
    Other,
}

/// Reads a submission body: exactly one part named `file` and at most one
/// part named `isHandWritten`, in either order.
///
/// - Any other part, a second `file` or `isHandWritten` part, no `file` part,
///   or a flag value other than exactly `true` or `false` → 400 `BAD_REQUEST`.
/// - A file larger than `max_bytes` → 413 `PAYLOAD_TOO_LARGE`, without reading
///   the rest of the body. A flag value is read only up to 16 bytes.
/// - A malformed body → 400; the global body limit tripping mid-stream → 413.
pub async fn read_submission(mut multipart: Multipart, max_bytes: u64) -> ApiResult<Submission> {
    let mut file = None;
    let mut handwritten = None;
    while let Some(field) = multipart.next_field().await.map_err(multipart_error)? {
        let kind = match field.name() {
            Some(FILE_FIELD) => PartKind::File,
            Some(HANDWRITTEN_FIELD) => PartKind::Handwritten,
            _ => PartKind::Other,
        };
        match kind {
            PartKind::File if file.is_none() => {
                let filename = sanitize_filename(field.file_name().unwrap_or_default());
                let bytes = read_capped(field, max_bytes).await?;
                file = Some(UploadedFile { filename, bytes });
            }
            PartKind::Handwritten if handwritten.is_none() => {
                handwritten = Some(read_flag(field).await?);
            }
            _ => return Err(shape_error()),
        }
    }
    Ok(Submission {
        file: file.ok_or_else(shape_error)?,
        handwritten: handwritten.unwrap_or(false),
    })
}

fn shape_error() -> ApiError {
    ApiError::new(ErrorCode::BadRequest).with_message(SHAPE_MESSAGE)
}

/// The flag part's value: exactly `true` or `false`, nothing else (design D2).
/// Its filename and content type, if any, are ignored.
async fn read_flag(mut field: Field<'_>) -> ApiResult<bool> {
    let mut value = Vec::with_capacity(MAX_FLAG_BYTES);
    while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
        if value.len().saturating_add(chunk.len()) > MAX_FLAG_BYTES {
            return Err(shape_error());
        }
        value.extend_from_slice(&chunk);
    }
    match value.as_slice() {
        b"true" => Ok(true),
        b"false" => Ok(false),
        _ => Err(shape_error()),
    }
}

async fn read_capped(mut field: Field<'_>, max_bytes: u64) -> ApiResult<Bytes> {
    let mut buf = BytesMut::new();
    while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
        let total = u64::try_from(buf.len().saturating_add(chunk.len())).unwrap_or(u64::MAX);
        if total > max_bytes {
            return Err(too_large(max_bytes));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf.freeze())
}

fn too_large(max_bytes: u64) -> ApiError {
    ApiError::new(ErrorCode::PayloadTooLarge)
        .with_details(serde_json::json!({ "maxUploadBytes": max_bytes }))
}

/// Body-limit errors stay 413; every other parse failure is a malformed
/// request. Parser text is not echoed to the client.
fn multipart_error(err: MultipartError) -> ApiError {
    if err.status() == StatusCode::PAYLOAD_TOO_LARGE || hit_body_limit(&err) {
        ApiError::new(ErrorCode::PayloadTooLarge)
    } else {
        ApiError::new(ErrorCode::BadRequest).with_message("The multipart body is malformed.")
    }
}

/// axum only recognizes a body-limit error one wrapper deep. Behind
/// tower-http's `RequestBodyLimitLayer` it is nested further (and axum then
/// reports a 500), so walk the whole source chain.
pub(crate) fn hit_body_limit(err: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(err), |e| e.source())
        .any(|e| e.is::<http_body_util::LengthLimitError>())
}

/// Makes a client-supplied filename safe to display and to use as a download
/// name stem: control and bidi-override characters are removed, any directory
/// part (`/` or `\`) is dropped, surrounding whitespace is trimmed, and the
/// result is cut to [`MAX_FILENAME_CHARS`] characters. Empty, `.`, and `..`
/// become [`FALLBACK_FILENAME`].
pub fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() && !is_bidi_control(c))
        .collect();
    let base = cleaned
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim();
    if base.is_empty() || base == "." || base == ".." {
        return FALLBACK_FILENAME.to_owned();
    }
    let cut: String = base.chars().take(MAX_FILENAME_CHARS).collect();
    cut.trim_end().to_owned()
}

/// Unicode bidirectional formatting characters (UAX #9): marks, embeddings,
/// overrides, and isolates. They can make `invoice\u{202E}fdp.exe` render as
/// `invoiceexe.pdf`.
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_names_are_kept() {
        assert_eq!(sanitize_filename("scan.pdf"), "scan.pdf");
        assert_eq!(sanitize_filename("নথি ২০২৬.pdf"), "নথি ২০২৬.pdf");
        assert_eq!(sanitize_filename("a b (1).tiff"), "a b (1).tiff");
    }

    #[test]
    fn directories_are_dropped() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("/var/tmp/scan.png"), "scan.png");
        assert_eq!(
            sanitize_filename(r"C:\Users\clerk\Desktop\scan.jpg"),
            "scan.jpg"
        );
        assert_eq!(sanitize_filename(r"..\..\boot.ini"), "boot.ini");
        assert_eq!(sanitize_filename("dir/"), FALLBACK_FILENAME);
    }

    #[test]
    fn control_characters_are_removed() {
        assert_eq!(sanitize_filename("a\u{0007}b\r\n.pdf"), "ab.pdf");
        assert_eq!(sanitize_filename("scan\0.pdf"), "scan.pdf");
        assert_eq!(sanitize_filename("tab\there.pdf"), "tabhere.pdf");
        assert_eq!(sanitize_filename("del\u{7f}\u{9b}.pdf"), "del.pdf");
        // A control character cannot hide a separator from the basename step.
        assert_eq!(sanitize_filename("../\u{0000}../x.pdf"), "x.pdf");
    }

    #[test]
    fn bidi_controls_are_removed() {
        assert_eq!(
            sanitize_filename("invoice\u{202E}fdp.exe"),
            "invoicefdp.exe"
        );
        assert_eq!(
            sanitize_filename("\u{2066}a\u{2067}b\u{2068}c\u{2069}\u{200E}\u{200F}\u{061C}.pdf"),
            "abc.pdf"
        );
        for c in '\u{202A}'..='\u{202E}' {
            assert_eq!(sanitize_filename(&format!("x{c}.pdf")), "x.pdf");
        }
    }

    #[test]
    fn empty_and_dot_names_fall_back() {
        for raw in ["", "   ", ".", "..", "\u{202E}", "\r\n", "a/..", "/"] {
            assert_eq!(sanitize_filename(raw), FALLBACK_FILENAME, "{raw:?}");
        }
    }

    #[test]
    fn surrounding_whitespace_is_trimmed() {
        assert_eq!(sanitize_filename("  scan.pdf  "), "scan.pdf");
        assert_eq!(sanitize_filename("dir/  scan.pdf"), "scan.pdf");
    }

    #[test]
    fn long_names_are_cut_by_characters() {
        let bangla = "ক".repeat(300);
        let out = sanitize_filename(&bangla);
        assert_eq!(out.chars().count(), MAX_FILENAME_CHARS);
        assert!(out.chars().all(|c| c == 'ক'), "never splits a character");

        let ascii = format!("{}.pdf", "a".repeat(250));
        assert_eq!(sanitize_filename(&ascii).len(), MAX_FILENAME_CHARS);

        // A cut that lands on a space does not leave trailing whitespace.
        let spaced = format!("{} tail", "b".repeat(MAX_FILENAME_CHARS - 1));
        assert_eq!(
            sanitize_filename(&spaced),
            "b".repeat(MAX_FILENAME_CHARS - 1)
        );
    }

    #[test]
    fn debug_never_prints_bytes() {
        let file = UploadedFile {
            filename: "scan.pdf".into(),
            bytes: Bytes::from_static(b"%PDF-1.7 SECRET-CONTENT"),
        };
        let shown = format!("{file:?}");
        assert!(
            shown.contains("scan.pdf") && shown.contains("len: 23"),
            "{shown}"
        );
        assert!(!shown.contains("SECRET"), "{shown}");
    }
}
