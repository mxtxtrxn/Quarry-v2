# Roadmap

The format is the foundation; everything else builds on it. Milestones are
ordered so each one leaves the repository in a demonstrable state.

| Milestone | Scope | Status |
| --------- | ----- | ------ |
| M0 | Columnar file format, page checksums, adaptive encodings, writer and reader | Done |
| M1 | Projection and predicate pushdown over zone maps | Done |
| M2 | SQL front end: parser, binder, logical plan | Planned |
| M3 | Vectorized executor with batched operators | Partial: block-at-a-time evaluation |
| M4 | Memory budget and spilling to disk | Planned |
| M5 | Joins and a cost-based plan choice | Planned |
| M6 | Column statistics and cardinality estimation | Partial: zone maps only |
| M7 | Intra-query parallelism with work stealing | Planned |
| M8 | Multi-process execution with shuffle and fault injection | Planned |
| M9 | Ingest path with write-ahead log, MVCC and compaction | Planned |
| M10 | `EXPLAIN ANALYZE` with per-operator counters | Partial: scan report |

## Near-term work

The next useful step is M2, because a query language makes the storage layer
testable from the outside. The parser only needs to cover a subset: `SELECT`,
`WHERE`, `GROUP BY`, `ORDER BY`, `LIMIT`, inner joins and aggregate functions.

While that lands, two storage issues deserve attention:

- **Null support.** A validity bitmap per chunk, with encoders skipping null
  slots and decoders reconstructing them. This changes the page layout and needs
  a format version bump.
- **Manifest footprint.** At high block counts the manifest dominates open time.
  The fix is a two-level directory: one small root page pointing at directory
  pages, so open reads a constant number of pages.

## Design constraints

- Stable Rust and the standard library only. No `build.rs`.
- The reader never trusts the file: every offset, length and checksum is
  validated before use.
- Encodings are selected per block, not declared per column.
- A segment is immutable. Mutations are expressed by writing new segments.
- Any new on-disk field requires a version bump and a reader that rejects
  versions it does not understand.
