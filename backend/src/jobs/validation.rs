//! Document type detection and page counting (design D9, ocr-jobs spec
//! "Accepted document types" / "Page counting rules").
//!
//! The type comes from the leading magic bytes only; the filename and the
//! client's declared content type are never consulted. Parsing runs on the
//! blocking pool under [`INSPECT_TIMEOUT`], and any failure there (parse
//! error, panic, timeout) rejects the document rather than passing it on.

use std::{io::Cursor, time::Duration};

use bytes::Bytes;
use serde_json::json;

use crate::{
    config::OcrLimits,
    error::{ApiError, ErrorCode},
};

/// Upper bound on parsing one document.
pub const INSPECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Per-stream decompression cap while loading a PDF (object and xref streams
/// are inflated eagerly). Far above what real object streams need.
const PDF_MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// The accepted document types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaType {
    Pdf,
    Png,
    Jpeg,
    Tiff,
}

impl MediaType {
    pub const ACCEPTED: [Self; 4] = [Self::Pdf, Self::Png, Self::Jpeg, Self::Tiff];

    pub const fn mime(self) -> &'static str {
        match self {
            Self::Pdf => "application/pdf",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Tiff => "image/tiff",
        }
    }

    /// The inverse of [`Self::mime`].
    pub fn from_mime(mime: &str) -> Option<Self> {
        Self::ACCEPTED.into_iter().find(|t| t.mime() == mime)
    }

    /// Identifies the type from magic bytes; `None` for anything outside the allowlist.
    pub fn detect(bytes: &[u8]) -> Option<Self> {
        Self::from_mime(infer::get(bytes)?.mime_type())
    }
}

/// The limits inspection needs, copied out of the config for the blocking task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_pages: u32,
    pub max_image_pixels: u64,
}

impl From<&OcrLimits> for Limits {
    fn from(limits: &OcrLimits) -> Self {
        Self {
            max_pages: limits.max_pages,
            max_image_pixels: limits.max_image_pixels,
        }
    }
}

/// A document that passed validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Document {
    pub media_type: MediaType,
    pub pages: u32,
}

/// Why a document was refused. Converts into the matching API error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Rejection {
    #[error("not a PDF, PNG, JPEG, or TIFF")]
    UnsupportedType,
    #[error("the document could not be parsed")]
    Unreadable,
    #[error("the document is encrypted")]
    Encrypted,
    #[error("the image declares {width}x{height} pixels, over {max_pixels}")]
    ImageTooLarge {
        width: u64,
        height: u64,
        max_pixels: u64,
    },
    /// For a TIFF, `pages` is `max_pages + 1` (counting stops there).
    #[error("the document has {pages} pages, over {max_pages}")]
    PageLimit { pages: u32, max_pages: u32 },
}

impl From<Rejection> for ApiError {
    fn from(rejection: Rejection) -> Self {
        match rejection {
            Rejection::UnsupportedType => ApiError::new(ErrorCode::UnsupportedMediaType),
            Rejection::Unreadable => ApiError::new(ErrorCode::DocumentUnreadable),
            Rejection::Encrypted => ApiError::new(ErrorCode::DocumentEncrypted),
            Rejection::ImageTooLarge {
                width,
                height,
                max_pixels,
            } => ApiError::new(ErrorCode::ImageTooLarge).with_details(json!({
                "width": width,
                "height": height,
                "maxPixels": max_pixels,
            })),
            Rejection::PageLimit { pages, max_pages } => {
                ApiError::new(ErrorCode::PageLimitExceeded)
                    .with_message(format!(
                        "The document has {pages} pages; the maximum is {max_pages}."
                    ))
                    .with_details(json!({ "pages": pages, "maxPages": max_pages }))
            }
        }
    }
}

/// Detects the type, counts pages, and enforces `OCR_MAX_PAGES`. `bytes` is a
/// cheap handle to the request buffer; the blocking task gets its own clone.
pub async fn validate(bytes: Bytes, limits: Limits) -> Result<Document, Rejection> {
    let media_type = MediaType::detect(&bytes).ok_or(Rejection::UnsupportedType)?;
    let pages = run_blocking(INSPECT_TIMEOUT, move || {
        count_pages(&bytes, media_type, limits)
    })
    .await?;
    check_page_limit(pages, limits.max_pages)?;
    Ok(Document { media_type, pages })
}

