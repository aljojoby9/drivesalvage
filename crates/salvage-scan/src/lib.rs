//! Read-only volume detection and signature-based file carving.
//!
//! Nothing here writes to a source. Every function treats the bytes it reads as
//! hostile: structure fields are bounds-checked and loops are bounded.

mod cache;
mod carve;
mod partition;
mod probe;
mod progress;

pub use carve::carve;
pub use partition::{deep_scan, detect_volumes};
pub use probe::probe_filesystem;
