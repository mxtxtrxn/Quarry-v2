//! Quarry: a columnar analytics storage format and a small engine that reads it.
//!
//! The crate is intentionally free of external dependencies. Everything here is
//! built on the Rust standard library so the project builds offline on a stock
//! toolchain.
//!
//! Layout of a segment file:
//!
//! ```text
//! +----------------+  64 bytes, file header
//! | data pages ... |  one page per column chunk, each with a 32 byte header
//! +----------------+
//! | manifest       |  schema, chunk directory and zone maps
//! +----------------+
//! | trailer        |  24 bytes, points at the manifest
//! +----------------+
//! ```
//!
//! The format is described in `docs/format.md`.

pub mod codec;
pub mod crc32;
pub mod error;
pub mod format;
pub mod gen;
pub mod io_at;
pub mod segment;

pub use codec::{Column, DataType};
pub use error::{Error, Result};
pub use format::ColumnDef;
pub use segment::{
    CmpOp, Filter, ScanReport, SegmentReader, SegmentStats, SegmentWriter, VerifyReport,
};
