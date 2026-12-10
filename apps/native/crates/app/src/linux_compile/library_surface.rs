//! The portable project-library controller, model and kernel worker compile
//! on Linux unchanged. Only AppKit's macOS-specific sheet adapter remains
//! behind its platform gate in the shared module.
#[path = "../surfaces/library.rs"]
mod library;
pub use library::{controller, kernel, model, sheet_layout};
