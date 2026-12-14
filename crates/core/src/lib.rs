//! Data model, persistence and background-job plumbing. No UI dependencies.

pub mod covers;
pub mod drum_kit;
pub mod harmony;
pub mod jobs;
pub mod profiler;
pub mod scanner;
pub mod settings;
pub mod stem_layout;
pub mod store;
pub mod tempo;
pub mod theory;

pub use settings::Settings;
pub use store::Store;