/// ocr-jobs spec "Configurable maximum page count": more than `max_pages` → reject.
pub fn check_page_limit(pages: u32, max_pages: u32) -> Result<(), Rejection> {
    if pages > max_pages {
        return Err(Rejection::PageLimit { pages, max_pages });
    }
    Ok(())
}

/// Runs `inspect` on the blocking pool. A panic or a timeout counts as an
/// unreadable document. A timed-out task cannot be stopped; it runs to
/// completion in the background and its result is dropped.
async fn run_blocking<T, F>(timeout: Duration, inspect: F) -> Result<T, Rejection>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, Rejection> + Send + 'static,
{
    match tokio::time::timeout(timeout, tokio::task::spawn_blocking(inspect)).await {
        Ok(Ok(result)) => result,
        Ok(Err(err)) => {
            tracing::warn!(panicked = err.is_panic(), "document inspection failed");
            Err(Rejection::Unreadable)
        }
        Err(_) => {
            tracing::warn!(
                timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                "document inspection timed out"
            );
            Err(Rejection::Unreadable)
        }
    }
}

/// Counts pages of an already-detected document (blocking).
///
/// - PDF: pages in the page tree. A PDF that needs a password to open →
///   [`Rejection::Encrypted`]; one that opens without (permissions only) is counted.
/// - TIFF: image file directories, counting at most `max_pages + 1`.
/// - PNG / JPEG: one page.
///
/// Every image (each TIFF frame included) must declare at most
/// `max_image_pixels` pixels; only headers are read, never pixel data.
pub fn count_pages(bytes: &[u8], media_type: MediaType, limits: Limits) -> Result<u32, Rejection> {
    match media_type {
        MediaType::Pdf => pdf_pages(bytes),
        MediaType::Tiff => tiff_pages(bytes, limits),
        MediaType::Png | MediaType::Jpeg => {
            let size = imagesize::blob_size(bytes).map_err(|_| Rejection::Unreadable)?;
            check_pixels(to_u64(size.width), to_u64(size.height), limits)?;
            Ok(1)
        }
    }
}

fn pdf_pages(bytes: &[u8]) -> Result<u32, Rejection> {
    let options = lopdf::LoadOptions::with_max_decompressed_size(PDF_MAX_DECOMPRESSED_BYTES);
    let doc = lopdf::Document::load_mem_with_options(bytes, options)
        .map_err(|_| Rejection::Unreadable)?;
    // The loader tries the empty user password. When that opens the file
    // (owner password or permission flags only, e.g. printing blocked) it
    // decrypts it and drops `/Encrypt`, and the PDF is accepted. When
    // `/Encrypt` is still there, the PDF needs a password to open.
    if doc.is_encrypted() {
        return Err(Rejection::Encrypted);
    }
    match u32::try_from(doc.get_pages().len()) {
        Ok(0) | Err(_) => Err(Rejection::Unreadable),
        Ok(pages) => Ok(pages),
    }
}

fn tiff_pages(bytes: &[u8], limits: Limits) -> Result<u32, Rejection> {
    let unreadable = |_| Rejection::Unreadable;
    let mut decoder = tiff::decoder::Decoder::new(Cursor::new(bytes)).map_err(unreadable)?;
    let mut pages = 1;
    loop {
        let (width, height) = decoder.dimensions().map_err(unreadable)?;
        check_pixels(width.into(), height.into(), limits)?;
        if pages > limits.max_pages || !decoder.more_images() {
            return Ok(pages);
        }
        decoder.next_image().map_err(unreadable)?;
        pages += 1;
    }
}

fn check_pixels(width: u64, height: u64, limits: Limits) -> Result<(), Rejection> {
    if width == 0 || height == 0 {
        return Err(Rejection::Unreadable);
    }
    if width.saturating_mul(height) > limits.max_image_pixels {
        return Err(Rejection::ImageTooLarge {
            width,
            height,
            max_pixels: limits.max_image_pixels,
        });
    }
    Ok(())
}

