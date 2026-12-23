//! `ocr-backend`: the hardened service in front of the Bangla OCR Gateway (V3.0).
//!
//! See `openspec/changes/add-secure-ocr-service/design.md` for the decisions
//! referenced as D1–D16 throughout the code.

pub mod admin;
pub mod app;
pub mod audit;
pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod gateway;
pub mod http;
pub mod jobs;
pub mod ops;
pub mod tasks;
pub mod telemetry;
pub mod webhooks;
