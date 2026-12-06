use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use quarry::codec::{self, Codec, Column, DataType};
use quarry::format::{self, ColumnDef};
use quarry::gen::Generator;
use quarry::{CmpOp, Error, Filter, SegmentReader, SegmentWriter};

fn temp_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("quarry-test-{}-{label}.qry", std::process::id()))
}

fn schema() -> Vec<ColumnDef> {
    vec![
        ColumnDef::new("id", DataType::Int64),
        ColumnDef::new("label", DataType::Utf8),
        ColumnDef::new("score", DataType::Float64),
        ColumnDef::new("ok", DataType::Bool),
    ]
}

fn rows(ids: &[i64]) -> Vec<Column> {
    vec![
        Column::Int64(ids.to_vec()),
        Column::Utf8(ids.iter().map(|id| format!("row-{id:03}")).collect()),
        Column::Float64(ids.iter().map(|id| *id as f64 / 4.0).collect()),
        Column::Bool(ids.iter().map(|id| id % 2 == 0).collect()),
    ]
}

#[test]
fn codec_roundtrip_covers_every_type() {
    let cases = vec![
        Column::Int64(vec![4, 4, 4, 4, 9, 9, 1]),
        Column::Int64(vec![]),
        Column::Float64(vec![0.25, 0.25, -3.5, 1024.0]),
        Column::Bool(vec![
            true, false, true, true, false, false, false, true, true,
        ]),
        Column::Utf8(
            ["tenant-0001", "tenant-0002", "tenant-0001"]
                .iter()
                .map(|value| value.to_string())
                .collect(),
        ),
        Column::Utf8(
            (0..500)
                .map(|index| format!("user-{index:05}@example.com"))
                .collect(),
        ),
        Column::Utf8(vec![]),
    ];

    for column in cases {
        let (codec, payload) = codec::encode(&column);
        let decoded = codec::decode(codec, column.data_type(), &payload, column.len()).unwrap();
        assert_eq!(decoded, column);
    }
}

#[test]
fn encoder_picks_the_smaller_representation() {
    let repeated = codec::encode(&Column::Int64(vec![7; 1024]));
    assert_eq!(repeated.0, Codec::Rle);

    let ascending = codec::encode(&Column::Int64((0..1024).collect()));
    assert_eq!(ascending.0, Codec::Plain);

    let booleans = codec::encode(&Column::Bool(vec![true; 1024]));
    assert_eq!(booleans.0, Codec::Bitpack);
    assert_eq!(booleans.1.len(), 128);

    let low_cardinality = codec::encode(&Column::Utf8(vec!["tenant-0001".to_string(); 1024]));
    assert_eq!(low_cardinality.0, Codec::Dict);

    let high_cardinality = codec::encode(&Column::Utf8(
        (0..512)
            .map(|index| format!("user-{index:05}@example.com"))
            .collect(),
    ));
    assert_eq!(high_cardinality.0, Codec::Plain);
}

#[test]
fn write_and_read_roundtrip() {
    let path = temp_path("roundtrip");
    let blocks = vec![rows(&[1, 2, 3]), rows(&[4, 5, 6])];

    let mut writer = SegmentWriter::create(&path, &schema(), 4).unwrap();
    for block in &blocks {
        writer.write_block(block).unwrap();
    }
    let stats = writer.finish().unwrap();
    assert_eq!(stats.rows, 6);
    assert_eq!(stats.blocks, 2);

    {
        let reader = SegmentReader::open(&path).unwrap();
        assert_eq!(reader.rows(), 6);
        assert_eq!(reader.blocks(), 2);
        assert_eq!(reader.schema().len(), 4);
        assert_eq!(reader.read_block(0, &[0, 1, 2, 3]).unwrap(), blocks[0]);
        assert_eq!(reader.read_block(1, &[0, 1, 2, 3]).unwrap(), blocks[1]);

        let report = reader.verify().unwrap();
        assert_eq!(report.chunks, 8);
        assert_eq!(report.rows, 6);
    }

    let _ = fs::remove_file(&path);
}

