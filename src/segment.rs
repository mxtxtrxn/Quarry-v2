//! Segment writer and reader.
//!
//! A writer appends one block at a time, so memory use is bounded by the block
//! size rather than by the total row count. The reader loads the manifest once
//! and then reads individual column chunks on demand.

use std::fs::{File, OpenOptions};
use std::path::Path;

use crate::codec::{self, Column, DataType};
use crate::crc32::crc32;
use crate::error::{Error, Result};
use crate::format::{self, ChunkRef, ColumnDef, Manifest, PageHeader, ZoneStat};
use crate::io_at::{read_exact_at, write_all_at};

/// Builds a segment file block by block.
pub struct SegmentWriter {
    file: File,
    position: u64,
    schema: Vec<ColumnDef>,
    block_rows: u32,
    chunks: Vec<Vec<ChunkRef>>,
    rows: u64,
}

impl SegmentWriter {
    pub fn create<P: AsRef<Path>>(path: P, schema: &[ColumnDef], block_rows: u32) -> Result<Self> {
        if schema.is_empty() {
            return Err(Error::Usage(
                "a segment needs at least one column".to_string(),
            ));
        }
        if schema.len() > format::MAX_COLUMNS {
            return Err(Error::Usage(format!(
                "a segment supports at most {} columns",
                format::MAX_COLUMNS
            )));
        }
        if block_rows == 0 {
            return Err(Error::Usage("block size must be positive".to_string()));
        }
        for (index, column) in schema.iter().enumerate() {
            if column.name.is_empty() {
                return Err(Error::Usage("column names cannot be empty".to_string()));
            }
            if column.name.len() > u8::MAX as usize {
                return Err(Error::Usage(format!(
                    "column name '{}' is longer than 255 bytes",
                    column.name
                )));
            }
            if schema[..index]
                .iter()
                .any(|other| other.name == column.name)
            {
                return Err(Error::Usage(format!(
                    "duplicate column name '{}'",
                    column.name
                )));
            }
        }

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        write_all_at(&file, &format::encode_header(block_rows), 0)?;

        Ok(SegmentWriter {
            file,
            position: format::HEADER_LEN,
            schema: schema.to_vec(),
            block_rows,
            chunks: Vec::new(),
            rows: 0,
        })
    }

    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// Appends one block. Every column must have the same length, the length
    /// must not exceed the block size, and the types must match the schema.
    pub fn write_block(&mut self, columns: &[Column]) -> Result<()> {
        if columns.len() != self.schema.len() {
            return Err(Error::Usage(format!(
                "block has {} columns but the schema has {}",
                columns.len(),
                self.schema.len()
            )));
        }
        let rows = columns.first().map(Column::len).unwrap_or(0);
        if rows == 0 {
            return Ok(());
        }
        if rows > self.block_rows as usize {
            return Err(Error::Usage(format!(
                "block has {rows} rows but the block size is {}",
                self.block_rows
            )));
        }
        for (index, column) in columns.iter().enumerate() {
            if column.len() != rows {
                return Err(Error::Usage(format!(
                    "column '{}' has {} rows, expected {}",
                    self.schema[index].name,
                    column.len(),
                    rows
                )));
            }
            if column.data_type() != self.schema[index].dtype {
                return Err(Error::Usage(format!(
                    "column '{}' has type {}, expected {}",
                    self.schema[index].name,
                    column.data_type().name(),
                    self.schema[index].dtype.name()
                )));
            }
        }

        let first_row = self.rows;
        let mut refs = Vec::with_capacity(columns.len());
        for column in columns {
            let (codec, payload) = codec::encode(column);
            if payload.len() > u32::MAX as usize {
                return Err(Error::Usage(
                    "encoded chunk does not fit in 32 bits".to_string(),
                ));
            }
            let header = PageHeader {
                codec,
                num_values: rows as u32,
                payload_len: payload.len() as u32,
                first_row,
                checksum: crc32(&payload),
            };
            write_all_at(&self.file, &header.encode(), self.position)?;
            write_all_at(
                &self.file,
                &payload,
                self.position + format::PAGE_HEADER_LEN,
            )?;
            let (min, max) = zone_bounds(column);
            refs.push(ChunkRef {
                offset: self.position,
                num_values: rows as u32,
                codec,
                encoded_len: payload.len() as u32,
                raw_len: column.raw_bytes(),
                min,
                max,
            });
            self.position += format::PAGE_HEADER_LEN + payload.len() as u64;
        }

        self.chunks.push(refs);
        self.rows += rows as u64;
        Ok(())
    }

