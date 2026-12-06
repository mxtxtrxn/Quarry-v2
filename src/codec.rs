//! Column types, value encodings and the decoders that mirror them.
//!
//! Every block is encoded independently. The encoder always builds the plain
//! representation and keeps the compressed one only when it is strictly
//! smaller, so a column with no runs or no repeated values is stored verbatim.

use std::collections::HashMap;

use crate::error::{Error, Result};

/// Logical type of a column.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DataType {
    Int64,
    Float64,
    Bool,
    Utf8,
}

impl DataType {
    pub fn name(self) -> &'static str {
        match self {
            DataType::Int64 => "int64",
            DataType::Float64 => "float64",
            DataType::Bool => "bool",
            DataType::Utf8 => "utf8",
        }
    }

    pub fn code(self) -> u8 {
        match self {
            DataType::Int64 => 1,
            DataType::Float64 => 2,
            DataType::Bool => 3,
            DataType::Utf8 => 4,
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(DataType::Int64),
            2 => Some(DataType::Float64),
            3 => Some(DataType::Bool),
            4 => Some(DataType::Utf8),
            _ => None,
        }
    }
}

/// Physical encoding of a column chunk.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Codec {
    /// Values stored back to back in little endian.
    Plain = 0,
    /// Run-length encoded `(value, run length)` pairs.
    Rle = 1,
    /// One bit per boolean value.
    Bitpack = 2,
    /// Dictionary of distinct strings plus one code per value.
    Dict = 3,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::Plain => "plain",
            Codec::Rle => "rle",
            Codec::Bitpack => "bitpack",
            Codec::Dict => "dict",
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Codec::Plain),
            1 => Some(Codec::Rle),
            2 => Some(Codec::Bitpack),
            3 => Some(Codec::Dict),
            _ => None,
        }
    }
}

/// A column of values held in memory.
#[derive(Clone, Debug, PartialEq)]
pub enum Column {
    Int64(Vec<i64>),
    Float64(Vec<f64>),
    Bool(Vec<bool>),
    Utf8(Vec<String>),
}

