# Quarry v2

Quarry v2 is a columnar analytics storage format and a small engine that writes and
scans it. It is a single binary, has no external dependencies, and builds on the
Rust standard library alone.

The repository currently implements the storage layer: a self-describing file
format, adaptive value encodings, checksums on every page, zone maps for chunk
pruning, a filtered aggregate scan, an integrity checker and a deterministic
dataset generator. The SQL front end and the distributed executor are on the
[roadmap](docs/roadmap.md).

## Format at a glance

A segment file is append-only and immutable once closed:

```text
+----------------+  64 bytes: magic, version, block size
| data pages ... |  one page per column chunk, 32 byte header + payload
+----------------+
| manifest       |  schema, chunk directory, zone maps
+----------------+
| trailer        |  24 bytes: manifest offset, length and checksum
+----------------+
```

The manifest is read once; column chunks are decoded on demand. Every page
carries a CRC-32 of its payload, and the manifest carries its own checksum, so a
truncated write or a flipped byte is reported instead of silently returning
wrong values.

The byte-level specification is in [docs/format.md](docs/format.md).

## Build and test

```sh
cargo build --release
cargo test
```

There are no dependencies to fetch. The crate targets stable Rust 1.70 or newer
and has no `build.rs`.

## Try it

The `write` command generates a deterministic dataset from a seed. Every string
is a reserved example value; nothing is downloaded.

```sh
target/release/quarry write --path data/events.qry --rows 200000 --seed 11
target/release/quarry stats --path data/events.qry
target/release/quarry scan  --path data/events.qry --where "id > 150000" --sum id
target/release/quarry verify --path data/events.qry
```

`quarry stats` reports how each column was encoded:

```text
rows          200000
blocks        4
file          9.9 MiB

column       type       chunks      encoded          raw    saved
id           int64           4      1.5 MiB      1.5 MiB     0.0%
tenant       utf8            4    785.0 KiB      2.9 MiB    73.2%
email        utf8            4      5.3 MiB      5.3 MiB     0.0%
amount       float64         4      1.5 MiB      1.5 MiB     0.0%
active       bool            4     24.4 KiB    195.3 KiB    87.5%
region       utf8            4    781.6 KiB      2.3 MiB    66.6%

column data   13.7 MiB -> 9.9 MiB (27.6% smaller)
```

The scan below reads only the blocks whose zone map can contain an `id` above
150000, so two of the four blocks are skipped before any payload is touched:

```text
rows total    200000
rows matched  50000
sum           8750025000.0000
blocks        2 scanned, 2 pruned
bytes read    538.5 KiB
time          0.002s
```

## Encodings

Each block is encoded independently. The writer builds the plain representation
and the candidate compressed representation, and keeps the compressed one only
when it is strictly smaller.

| Type      | Plain                    | Compressed                              |
| --------- | ------------------------ | --------------------------------------- |
| `int64`   | 8 bytes little endian    | run-length `(value, count)` pairs       |
| `float64` | 8 bytes little endian    | run-length over bit patterns            |
| `bool`    | one byte per value       | one bit per value, LSB first            |
| `utf8`    | length prefix + bytes    | dictionary of distinct values + codes   |

This is why a monotonically increasing `id` stays at 0% saved while a low
cardinality string column drops by two thirds: the encoder is chosen per block,
not declared by the schema.

## Integrity

- CRC-32 on every column chunk payload.
- CRC-32 on the manifest.
- File and manifest magic numbers and a format version.
- Structural validation of chunk offsets, row counts and page headers.
- `quarry verify` decodes every chunk, so it exercises the decoders as well as
  the checksums.

## Layout

```text
src/codec.rs        column types, encoders and decoders
src/format.rs       file header, page header, manifest, trailer
src/segment.rs      segment writer, reader, scan and verify
src/gen.rs          deterministic dataset generator
src/crc32.rs        CRC-32 table and checksum
src/io_at.rs        positional file I/O
src/main.rs         command line front end
tests/roundtrip.rs  roundtrip, pruning, corruption and validation tests
docs/               format specification, roadmap and benchmark notes
```

## Limitations

This is the storage layer, not a finished database:

- No `NULL` support yet. Columns are dense.
- No updates or deletes. Segments are immutable; replacing data means writing a
  new segment.
- The scan is single-threaded and does not spill to disk.
- Projection is exposed through the reader API; the CLI reports aggregates.
- There is no SQL parser, no optimizer and no join yet.
- The manifest is loaded whole. That is fine for the current block counts and is
  the first thing to change when block counts grow.

## Benchmarks

`quarry bench` measures write throughput, a metadata count, an aggregate scan
that decodes a column, a filtered aggregate scan and a full verification pass.
See [docs/benchmarks.md](docs/benchmarks.md) for the method and a sample run.

## License

MIT License. See [LICENSE](LICENSE).

Copyright (c) 2026 mxtxtrxn.