    /// Writes the manifest and the trailer, flushes the file and returns the
    /// statistics of what was written.
    pub fn finish(mut self) -> Result<SegmentStats> {
        let manifest = Manifest {
            block_rows: self.block_rows,
            columns: self.schema.clone(),
            chunks: std::mem::take(&mut self.chunks),
        };
        let bytes = manifest.encode();
        let manifest_offset = self.position;
        write_all_at(&self.file, &bytes, manifest_offset)?;
        let trailer = format::make_trailer(&bytes, manifest_offset);
        write_all_at(
            &self.file,
            &trailer.encode(),
            manifest_offset + bytes.len() as u64,
        )?;
        self.file.sync_all()?;

        let file_bytes = manifest_offset + bytes.len() as u64 + format::TRAILER_LEN;
        Ok(SegmentStats::from_manifest(&manifest, file_bytes))
    }
}

fn zone_bounds(column: &Column) -> (ZoneStat, ZoneStat) {
    match column {
        Column::Int64(values) if !values.is_empty() => {
            let mut min = values[0];
            let mut max = values[0];
            for &value in &values[1..] {
                if value < min {
                    min = value;
                }
                if value > max {
                    max = value;
                }
            }
            (ZoneStat::Int(min), ZoneStat::Int(max))
        }
        Column::Float64(values) if !values.is_empty() => {
            let mut min = f64::INFINITY;
            let mut max = f64::NEG_INFINITY;
            for &value in values {
                if value.is_nan() {
                    return (ZoneStat::Absent, ZoneStat::Absent);
                }
                if value < min {
                    min = value;
                }
                if value > max {
                    max = value;
                }
            }
            (ZoneStat::Float(min), ZoneStat::Float(max))
        }
        _ => (ZoneStat::Absent, ZoneStat::Absent),
    }
}

#[derive(Clone, Debug)]
pub struct ColumnStats {
    pub name: String,
    pub dtype: DataType,
    pub chunks: usize,
    pub encoded_bytes: u64,
    pub raw_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct SegmentStats {
    pub rows: u64,
    pub blocks: usize,
    pub file_bytes: u64,
    pub columns: Vec<ColumnStats>,
}

impl SegmentStats {
    fn from_manifest(manifest: &Manifest, file_bytes: u64) -> Self {
        let mut columns: Vec<ColumnStats> = manifest
            .columns
            .iter()
            .map(|column| ColumnStats {
                name: column.name.clone(),
                dtype: column.dtype,
                chunks: 0,
                encoded_bytes: 0,
                raw_bytes: 0,
            })
            .collect();
        for block in &manifest.chunks {
            for (index, chunk) in block.iter().enumerate() {
                columns[index].chunks += 1;
                columns[index].encoded_bytes += chunk.encoded_len as u64;
                columns[index].raw_bytes += chunk.raw_len;
            }
        }
        SegmentStats {
            rows: manifest.rows(),
            blocks: manifest.num_blocks(),
            file_bytes,
            columns,
        }
    }

    pub fn encoded_bytes(&self) -> u64 {
        self.columns.iter().map(|c| c.encoded_bytes).sum()
    }

    pub fn raw_bytes(&self) -> u64 {
        self.columns.iter().map(|c| c.raw_bytes).sum()
    }
}

/// Comparison operator used by a scan filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "=" | "==" => Some(CmpOp::Eq),
            "!=" => Some(CmpOp::Ne),
            "<" => Some(CmpOp::Lt),
            "<=" => Some(CmpOp::Le),
            ">" => Some(CmpOp::Gt),
            ">=" => Some(CmpOp::Ge),
            _ => None,
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            CmpOp::Eq => "=",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }
}