impl Column {
    pub fn data_type(&self) -> DataType {
        match self {
            Column::Int64(_) => DataType::Int64,
            Column::Float64(_) => DataType::Float64,
            Column::Bool(_) => DataType::Bool,
            Column::Utf8(_) => DataType::Utf8,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Column::Int64(v) => v.len(),
            Column::Float64(v) => v.len(),
            Column::Bool(v) => v.len(),
            Column::Utf8(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Size of the column in the plain representation, used for compression
    /// ratios. Strings are counted as a 4 byte length prefix plus their UTF-8
    /// bytes.
    pub fn raw_bytes(&self) -> u64 {
        match self {
            Column::Int64(v) => 8 * v.len() as u64,
            Column::Float64(v) => 8 * v.len() as u64,
            Column::Bool(v) => v.len() as u64,
            Column::Utf8(v) => v.iter().map(|s| 4u64 + s.len() as u64).sum::<u64>(),
        }
    }
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Encodes a column and returns the chosen codec together with its payload.
pub fn encode(column: &Column) -> (Codec, Vec<u8>) {
    match column {
        Column::Int64(values) => encode_i64(values),
        Column::Float64(values) => encode_f64(values),
        Column::Bool(values) => (Codec::Bitpack, encode_bool(values)),
        Column::Utf8(values) => encode_utf8(values),
    }
}

fn encode_i64(values: &[i64]) -> (Codec, Vec<u8>) {
    let mut plain = Vec::with_capacity(values.len() * 8);
    for &value in values {
        put_i64(&mut plain, value);
    }
    if values.is_empty() {
        return (Codec::Plain, plain);
    }

    let mut runs: Vec<(i64, u32)> = Vec::new();
    for &value in values {
        match runs.last_mut() {
            Some((last, count)) if *last == value && *count < u32::MAX => *count += 1,
            _ => runs.push((value, 1)),
        }
    }
    let mut rle = Vec::with_capacity(4 + runs.len() * 12);
    put_u32(&mut rle, runs.len() as u32);
    for (value, count) in runs {
        put_i64(&mut rle, value);
        put_u32(&mut rle, count);
    }

    if rle.len() < plain.len() {
        (Codec::Rle, rle)
    } else {
        (Codec::Plain, plain)
    }
}

fn encode_f64(values: &[f64]) -> (Codec, Vec<u8>) {
    let mut plain = Vec::with_capacity(values.len() * 8);
    for &value in values {
        put_u64(&mut plain, value.to_bits());
    }
    if values.is_empty() {
        return (Codec::Plain, plain);
    }

    let mut runs: Vec<(u64, u32)> = Vec::new();
    for &value in values {
        let bits = value.to_bits();
        match runs.last_mut() {
            Some((last, count)) if *last == bits && *count < u32::MAX => *count += 1,
            _ => runs.push((bits, 1)),
        }
    }
    let mut rle = Vec::with_capacity(4 + runs.len() * 12);
    put_u32(&mut rle, runs.len() as u32);
    for (bits, count) in runs {
        put_u64(&mut rle, bits);
        put_u32(&mut rle, count);
    }

    if rle.len() < plain.len() {
        (Codec::Rle, rle)
    } else {
        (Codec::Plain, plain)
    }
}

fn encode_bool(values: &[bool]) -> Vec<u8> {
    let mut out = vec![0u8; (values.len() + 7) / 8];
    for (index, &value) in values.iter().enumerate() {
        if value {
            out[index / 8] |= 1 << (index % 8);
        }
    }
    out
}

fn plain_utf8(values: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        put_u32(&mut out, value.len() as u32);
        out.extend_from_slice(value.as_bytes());
    }
    out
}

fn encode_utf8(values: &[String]) -> (Codec, Vec<u8>) {
    let plain = plain_utf8(values);
    if values.is_empty() {
        return (Codec::Plain, plain);
    }

    let mut index: HashMap<&str, u32> = HashMap::new();
    let mut dictionary: Vec<&str> = Vec::new();
    let mut codes: Vec<u32> = Vec::with_capacity(values.len());
    for value in values {
        let next = dictionary.len() as u32;
        let code = *index.entry(value.as_str()).or_insert_with(|| {
            dictionary.push(value.as_str());
            next
        });
        codes.push(code);
    }

    let mut dict = Vec::new();
    put_u32(&mut dict, dictionary.len() as u32);
    for entry in &dictionary {
        put_u32(&mut dict, entry.len() as u32);
        dict.extend_from_slice(entry.as_bytes());
    }
    for code in &codes {
        put_u32(&mut dict, *code);
    }

    if dict.len() < plain.len() {
        (Codec::Dict, dict)
    } else {
        (Codec::Plain, plain)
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
            .ok_or_else(|| Error::Corrupt("payload length overflow".to_string()))?;
        if end > self.bytes.len() {
            return Err(Error::Corrupt(format!(
                "truncated payload: need {count} bytes at offset {}",
                self.position
            )));
        }
        let slice = &self.bytes[self.position..end];
        self.position = end;
        Ok(slice)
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

    fn i64(&mut self) -> Result<i64> {
        Ok(self.u64()? as i64)
    }

    fn string(&mut self) -> Result<String> {
        let length = self.u32()? as usize;
        let bytes = self.take(length)?;
        String::from_utf8(bytes.to_vec())
            .map_err(|_| Error::Corrupt("string value is not valid UTF-8".to_string()))
    }

    fn expect_end(&self) -> Result<()> {
        if self.position == self.bytes.len() {
            Ok(())
        } else {
            Err(Error::Corrupt(format!(
                "payload has {} trailing bytes",
                self.bytes.len() - self.position
            )))
        }
    }
}

/// Decodes a payload back into a column.
pub fn decode(
    codec: Codec,
    data_type: DataType,
    payload: &[u8],
    num_values: usize,
) -> Result<Column> {
    let mut cursor = Cursor::new(payload);
    let column = match (data_type, codec) {
        (DataType::Int64, Codec::Plain) => {
            if payload.len() != num_values * 8 {
                return Err(Error::Corrupt(format!(
                    "int64 plain payload is {} bytes, expected {}",
                    payload.len(),
                    num_values * 8
                )));
            }
            let mut values = Vec::with_capacity(num_values);
            for _ in 0..num_values {
                values.push(cursor.i64()?);
            }
            Column::Int64(values)
        }
        (DataType::Int64, Codec::Rle) => {
            let runs = cursor.u32()? as usize;
            if runs > num_values {
                return Err(Error::Corrupt("run count exceeds value count".to_string()));
            }
            let mut values = Vec::with_capacity(num_values);
            for _ in 0..runs {
                let value = cursor.i64()?;
                let count = cursor.u32()? as usize;
                if values.len() + count > num_values {
                    return Err(Error::Corrupt("runs exceed value count".to_string()));
                }
                values.extend(std::iter::repeat(value).take(count));
            }
            if values.len() != num_values {
                return Err(Error::Corrupt(format!(
                    "rle produced {} values, expected {}",
                    values.len(),
                    num_values
                )));
            }
            Column::Int64(values)
        }
        (DataType::Float64, Codec::Plain) => {
            if payload.len() != num_values * 8 {
                return Err(Error::Corrupt(format!(
                    "float64 plain payload is {} bytes, expected {}",
                    payload.len(),
                    num_values * 8
                )));
            }
            let mut values = Vec::with_capacity(num_values);
            for _ in 0..num_values {
                values.push(f64::from_bits(cursor.u64()?));
            }
            Column::Float64(values)
        }
        (DataType::Float64, Codec::Rle) => {
            let runs = cursor.u32()? as usize;
            if runs > num_values {
                return Err(Error::Corrupt("run count exceeds value count".to_string()));
            }
            let mut values = Vec::with_capacity(num_values);
            for _ in 0..runs {
                let bits = cursor.u64()?;
                let count = cursor.u32()? as usize;
                if values.len() + count > num_values {
                    return Err(Error::Corrupt("runs exceed value count".to_string()));
                }
                values.extend(std::iter::repeat(f64::from_bits(bits)).take(count));
            }
            if values.len() != num_values {
                return Err(Error::Corrupt(format!(
                    "rle produced {} values, expected {}",
                    values.len(),
                    num_values
                )));
            }
            Column::Float64(values)
        }
        (DataType::Bool, Codec::Bitpack) => {
            let expected = (num_values + 7) / 8;
            if payload.len() != expected {
                return Err(Error::Corrupt(format!(
                    "bool bitpack payload is {} bytes, expected {}",
                    payload.len(),
                    expected
                )));
            }
            let bytes = cursor.take(expected)?;
            let mut values = Vec::with_capacity(num_values);
            for index in 0..num_values {
                values.push(bytes[index / 8] & (1 << (index % 8)) != 0);
            }
            Column::Bool(values)
        }
        (DataType::Utf8, Codec::Plain) => {
            let mut values = Vec::with_capacity(num_values);
            for _ in 0..num_values {
                values.push(cursor.string()?);
            }
            Column::Utf8(values)
        }
        (DataType::Utf8, Codec::Dict) => {
            let entries = cursor.u32()? as usize;
            if entries > payload.len() {
                return Err(Error::Corrupt(
                    "dictionary size exceeds payload".to_string(),
                ));
            }
            let mut dictionary = Vec::with_capacity(entries);
            for _ in 0..entries {
                dictionary.push(cursor.string()?);
            }
            let mut values = Vec::with_capacity(num_values);
            for _ in 0..num_values {
                let code = cursor.u32()? as usize;
                let value = dictionary.get(code).ok_or_else(|| {
                    Error::Corrupt(format!("dictionary code {code} is out of range"))
                })?;
                values.push(value.clone());
            }
            Column::Utf8(values)
        }
        (data_type, codec) => {
            return Err(Error::Format(format!(
                "codec {} is not valid for type {}",
                codec.name(),
                data_type.name()
            )))
        }
    };
    cursor.expect_end()?;
    Ok(column)
}
