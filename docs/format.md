# Segment format, version 1

All integers are little endian. All offsets are absolute from the start of the
file. A segment is written once and never modified in place.

## File layout

```text
0                    file header (64 bytes)
64                   column chunk pages
...
manifest_offset      manifest (variable length)
manifest_offset+len  trailer (24 bytes)
```

The file ends immediately after the trailer. There is no padding between pages.

## File header

| Offset | Size | Field       | Value                        |
| ------ | ---- | ----------- | ---------------------------- |
| 0      | 8    | magic       | `QRYFMT01`                   |
| 8      | 4    | version     | `1`                          |
| 12     | 4    | block_rows  | rows per full block, nonzero |
| 16     | 4    | flags       | `0`                          |
| 20     | 44   | reserved    | zero                         |

`block_rows` is the maximum number of rows in a block. The last block of a
segment may be shorter.

## Column chunk page

Every column of every block is stored as one page: a 32 byte header followed by
the encoded payload.

| Offset | Size | Field        | Notes                              |
| ------ | ---- | ------------ | ---------------------------------- |
| 0      | 1    | kind         | `1` for a column chunk             |
| 1      | 1    | codec        | see the codec table                |
| 2      | 4    | num_values   | number of values in this chunk     |
| 6      | 4    | payload_len  | bytes of payload                   |
| 10     | 8    | first_row    | row offset of the first value      |
| 18     | 4    | checksum     | CRC-32 of the payload              |
| 22     | 10   | reserved     | zero                               |

Pages are contiguous. A reader never needs to seek past `payload_len` to find
the next page, because it reads the page directory from the manifest.

## Manifest

| Offset | Size | Field         |
| ------ | ---- | ------------- |
| 0      | 8    | magic `QRYMAN01` |
| 8      | 4    | version       |
| 12     | 4    | block_rows    |
| 16     | 4    | num_blocks    |
| 20     | 4    | num_columns   |
| 24     | ...  | schema        |
| ...    | ...  | chunk records |

Schema entries are written column by column:

| Size | Field     |
| ---- | --------- |
| 1    | name_len  |
| var  | name      |
| 1    | type code |

Type codes are `1` int64, `2` float64, `3` bool and `4` utf8. Column names must
be non-empty, at most 255 bytes, unique and valid UTF-8.

Chunk records are written block by block, and within a block column by column:

| Size | Field        |
| ---- | ------------ |
| 8    | offset       |
| 4    | num_values   |
| 1    | codec        |
| 4    | encoded_len  |
| 8    | raw_len      |
| 9    | min          |
| 9    | max          |

`raw_len` is the size the column would take in the plain representation,
including the 4 byte length prefix for strings. It is used only for compression
statistics.

A zone statistic is a one byte tag followed by eight bytes:

| Tag | Meaning | Payload                       |
| --- | ------- | ----------------------------- |
| 0   | absent  | eight zero bytes              |
| 1   | int64   | the value                     |
| 2   | float64 | the IEEE 754 bit pattern      |

Only numeric columns carry statistics. A float column that contains `NaN` has no
statistics for that block, because `NaN` breaks the ordering assumptions a zone
map relies on.

## Trailer

| Offset | Size | Field              |
| ------ | ---- | ------------------ |
| 0      | 8    | manifest_offset    |
| 8      | 4    | manifest_len       |
| 12     | 4    | manifest_checksum  |
| 16     | 8    | magic `QRYEND01`   |

The reader locates the manifest by reading the last 24 bytes of the file.

## Codecs

| Code | Name    | Types    | Payload |
| ---- | ------- | -------- | ------- |
| 0    | plain   | all      | see below |
| 1    | rle     | int64, float64 | `u32 run_count`, then `(value, u32 count)` pairs |
| 2    | bitpack | bool     | `ceil(num_values / 8)` bytes, least significant bit first |
| 3    | dict    | utf8     | `u32 entry_count`, entries as `(u32 len, bytes)`, then one `u32` code per value |

Plain payloads:

- int64: `num_values` signed 64 bit integers.
- float64: `num_values` IEEE 754 bit patterns stored as unsigned 64 bit integers.
- bool: one byte per value, `0` or `1`.
- utf8: `num_values` records of `(u32 len, bytes)`.

The dictionary codec stores codes in value order, so decoding is a lookup per
value without any auxiliary index.

## Encoding selection

The writer always builds the plain payload. For int64 and float64 it also builds
the run-length payload, and for utf8 the dictionary payload. The compressed form
is used only when it is strictly smaller than the plain form. Empty chunks are
written as plain with an empty payload.

Because selection happens per block, the codec of a column can change from one
block to the next. The manifest records the codec actually used for each chunk.

## Validation performed by the reader

Opening a segment checks the file magic, the format version and the block size,
then reads the trailer and verifies that the manifest ends exactly where the
trailer begins. The manifest checksum is verified before parsing.

Parsing the manifest rejects unknown versions, zero block sizes, empty or
duplicate column names, unknown type or codec codes, chunk row counts larger
than the block size, and a directory that cannot possibly fit in the manifest
bytes.

Opening also validates that every chunk lies between the file header and the
manifest, that chunk row counts agree across a block, and that the file header
and the manifest agree on the block size. Reading a chunk verifies that the page
header matches the manifest, recomputes the payload checksum, and requires the
decoder to consume the payload exactly with no trailing bytes.

## Known limitations

- No null bitmap. Every value is present.
- No compression codec beyond the encodings listed above.
- No per-column statistics other than integer and float zone maps.
- The manifest is not paged, so opening a segment costs one read proportional to
  the number of chunks.
