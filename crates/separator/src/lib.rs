//! Stem separation: model management and Demucs inference through ONNX Runtime.

pub mod app_data;
pub mod demucs;
pub mod download;
pub mod drum_split;
pub mod models;
pub mod pipeline;
pub mod stft;

pub use demucs::{Demucs, Device};
pub use drum_split::DrumSplit;
pub use models::ModelManifest;
