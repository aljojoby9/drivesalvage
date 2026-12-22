//! Shared primitives for DriveSalvage.
//!
//! Safety invariant: nothing in this crate can write to a source. Every source is
//! exposed only through [`BlockSource`], which has no write method.

mod badmap;
mod cancel;
mod fs;
pub mod model;
mod source;

pub use badmap::{BadSectorMap, ByteRange};
pub use cancel::{CancelToken, Cancelled};
pub use fs::{EntryId, EntryState, Extent, FileSystemReader, FsEntry, FsKind};
pub use source::{
    is_device_lost, BlockSource, FileSource, MemorySource, PatchedSource, SourceReader, SubSource,
    TolerantSource,
};

use std::sync::Arc;

pub type SharedSource = Arc<dyn BlockSource>;

#[derive(Debug, thiserror::Error)]
pub enum SalvageError {
    #[error("I/O error at byte offset {offset}: {source}")]
    IoAt {
        offset: u64,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("not a recognised {0} filesystem: {1}")]
    NotThisFs(&'static str, String),
    #[error("filesystem structure is corrupt: {0}")]
    Corrupt(String),
    #[error("operation cancelled")]
    Cancelled,
    #[error("the drive was disconnected or stopped responding")]
    Disconnected,
    #[error("unsafe operation refused: {0}")]
    Unsafe(String),
    #[error("{0}")]
    Other(String),
}

impl From<Cancelled> for SalvageError {
    fn from(_: Cancelled) -> Self {
        SalvageError::Cancelled
    }
}

pub type Result<T> = std::result::Result<T, SalvageError>;