/// A single column predicate evaluated against a chunk.
#[derive(Clone, Debug)]
pub enum Filter {
    Int {
        column: usize,
        op: CmpOp,
        value: i64,
    },
    Float {
        column: usize,
        op: CmpOp,
        value: f64,
    },
}

impl Filter {
    pub fn column(&self) -> usize {
        match self {
            Filter::Int { column, .. } | Filter::Float { column, .. } => *column,
        }
    }

    /// Uses the chunk zone map to decide whether the chunk can be skipped.
    fn may_match(&self, chunk: &ChunkRef) -> bool {
        match self {
            Filter::Int { op, value, .. } => match (chunk.min, chunk.max) {
                (ZoneStat::Int(min), ZoneStat::Int(max)) => match op {
                    CmpOp::Eq => min <= *value && *value <= max,
                    CmpOp::Ne => !(min == max && min == *value),
                    CmpOp::Lt => min < *value,
                    CmpOp::Le => min <= *value,
                    CmpOp::Gt => max > *value,
                    CmpOp::Ge => max >= *value,
                },
                _ => true,
            },
            Filter::Float { op, value, .. } => match (chunk.min, chunk.max) {
                (ZoneStat::Float(min), ZoneStat::Float(max)) => {
                    if value.is_nan() {
                        return *op == CmpOp::Ne;
                    }
                    match op {
                        CmpOp::Eq => min <= *value && *value <= max,
                        CmpOp::Ne => !(min == max && min == *value),
                        CmpOp::Lt => min < *value,
                        CmpOp::Le => min <= *value,
                        CmpOp::Gt => max > *value,
                        CmpOp::Ge => max >= *value,
                    }
                }
                _ => true,
            },
        }
    }
}

fn compare_i64(candidate: i64, op: CmpOp, value: i64) -> bool {
    match op {
        CmpOp::Eq => candidate == value,
        CmpOp::Ne => candidate != value,
        CmpOp::Lt => candidate < value,
        CmpOp::Le => candidate <= value,
        CmpOp::Gt => candidate > value,
        CmpOp::Ge => candidate >= value,
    }
}

fn compare_f64(candidate: f64, op: CmpOp, value: f64) -> bool {
    match op {
        CmpOp::Eq => candidate == value,
        CmpOp::Ne => candidate != value,
        CmpOp::Lt => candidate < value,
        CmpOp::Le => candidate <= value,
        CmpOp::Gt => candidate > value,
        CmpOp::Ge => candidate >= value,
    }
}

fn row_matches(filter: &Filter, column: &Column, index: usize) -> Result<bool> {
    match (filter, column) {
        (Filter::Int { op, value, .. }, Column::Int64(values)) => {
            Ok(compare_i64(values[index], *op, *value))
        }
        (Filter::Float { op, value, .. }, Column::Float64(values)) => {
            Ok(compare_f64(values[index], *op, *value))
        }
        _ => Err(Error::Format(
            "filter type does not match the column type".to_string(),
        )),
    }
}

fn numeric_at(column: &Column, index: usize) -> Result<f64> {
    match column {
        Column::Int64(values) => Ok(values[index] as f64),
        Column::Float64(values) => Ok(values[index]),
        _ => Err(Error::Usage(
            "sum requires an int64 or float64 column".to_string(),
        )),
    }
}

fn find_column(decoded: &[(usize, Column)], index: usize) -> Option<&Column> {
    decoded
        .iter()
        .find(|(column, _)| *column == index)
        .map(|(_, values)| values)
}

/// Result of a filtered aggregate scan.
#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub rows_total: u64,
    pub rows_matched: u64,
    pub blocks_total: usize,
    pub blocks_scanned: usize,
    pub blocks_pruned: usize,
    pub bytes_read: u64,
    pub sum: Option<f64>,
}

/// Result of a full integrity pass.
#[derive(Clone, Debug)]
pub struct VerifyReport {
    pub chunks: usize,
    pub rows: u64,
}

/// Reads a segment file.
pub struct SegmentReader {
    file: File,
    manifest: Manifest,
    file_bytes: u64,
}

