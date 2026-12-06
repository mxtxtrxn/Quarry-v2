//! On-disk structures: file header, page header, manifest and trailer.
//!
//! All integers are little endian. The manifest is the only place where the
//! schema and the chunk directory live, so a reader can plan a scan after a
//! single small read at the end of the file.

use crate::codec::{Codec, DataType};
use crate::crc32::crc32;
use crate::error::{Error, Result};

pub const HEADER_LEN: u64 = 64;
pub const PAGE_HEADER_LEN: u64 = 32;
pub const TRAILER_LEN: u64 = 24;

pub const MAGIC: [u8; 8] = *b"QRYFMT01";
pub const MANIFEST_MAGIC: [u8; 8] = *b"QRYMAN01";
pub const TRAILER_MAGIC: [u8; 8] = *b"QRYEND01";

pub const VERSION: u32 = 1;
pub const PAGE_KIND_COLUMN: u8 = 1;

/// Maximum number of columns accepted by the reader.
pub const MAX_COLUMNS: usize = 1024;

/// A column declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnDef {
    pub name: String,
    pub dtype: DataType,
}

impl ColumnDef {
    pub fn new(name: &str, dtype: DataType) -> Self {
        ColumnDef {
            name: name.to_string(),
            dtype,
        }
    }
}

/// A statistic attached to a column chunk. Only numeric columns carry one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoneStat {
    Absent,
    Int(i64),
    Float(f64),
}

impl ZoneStat {
    fn encode(self, out: &mut Vec<u8>) {
        match self {
            ZoneStat::Absent => {
                out.push(0);
                out.extend_from_slice(&[0u8; 8]);
            }
            ZoneStat::Int(value) => {
                out.push(1);
                out.extend_from_slice(&value.to_le_bytes());
            }
            ZoneStat::Float(value) => {
                out.push(2);
                out.extend_from_slice(&value.to_bits().to_le_bytes());
            }
        }
    }

    fn decode(bytes: &[u8; 9]) -> Result<Self> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&bytes[1..]);
        match bytes[0] {
            0 => Ok(ZoneStat::Absent),
            1 => Ok(ZoneStat::Int(i64::from_le_bytes(raw))),
            2 => Ok(ZoneStat::Float(f64::from_bits(u64::from_le_bytes(raw)))),
            tag => Err(Error::Corrupt(format!("unknown zone stat tag {tag}"))),
        }
    }
}

/// Location and metadata of one encoded column chunk.
#[derive(Clone, Debug)]
pub struct ChunkRef {
    pub offset: u64,
    pub num_values: u32,
    pub codec: Codec,
    pub encoded_len: u32,
    pub raw_len: u64,
    pub min: ZoneStat,
    pub max: ZoneStat,
}

/// Directory of a segment: schema plus one chunk reference per block and column.
#[derive(Clone, Debug)]
pub struct Manifest {
    pub block_rows: u32,
    pub columns: Vec<ColumnDef>,
    /// `chunks[block][column]`.
    pub chunks: Vec<Vec<ChunkRef>>,
}

impl Manifest {
    pub fn num_blocks(&self) -> usize {
        self.chunks.len()
    }

    pub fn rows(&self) -> u64 {
        self.chunks
            .iter()
            .filter_map(|block| block.first())
            .map(|chunk| chunk.num_values as u64)
            .sum()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&MANIFEST_MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&self.block_rows.to_le_bytes());
        out.extend_from_slice(&(self.chunks.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.columns.len() as u32).to_le_bytes());

        for column in &self.columns {
            let name = column.name.as_bytes();
            out.push(name.len() as u8);
            out.extend_from_slice(name);
            out.push(column.dtype.code());
        }

