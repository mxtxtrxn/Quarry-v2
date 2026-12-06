# Benchmarks

`quarry bench` writes a generated dataset to a temporary file, then measures:

| Line | What it does |
| ---- | ------------ |
| `write` | generates and encodes every column chunk, then writes the manifest |
| `count` | reads the manifest only; no payload is decoded |
| `sum(id)` | decodes the `id` column of every block and sums it |
| `filter+sum` | prunes blocks by zone map, then decodes `amount` and sums matching rows |
| `verify` | decodes every chunk of every column and checks checksums |

Run it with:

```sh
cargo build --release
target/release/quarry bench --rows 2000000 --repeat 3
```

Sample output from a development machine, 2,000,000 rows and a 65,536 row
block size:

```text
rows          2000000
block         65536
repetitions   3

write         1.411s   99.5 MiB   70.5 MiB/s
count         0.001s   2116.8 M rows/s
sum(id)       0.051s   39.0 M rows/s
filter+sum    0.064s   31.4 M rows/s   1000743 rows matched, sum 7505058002.87
verify        0.691s   186 chunks
```

## How to read these numbers

- The `count` line is a metadata operation. It is fast because it never touches
  a payload; it is reported separately so it is not confused with a scan.
- The scan path is single-threaded. Core count matters little; memory bandwidth
  and whether the file is in the page cache matter a lot.
- The first run after writing a large file may read from disk instead of cache.
  Repeat the measurement before drawing conclusions.
- Throughput is reported against the total row count, not the rows actually
  decoded. For `filter+sum` that understates the speed of the blocks that were
  scanned, so read it together with the pruned block count in the scan report.
- Absolute numbers are hardware dependent. Compare runs on the same machine and
  with the same `--rows`, `--block` and `--seed` values.

## Sizing

At roughly 50 bytes per row after encoding, the defaults produce:

| Rows | File size | Note |
| ---- | --------- | ---- |
| 1,000,000 | ~50 MiB | quick check |
| 20,000,000 | ~1 GiB | comfortable on a laptop |
| 100,000,000 | ~5 GiB | useful for spilling and memory work |

Use `--block` to change the trade-off between zone-map granularity and manifest
size. Smaller blocks prune more precisely but add directory entries.