impl SegmentReader {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let file = File::open(path)?;
        let file_bytes = file.metadata()?.len();
        if file_bytes < format::HEADER_LEN + format::TRAILER_LEN {
            return Err(Error::Format(
                "file is too small to hold a segment header and trailer".to_string(),
            ));
        }

        let mut header_bytes = [0u8; format::HEADER_LEN as usize];
        read_exact_at(&file, &mut header_bytes, 0)?;
        let header_block_rows = format::decode_header(&header_bytes)?;

        let mut trailer_bytes = [0u8; format::TRAILER_LEN as usize];
        read_exact_at(&file, &mut trailer_bytes, file_bytes - format::TRAILER_LEN)?;
        let trailer = format::Trailer::decode(&trailer_bytes)?;

        let manifest_end = trailer
            .manifest_offset
            .checked_add(trailer.manifest_len as u64)
            .and_then(|end| end.checked_add(format::TRAILER_LEN))
            .ok_or_else(|| Error::Format("manifest offset overflows".to_string()))?;
        if manifest_end != file_bytes {
            return Err(Error::Format(
                "manifest does not line up with the trailer".to_string(),
            ));
        }
        if trailer.manifest_offset < format::HEADER_LEN {
            return Err(Error::Format(
                "manifest starts inside the file header".to_string(),
            ));
        }

        let mut manifest_bytes = vec![0u8; trailer.manifest_len as usize];
        read_exact_at(&file, &mut manifest_bytes, trailer.manifest_offset)?;
        if crc32(&manifest_bytes) != trailer.manifest_checksum {
            return Err(Error::Corrupt(
                "manifest checksum does not match".to_string(),
            ));
        }
        let manifest = Manifest::decode(&manifest_bytes)?;
        if manifest.block_rows != header_block_rows {
            return Err(Error::Format(
                "file header and manifest disagree on the block size".to_string(),
            ));
        }

        for (block_index, block) in manifest.chunks.iter().enumerate() {
            let rows = block[0].num_values;
            for (column_index, chunk) in block.iter().enumerate() {
                if chunk.num_values != rows {
                    return Err(Error::Format(format!(
                        "block {block_index} has inconsistent row counts"
                    )));
                }
                let end = chunk
                    .offset
                    .checked_add(format::PAGE_HEADER_LEN + chunk.encoded_len as u64)
                    .ok_or_else(|| Error::Format("chunk offset overflows".to_string()))?;
                if chunk.offset < format::HEADER_LEN || end > trailer.manifest_offset {
                    return Err(Error::Format(format!(
                        "chunk {block_index}:{column_index} points outside the data area"
                    )));
                }
            }
        }