        for block in &self.chunks {
            for chunk in block {
                out.extend_from_slice(&chunk.offset.to_le_bytes());
                out.extend_from_slice(&chunk.num_values.to_le_bytes());
                out.push(chunk.codec as u8);
                out.extend_from_slice(&chunk.encoded_len.to_le_bytes());
                out.extend_from_slice(&chunk.raw_len.to_le_bytes());
                chunk.min.encode(&mut out);
                chunk.max.encode(&mut out);
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut cursor = Cursor::new(bytes);
        let magic = cursor.take(8)?;
        if magic != MANIFEST_MAGIC {
            return Err(Error::Format("manifest magic does not match".to_string()));
        }
        let version = cursor.u32()?;
        if version != VERSION {
            return Err(Error::Format(format!(
                "unsupported manifest version {version}, expected {VERSION}"
            )));
        }
        let block_rows = cursor.u32()?;
        if block_rows == 0 {
            return Err(Error::Format(
                "manifest declares zero rows per block".to_string(),
            ));
        }
        let num_blocks = cursor.u32()? as usize;
        let num_columns = cursor.u32()? as usize;
        if num_columns == 0 || num_columns > MAX_COLUMNS {
            return Err(Error::Format(format!(
                "column count {num_columns} is outside the supported range"
            )));
        }

        // A chunk record is at least 43 bytes. Refusing a directory that cannot
        // fit in the manifest keeps a corrupted header from reserving gigabytes.
        let minimum_bytes = num_blocks
            .checked_mul(num_columns)
            .and_then(|n| n.checked_mul(43))
            .ok_or_else(|| Error::Format("manifest chunk count overflow".to_string()))?;
        if minimum_bytes > bytes.len() {
            return Err(Error::Format(
                "manifest is too small for the declared chunk count".to_string(),
            ));
        }

        let mut columns = Vec::with_capacity(num_columns);
        for _ in 0..num_columns {
            let name_len = cursor.u8()? as usize;
            let name_bytes = cursor.take(name_len)?;
            let name = String::from_utf8(name_bytes.to_vec())
                .map_err(|_| Error::Format("column name is not valid UTF-8".to_string()))?;
            if name.is_empty() {
                return Err(Error::Format("column name is empty".to_string()));
            }
            if columns.iter().any(|c: &ColumnDef| c.name == name) {
                return Err(Error::Format(format!("duplicate column name '{name}'")));
            }
            let dtype = DataType::from_code(cursor.u8()?)
                .ok_or_else(|| Error::Format("unknown column type code".to_string()))?;
            columns.push(ColumnDef { name, dtype });
        }

        let mut chunks = Vec::with_capacity(num_blocks);
        for _ in 0..num_blocks {
            let mut block = Vec::with_capacity(num_columns);
            for _ in 0..num_columns {
                let offset = cursor.u64()?;
                let num_values = cursor.u32()?;
                let codec = Codec::from_code(cursor.u8()?)
                    .ok_or_else(|| Error::Format("unknown codec code".to_string()))?;
                let encoded_len = cursor.u32()?;
                let raw_len = cursor.u64()?;
                let mut min_bytes = [0u8; 9];
                min_bytes.copy_from_slice(cursor.take(9)?);
                let mut max_bytes = [0u8; 9];
                max_bytes.copy_from_slice(cursor.take(9)?);
                if num_values == 0 {
                    return Err(Error::Format("chunk declares zero values".to_string()));
                }
                if num_values > block_rows {
                    return Err(Error::Format(format!(
                        "chunk holds {num_values} values but the block size is {block_rows}"
                    )));
                }
                block.push(ChunkRef {
                    offset,
                    num_values,
                    codec,
                    encoded_len,
                    raw_len,
                    min: ZoneStat::decode(&min_bytes)?,
                    max: ZoneStat::decode(&max_bytes)?,
                });
            }
            chunks.push(block);
        }
        cursor.expect_end()?;

        Ok(Manifest {
            block_rows,
            columns,
            chunks,
        })
    }
}

/// Fixed size file header.
pub fn encode_header(block_rows: u32) -> [u8; HEADER_LEN as usize] {
    let mut out = [0u8; HEADER_LEN as usize];
    out[0..8].copy_from_slice(&MAGIC);
    out[8..12].copy_from_slice(&VERSION.to_le_bytes());
    out[12..16].copy_from_slice(&block_rows.to_le_bytes());
    out[16..20].copy_from_slice(&0u32.to_le_bytes()); // flags
    out
}

pub fn decode_header(bytes: &[u8; HEADER_LEN as usize]) -> Result<u32> {
    if bytes[0..8] != MAGIC {
        return Err(Error::Format("file magic does not match".to_string()));
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != VERSION {
        return Err(Error::Format(format!(
            "unsupported file version {version}, expected {VERSION}"
        )));
    }
    let block_rows = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    if block_rows == 0 {
        return Err(Error::Format(
            "file header declares zero rows per block".to_string(),
        ));
    }
    Ok(block_rows)
}

/// Header placed in front of every column chunk page.
#[derive(Clone, Copy, Debug)]
pub struct PageHeader {
    pub codec: Codec,
    pub num_values: u32,
    pub payload_len: u32,
    pub first_row: u64,
    pub checksum: u32,
}

impl PageHeader {
    pub fn encode(self) -> [u8; PAGE_HEADER_LEN as usize] {
        let mut out = [0u8; PAGE_HEADER_LEN as usize];
        out[0] = PAGE_KIND_COLUMN;
        out[1] = self.codec as u8;
        out[2..6].copy_from_slice(&self.num_values.to_le_bytes());
        out[6..10].copy_from_slice(&self.payload_len.to_le_bytes());
        out[10..18].copy_from_slice(&self.first_row.to_le_bytes());
        out[18..22].copy_from_slice(&self.checksum.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8; PAGE_HEADER_LEN as usize]) -> Result<Self> {
        if bytes[0] != PAGE_KIND_COLUMN {
            return Err(Error::Format(format!("unknown page kind {}", bytes[0])));
        }
        let codec = Codec::from_code(bytes[1])
            .ok_or_else(|| Error::Format("unknown codec in page header".to_string()))?;
        let num_values = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
        let payload_len = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
        let mut first_row = [0u8; 8];
        first_row.copy_from_slice(&bytes[10..18]);
        let checksum = u32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
        if num_values == 0 {
            return Err(Error::Format("page declares zero values".to_string()));
        }
        Ok(PageHeader {
            codec,
            num_values,
            payload_len,
            first_row: u64::from_le_bytes(first_row),
            checksum,
        })
    }
}

/// Trailer at the very end of the file.
#[derive(Clone, Copy, Debug)]
pub struct Trailer {
    pub manifest_offset: u64,
    pub manifest_len: u32,
    pub manifest_checksum: u32,
}

impl Trailer {
    pub fn new(manifest_offset: u64, manifest_len: u32) -> Self {
        Trailer {
            manifest_offset,
            manifest_len,
            manifest_checksum: 0,
        }
    }

    pub fn encode(self) -> [u8; TRAILER_LEN as usize] {
        let mut out = [0u8; TRAILER_LEN as usize];
        out[0..8].copy_from_slice(&self.manifest_offset.to_le_bytes());
        out[8..12].copy_from_slice(&self.manifest_len.to_le_bytes());
        out[12..16].copy_from_slice(&self.manifest_checksum.to_le_bytes());
        out[16..24].copy_from_slice(&TRAILER_MAGIC);
        out
    }

    pub fn decode(bytes: &[u8; TRAILER_LEN as usize]) -> Result<Self> {
        if bytes[16..24] != TRAILER_MAGIC {
            return Err(Error::Format("trailer magic does not match".to_string()));
        }
        let mut offset = [0u8; 8];
        offset.copy_from_slice(&bytes[0..8]);
        Ok(Trailer {
            manifest_offset: u64::from_le_bytes(offset),
            manifest_len: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            manifest_checksum: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        })
    }
}

/// Builds a trailer for `manifest` located at `offset`.
pub fn make_trailer(manifest: &[u8], offset: u64) -> Trailer {
    Trailer {
        manifest_offset: offset,
        manifest_len: manifest.len() as u32,
        manifest_checksum: crc32(manifest),
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Cursor { bytes, position: 0 }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(count)
            .ok_or_else(|| Error::Format("manifest length overflow".to_string()))?;
        if end > self.bytes.len() {
            return Err(Error::Format(path_truncated(self.position, count)));
        }
        let slice = &self.bytes[self.position..end];
        self.position = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64> {
        let bytes = self.take(8)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(bytes);
        Ok(u64::from_le_bytes(array))
    }

    fn expect_end(&self) -> Result<()> {
        if self.position == self.bytes.len() {
            Ok(())
        } else {
            Err(Error::Format(format!(
                "manifest has {} trailing bytes",
                self.bytes.len() - self.position
            )))
        }
    }
}

fn path_truncated(position: usize, count: usize) -> String {
    format!("manifest truncated: need {count} bytes at offset {position}")
}
