//! Geometry, memory accounting, configuration and image-pin state.
#![allow(clippy::missing_errors_doc)]
pub mod config;
pub mod error;
pub mod geometry;
pub use ovenling_crossplatform::{memory, notification};
pub mod output;
pub mod pin;
pub mod placement;
mod png_size;
pub mod protocol;
pub mod reference;
pub mod restore;
pub use config::Config;
pub use error::{CoreError, ErrorCode};
pub use geometry::*;
pub use memory::*;
pub use notification::EventNotifier;
pub use output::{ColorDescription, OutputSnapshot, OutputTransform};
pub use pin::*;
pub use png_size::*;
