//! Stem separation: model management and Demucs inference through ONNX Runtime.

pub mod app_data;
pub mod demucs;
pub mod download;
pub mod models;
pub mod pipeline;
pub mod setup;
pub mod stft;

pub use demucs::{Demucs, Device};
pub use models::ModelManifest;
