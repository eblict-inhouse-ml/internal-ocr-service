//! Opt-in receiver for OCR Gateway webhooks (design D11, gateway-webhooks spec).
//!
//! `POST /webhooks/ocr` exists only when `OCR_WEBHOOK_ENABLED=true`; otherwise
//! the router's 404 applies. A delivery is verified (type and size limits,
//! replay window, HMAC over the raw bytes), stored once per `eventId`, and
//! acknowledged. A background processor then applies it to its job through the
//! same guarded transition the tracker uses, so webhooks, SSE, and polling can
//! race safely.

pub mod monitor;
pub mod processor;
pub mod receiver;
