//! OCR jobs: upload intake, document validation, persistence, submission,
//! tracking, and status fan-out (design D7–D9).

pub mod events;
pub mod fanout;
pub mod repo;
pub mod service;
pub mod tracker;
pub mod upload;
pub mod validation;
pub mod view;