#[test]
fn empty_segment_is_readable() {
    let path = temp_path("empty");
    let writer = SegmentWriter::create(&path, &schema(), 1024).unwrap();
    let stats = writer.finish().unwrap();
    assert_eq!(stats.rows, 0);
    assert_eq!(stats.blocks, 0);

    {
        let reader = SegmentReader::open(&path).unwrap();
        assert_eq!(reader.rows(), 0);
        assert_eq!(reader.blocks(), 0);
        let report = reader.scan(None, None).unwrap();
        assert_eq!(report.rows_matched, 0);
        assert_eq!(reader.verify().unwrap().chunks, 0);
    }

    let _ = fs::remove_file(&path);
}

#[test]
fn zone_maps_prune_blocks_and_sums_are_exact() {
    let path = temp_path("zones");
    let mut writer = SegmentWriter::create(&path, &schema(), 10).unwrap();
    for start in [1i64, 11, 21, 31] {
        let ids: Vec<i64> = (start..start + 10).collect();
        writer.write_block(&rows(&ids)).unwrap();
    }
    writer.finish().unwrap();

    {
        let reader = SegmentReader::open(&path).unwrap();
        let filter = Filter::Int {
            column: 0,
            op: CmpOp::Gt,
            value: 35,
        };
        let report = reader.scan(Some(&filter), None).unwrap();
        assert_eq!(report.rows_total, 40);
        assert_eq!(report.rows_matched, 5);
        assert_eq!(report.blocks_pruned, 3);
        assert_eq!(report.blocks_scanned, 1);

        let total = reader.scan(None, Some(0)).unwrap();
        assert_eq!(total.rows_matched, 40);
        assert_eq!(total.sum, Some(820.0));

        let rejected = reader.scan(
            Some(&Filter::Float {
                column: 0,
                op: CmpOp::Gt,
                value: 1.0,
            }),
            None,
        );
        assert!(matches!(rejected, Err(Error::Usage(_))));
    }

    let _ = fs::remove_file(&path);
}

#[test]
fn corrupted_payload_is_detected() {
    let path = temp_path("corrupt");
    let mut writer = SegmentWriter::create(&path, &schema(), 16).unwrap();
    writer
        .write_block(&rows(&[1, 2, 3, 4, 5, 6, 7, 8]))
        .unwrap();
    writer.finish().unwrap();

    let offset = format::HEADER_LEN + format::PAGE_HEADER_LEN + 3;
    {
        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        let mut byte = [0u8; 1];
        file.read_exact(&mut byte).unwrap();
        byte[0] ^= 0xFF;
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&byte).unwrap();
    }

    let reader = SegmentReader::open(&path).unwrap();
    match reader.verify() {
        Err(Error::Corrupt(_)) => {}
        other => panic!("expected a checksum failure, got {other:?}"),
    }

    let _ = fs::remove_file(&path);
}

#[test]
fn generator_is_reproducible() {
    let mut first = Generator::new(9);
    let mut second = Generator::new(9);
    assert_eq!(first.block(64), second.block(64));

    let mut different = Generator::new(10);
    assert_ne!(first.block(64), different.block(64));
}

#[test]
fn writer_rejects_mismatched_blocks() {
    let path = temp_path("rejects");
    let mut writer = SegmentWriter::create(&path, &schema(), 8).unwrap();

    let short = vec![
        Column::Int64(vec![1, 2]),
        Column::Utf8(vec!["row-001".to_string(), "row-002".to_string()]),
        Column::Float64(vec![1.0, 2.0]),
    ];
    assert!(matches!(writer.write_block(&short), Err(Error::Usage(_))));

    let wrong_type = vec![
        Column::Int64(vec![1]),
        Column::Utf8(vec!["row-001".to_string()]),
        Column::Float64(vec![1.0]),
        Column::Int64(vec![1]),
    ];
    assert!(matches!(
        writer.write_block(&wrong_type),
        Err(Error::Usage(_))
    ));

    let oversized = rows(&(0..9).collect::<Vec<i64>>());
    assert!(matches!(
        writer.write_block(&oversized),
        Err(Error::Usage(_))
    ));

    writer.finish().unwrap();
    let _ = fs::remove_file(&path);
}