        Ok(SegmentReader {
            file,
            manifest,
            file_bytes,
        })
    }

    pub fn schema(&self) -> &[ColumnDef] {
        &self.manifest.columns
    }

    pub fn rows(&self) -> u64 {
        self.manifest.rows()
    }

    pub fn blocks(&self) -> usize {
        self.manifest.num_blocks()
    }

    pub fn file_bytes(&self) -> u64 {
        self.file_bytes
    }

    pub fn stats(&self) -> SegmentStats {
        SegmentStats::from_manifest(&self.manifest, self.file_bytes)
    }

    pub fn read_chunk(&self, block: usize, column: usize) -> Result<Column> {
        let chunk = self
            .manifest
            .chunks
            .get(block)
            .and_then(|row| row.get(column))
            .ok_or_else(|| {
                Error::Usage(format!("block {block} or column {column} is out of range"))
            })?;
        let data_type = self.manifest.columns[column].dtype;

        let mut header_bytes = [0u8; format::PAGE_HEADER_LEN as usize];
        read_exact_at(&self.file, &mut header_bytes, chunk.offset)?;
        let header = PageHeader::decode(&header_bytes)?;
        if header.codec != chunk.codec
            || header.num_values != chunk.num_values
            || header.payload_len != chunk.encoded_len
        {
            return Err(Error::Corrupt(format!(
                "page header of block {block} column {column} disagrees with the manifest"
            )));
        }

        let mut payload = vec![0u8; header.payload_len as usize];
        read_exact_at(
            &self.file,
            &mut payload,
            chunk.offset + format::PAGE_HEADER_LEN,
        )?;
        if crc32(&payload) != header.checksum {
            return Err(Error::Corrupt(format!(
                "checksum mismatch in block {block} column {column}"
            )));
        }

        codec::decode(
            header.codec,
            data_type,
            &payload,
            header.num_values as usize,
        )
    }

    pub fn read_block(&self, block: usize, projection: &[usize]) -> Result<Vec<Column>> {
        if block >= self.manifest.num_blocks() {
            return Err(Error::Usage(format!("block {block} is out of range")));
        }
        let mut columns = Vec::with_capacity(projection.len());
        for &column in projection {
            columns.push(self.read_chunk(block, column)?);
        }
        Ok(columns)
    }

    /// Runs an optional predicate and an optional sum over the whole segment,
    /// skipping chunks whose zone map cannot satisfy the predicate.
    pub fn scan(&self, filter: Option<&Filter>, sum_column: Option<usize>) -> Result<ScanReport> {
        if let Some(filter) = filter {
            let column = self.manifest.columns.get(filter.column()).ok_or_else(|| {
                Error::Usage(format!("column {} is out of range", filter.column()))
            })?;
            let ok = matches!(
                (filter, column.dtype),
                (Filter::Int { .. }, DataType::Int64) | (Filter::Float { .. }, DataType::Float64)
            );
            if !ok {
                return Err(Error::Usage(format!(
                    "predicate type does not match column '{}'",
                    column.name
                )));
            }
        }
        if let Some(column) = sum_column {
            let declaration = self
                .manifest
                .columns
                .get(column)
                .ok_or_else(|| Error::Usage(format!("column {column} is out of range")))?;
            if !matches!(declaration.dtype, DataType::Int64 | DataType::Float64) {
                return Err(Error::Usage(format!(
                    "sum requires a numeric column, '{}' is {}",
                    declaration.name,
                    declaration.dtype.name()
                )));
            }
        }

        let mut report = ScanReport {
            rows_total: self.rows(),
            blocks_total: self.manifest.num_blocks(),
            sum: sum_column.map(|_| 0.0),
            ..ScanReport::default()
        };

        for block_index in 0..self.manifest.num_blocks() {
            let block = &self.manifest.chunks[block_index];

            if let Some(filter) = filter {
                if !filter.may_match(&block[filter.column()]) {
                    report.blocks_pruned += 1;
                    continue;
                }
            }

            let mut needed: Vec<usize> = Vec::new();
            if let Some(filter) = filter {
                needed.push(filter.column());
            }
            if let Some(column) = sum_column {
                if !needed.contains(&column) {
                    needed.push(column);
                }
            }
            let mut decoded = Vec::with_capacity(needed.len());
            for column in needed {
                decoded.push((column, self.read_chunk(block_index, column)?));
                report.bytes_read += block[column].encoded_len as u64;
            }

            let filter_values = filter.and_then(|f| find_column(&decoded, f.column()));
            let sum_values = sum_column.and_then(|c| find_column(&decoded, c));
            let rows = block[0].num_values as usize;
            let mut total = 0.0f64;

            for index in 0..rows {
                let matched = match (filter, filter_values) {
                    (Some(filter), Some(column)) => row_matches(filter, column, index)?,
                    _ => true,
                };
                if matched {
                    report.rows_matched += 1;
                    if let Some(column) = sum_values {
                        total += numeric_at(column, index)?;
                    }
                }
            }
            if let Some(sum) = report.sum.as_mut() {
                *sum += total;
            }
            report.blocks_scanned += 1;
        }

        Ok(report)
    }

    /// Reads and decodes every chunk, verifying checksums and structure.
    pub fn verify(&self) -> Result<VerifyReport> {
        let mut chunks = 0usize;
        for block in 0..self.manifest.num_blocks() {
            for column in 0..self.manifest.columns.len() {
                self.read_chunk(block, column)?;
                chunks += 1;
            }
        }
        Ok(VerifyReport {
            chunks,
            rows: self.rows(),
        })
    }
}