fn to_u64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! fixture {
        ($name:literal) => {
            Bytes::from_static(include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/",
                $name
            )))
        };
    }

    const DEFAULTS: Limits = Limits {
        max_pages: 20,
        max_image_pixels: 60_000_000,
    };

    async fn check(bytes: Bytes) -> Result<Document, Rejection> {
        validate(bytes, DEFAULTS).await
    }

    fn doc(media_type: MediaType, pages: u32) -> Result<Document, Rejection> {
        Ok(Document { media_type, pages })
    }

    #[tokio::test]
    async fn pdf_pages_are_counted() {
        assert_eq!(
            check(fixture!("pdf-1-page.pdf")).await,
            doc(MediaType::Pdf, 1)
        );
        assert_eq!(
            check(fixture!("pdf-6-pages.pdf")).await,
            doc(MediaType::Pdf, 6)
        );
        assert_eq!(
            check(fixture!("pdf-20-pages.pdf")).await,
            doc(MediaType::Pdf, 20)
        );
        // Counted in full, so the page-limit error reports the real count.
        assert_eq!(
            count_pages(&fixture!("pdf-21-pages.pdf"), MediaType::Pdf, DEFAULTS),
            Ok(21)
        );
        assert_eq!(
            check(fixture!("pdf-21-pages.pdf")).await,
            Err(Rejection::PageLimit {
                pages: 21,
                max_pages: 20
            })
        );
    }

    /// Spec "Password-to-open PDF".
    #[tokio::test]
    async fn pdf_needing_a_password_is_rejected() {
        assert_eq!(
            check(fixture!("pdf-encrypted.pdf")).await,
            Err(Rejection::Encrypted)
        );
    }

    /// Spec "Permission-restricted PDF": opens without a password, printing
    /// and copying blocked (AES-256 and RC4-128 encryption).
    #[tokio::test]
    async fn permission_restricted_pdf_is_accepted() {
        assert_eq!(
            check(fixture!("pdf-restricted-aes.pdf")).await,
            doc(MediaType::Pdf, 3)
        );
        assert_eq!(
            check(fixture!("pdf-restricted-rc4.pdf")).await,
            doc(MediaType::Pdf, 3)
        );
    }

    #[tokio::test]
    async fn corrupt_pdf_is_unreadable() {
        let bytes = fixture!("pdf-corrupt.pdf");
        assert_eq!(MediaType::detect(&bytes), Some(MediaType::Pdf));
        assert_eq!(check(bytes).await, Err(Rejection::Unreadable));
    }

    #[tokio::test]
    async fn pdf_magic_with_nothing_behind_it_is_unreadable() {
        let bytes = Bytes::from_static(b"%PDF-1.7\n%%EOF\n");
        assert_eq!(check(bytes).await, Err(Rejection::Unreadable));
    }

    #[tokio::test]
    async fn tiff_frames_are_counted() {
        assert_eq!(
            check(fixture!("tiff-3-frames.tiff")).await,
            doc(MediaType::Tiff, 3)
        );
    }

    #[test]
    fn tiff_count_stops_one_past_the_limit() {
        let bytes = fixture!("tiff-3-frames.tiff");
        let limits = |max_pages| Limits {
            max_pages,
            ..DEFAULTS
        };
        assert_eq!(count_pages(&bytes, MediaType::Tiff, limits(1)), Ok(2));
        assert_eq!(count_pages(&bytes, MediaType::Tiff, limits(2)), Ok(3));
        assert_eq!(count_pages(&bytes, MediaType::Tiff, limits(3)), Ok(3));
    }

    #[test]
    fn truncated_tiff_is_unreadable() {
        let bytes = fixture!("tiff-3-frames.tiff");
        let cut = &bytes[..12];
        assert_eq!(MediaType::detect(cut), Some(MediaType::Tiff));
        assert_eq!(
            count_pages(cut, MediaType::Tiff, DEFAULTS),
            Err(Rejection::Unreadable)
        );
    }

    #[tokio::test]
    async fn images_are_one_page() {
        assert_eq!(check(fixture!("image.png")).await, doc(MediaType::Png, 1));
        assert_eq!(check(fixture!("image.jpg")).await, doc(MediaType::Jpeg, 1));
    }

    #[tokio::test]
    async fn pixel_bomb_is_rejected_from_the_header() {
        assert_eq!(
            check(fixture!("png-pixel-bomb.png")).await,
            Err(Rejection::ImageTooLarge {
                width: 100_000,
                height: 100_000,
                max_pixels: 60_000_000,
            })
        );
    }

    #[test]
    fn pixel_guard_applies_to_every_image_type() {
        // image.png / image.jpg are 120x80 = 9600 px; each TIFF frame is 64x64 = 4096 px.
        let tight = |max_image_pixels| Limits {
            max_image_pixels,
            ..DEFAULTS
        };
        for (bytes, media_type, pixels) in [
            (fixture!("image.png"), MediaType::Png, 9600),
            (fixture!("image.jpg"), MediaType::Jpeg, 9600),
            (fixture!("tiff-3-frames.tiff"), MediaType::Tiff, 4096),
        ] {
            assert!(
                count_pages(&bytes, media_type, tight(pixels)).is_ok(),
                "{media_type:?}"
            );
            assert!(
                matches!(
                    count_pages(&bytes, media_type, tight(pixels - 1)),
                    Err(Rejection::ImageTooLarge { .. })
                ),
                "{media_type:?}"
            );
        }
    }

    #[tokio::test]
    async fn png_signature_without_header_is_unreadable() {
        let bytes = Bytes::from_static(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR");
        assert_eq!(MediaType::detect(&bytes), Some(MediaType::Png));
        assert_eq!(check(bytes).await, Err(Rejection::Unreadable));
    }

    #[tokio::test]
    async fn non_documents_are_unsupported() {
        assert_eq!(
            check(fixture!("not-a-document.pdf")).await,
            Err(Rejection::UnsupportedType)
        );
        for bytes in [
            Bytes::new(),
            Bytes::from_static(b"plain text that says %PDF-1.7 later"),
            Bytes::from_static(b"GIF89a\x01\x00\x01\x00\x00\x00\x00;"),
            Bytes::from_static(b"PK\x03\x04\x14\x00\x00\x00"),
            Bytes::from_static(b"<html><body>scan.pdf</body></html>"),
        ] {
            assert_eq!(check(bytes).await, Err(Rejection::UnsupportedType));
        }
    }

    #[test]
    fn type_comes_from_content_not_name() {
        // Spec "Extension mismatch but valid content": detection never sees the
        // filename, so a PNG uploaded as `scan.jpg` is a PNG.
        assert_eq!(
            MediaType::detect(&fixture!("image.png")),
            Some(MediaType::Png)
        );
        assert_eq!(
            MediaType::detect(&fixture!("image.jpg")),
            Some(MediaType::Jpeg)
        );
    }

    #[test]
    fn page_limit_is_inclusive() {
        assert_eq!(check_page_limit(1, 1), Ok(()));
        assert_eq!(check_page_limit(20, 20), Ok(()));
        assert_eq!(
            check_page_limit(21, 20),
            Err(Rejection::PageLimit {
                pages: 21,
                max_pages: 20
            })
        );
    }

    #[tokio::test]
    async fn inspection_timeout_is_unreadable() {
        let slow = run_blocking(Duration::from_millis(20), || {
            std::thread::sleep(Duration::from_millis(500));
            Ok(1)
        });
        assert_eq!(slow.await, Err(Rejection::Unreadable));
    }

    #[tokio::test]
    async fn inspection_panic_is_unreadable() {
        let crashing = run_blocking(INSPECT_TIMEOUT, || -> Result<u32, Rejection> {
            panic!("parser bug")
        });
        assert_eq!(crashing.await, Err(Rejection::Unreadable));
    }

    #[test]
    fn rejections_map_to_api_codes() {
        let cases = [
            (
                Rejection::UnsupportedType,
                ErrorCode::UnsupportedMediaType,
                415,
            ),
            (Rejection::Unreadable, ErrorCode::DocumentUnreadable, 422),
            (Rejection::Encrypted, ErrorCode::DocumentEncrypted, 422),
            (
                Rejection::ImageTooLarge {
                    width: 1,
                    height: 2,
                    max_pixels: 1,
                },
                ErrorCode::ImageTooLarge,
                422,
            ),
            (
                Rejection::PageLimit {
                    pages: 21,
                    max_pages: 20,
                },
                ErrorCode::PageLimitExceeded,
                422,
            ),
        ];
        for (rejection, code, status) in cases {
            let err = ApiError::from(rejection);
            assert_eq!(err.code(), code);
            assert_eq!(err.status().as_u16(), status);
        }
    }
}
