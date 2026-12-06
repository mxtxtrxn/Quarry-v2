use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use quarry::gen;
use quarry::{CmpOp, DataType, Error, Filter, Result, SegmentReader, SegmentStats, SegmentWriter};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(error) = run(&args) {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> Result<()> {
    let Some(command) = args.first() else {
        print_help();
        return Ok(());
    };
    let opts = Opts::parse(&args[1..])?;
    match command.as_str() {
        "write" => write_segment(&opts),
        "stats" => show_stats(&opts),
        "scan" => scan_segment(&opts),
        "verify" => verify_segment(&opts),
        "bench" => benchmark(&opts),
        "help" | "-h" | "--help" => {
            print_help();
            Ok(())
        }
        other => Err(Error::Usage(format!("unknown command '{other}'"))),
    }
}

fn print_help() {
    println!("quarry 0.1.0 - columnar segment format and scan tool");
    println!();
    println!("Usage:");
    println!("  quarry write  --path FILE --rows N [--seed N] [--block N]");
    println!("  quarry stats  --path FILE");
    println!("  quarry scan   --path FILE [--where \"<column> <op> <value>\"] [--sum COLUMN]");
    println!("  quarry verify --path FILE");
    println!("  quarry bench  [--rows N] [--repeat N] [--seed N] [--block N]");
    println!();
    println!("The example dataset is generated locally from a seed.");
}

struct Opts {
    values: HashMap<String, String>,
}

impl Opts {
    fn parse(args: &[String]) -> Result<Self> {
        let mut values = HashMap::new();
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            let key = arg
                .strip_prefix("--")
                .ok_or_else(|| Error::Usage(format!("unexpected argument '{arg}'")))?;
            if key.is_empty() {
                return Err(Error::Usage("empty option name".to_string()));
            }
            match args.get(index + 1) {
                Some(value) if !value.starts_with("--") => {
                    values.insert(key.to_string(), value.clone());
                    index += 2;
                }
                _ => {
                    values.insert(key.to_string(), "true".to_string());
                    index += 1;
                }
            }
        }
        Ok(Opts { values })
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    fn required(&self, key: &str) -> Result<&str> {
        self.get(key)
            .ok_or_else(|| Error::Usage(format!("--{key} is required")))
    }

    fn number(&self, key: &str) -> Result<Option<u64>> {
        match self.get(key) {
            None => Ok(None),
            Some(text) => text
                .parse::<u64>()
                .map(Some)
                .map_err(|_| Error::Usage(format!("--{key} expects a non-negative integer"))),
        }
    }

    fn number_or(&self, key: &str, default: u64) -> Result<u64> {
        Ok(self.number(key)?.unwrap_or(default))
    }
}

fn write_segment(opts: &Opts) -> Result<()> {
    let path = opts.required("path")?;
    let rows = opts
        .number("rows")?
        .ok_or_else(|| Error::Usage("--rows is required".to_string()))?;
    let seed = opts.number_or("seed", 1)?;
    let block = check_block(opts.number_or("block", 65_536)?)?;

    let schema = gen::schema();
    let started = Instant::now();
    let mut writer = SegmentWriter::create(path, &schema, block)?;
    let mut generator = gen::Generator::new(seed);
    let mut remaining = rows;
    while remaining > 0 {
        let take = remaining.min(block as u64) as usize;
        writer.write_block(&generator.block(take))?;
        remaining -= take as u64;
    }
    let stats = writer.finish()?;
    let elapsed = started.elapsed().as_secs_f64();

    print_stats(&stats);
    println!();
    println!(
        "written in {:.3}s ({:.1} MiB/s)",
        elapsed,
        mib(stats.file_bytes) / elapsed.max(1e-9)
    );
    Ok(())
}

fn show_stats(opts: &Opts) -> Result<()> {
    let path = opts.required("path")?;
    let reader = SegmentReader::open(path)?;
    print_stats(&reader.stats());
    Ok(())
}

fn scan_segment(opts: &Opts) -> Result<()> {
    let path = opts.required("path")?;
    let reader = SegmentReader::open(path)?;

    let filter = match opts.get("where") {
        Some(text) => Some(parse_filter(&reader, text)?),
        None => None,
    };
    let sum_column = match opts.get("sum") {
        Some(name) => Some(column_index(&reader, name)?),
        None => None,
    };

    let started = Instant::now();
    let report = reader.scan(filter.as_ref(), sum_column)?;
    let elapsed = started.elapsed().as_secs_f64();

    println!("rows total    {}", report.rows_total);
    println!("rows matched  {}", report.rows_matched);
    if let Some(sum) = report.sum {
        println!("sum           {sum:.4}");
    }
    println!(
        "blocks        {} scanned, {} pruned",
        report.blocks_scanned, report.blocks_pruned
    );
    println!("bytes read    {}", bytes(report.bytes_read));
    println!("time          {elapsed:.3}s");
    Ok(())
}

fn verify_segment(opts: &Opts) -> Result<()> {
    let path = opts.required("path")?;
    let reader = SegmentReader::open(path)?;
    let started = Instant::now();
    let report = reader.verify()?;
    println!(
        "verified      {} chunks, {} rows",
        report.chunks, report.rows
    );
    println!("time          {:.3}s", started.elapsed().as_secs_f64());
    Ok(())
}

fn benchmark(opts: &Opts) -> Result<()> {
    let rows = opts.number_or("rows", 1_000_000)?;
    let repeat = opts.number_or("repeat", 3)?.max(1);
    let seed = opts.number_or("seed", 7)?;
    let block = check_block(opts.number_or("block", 65_536)?)?;

    let path = std::env::temp_dir().join(format!("quarry-bench-{}.qry", std::process::id()));
    let result = benchmark_inner(&path, rows, repeat, seed, block);
    let _ = std::fs::remove_file(&path);
    result
}

fn benchmark_inner(path: &Path, rows: u64, repeat: u64, seed: u64, block: u32) -> Result<()> {
    let schema = gen::schema();
    println!("rows          {rows}");
    println!("block         {block}");
    println!("repetitions   {repeat}");
    println!();

    let started = Instant::now();
    let mut writer = SegmentWriter::create(path, &schema, block)?;
    let mut generator = gen::Generator::new(seed);
    let mut remaining = rows;
    while remaining > 0 {
        let take = remaining.min(block as u64) as usize;
        writer.write_block(&generator.block(take))?;
        remaining -= take as u64;
    }
    let stats = writer.finish()?;
    let write_seconds = started.elapsed().as_secs_f64();
    println!(
        "write         {:.3}s   {}   {:.1} MiB/s",
        write_seconds,
        bytes(stats.file_bytes),
        mib(stats.file_bytes) / write_seconds.max(1e-9)
    );

    let reader = SegmentReader::open(path)?;
    let id_column = column_index(&reader, "id")?;
    let amount_column = column_index(&reader, "amount")?;
    let filter = Filter::Float {
        column: amount_column,
        op: CmpOp::Ge,
        value: 5_000.0,
    };

    let mut metadata_seconds = 0.0;
    let mut sum_seconds = 0.0;
    let mut filter_seconds = 0.0;
    let mut matched = 0u64;
    let mut total = 0.0f64;

    for _ in 0..repeat {
        let clock = Instant::now();
        let _ = reader.scan(None, None)?;
        metadata_seconds += clock.elapsed().as_secs_f64();

        let clock = Instant::now();
        let _ = reader.scan(None, Some(id_column))?;
        sum_seconds += clock.elapsed().as_secs_f64();

        let clock = Instant::now();
        let report = reader.scan(Some(&filter), Some(amount_column))?;
        filter_seconds += clock.elapsed().as_secs_f64();
        matched = report.rows_matched;
        total = report.sum.unwrap_or(0.0);
    }

    let per_run = repeat as f64;
    println!(
        "count         {:.3}s   {:.1} M rows/s",
        metadata_seconds / per_run,
        rows as f64 / 1e6 / (metadata_seconds / per_run).max(1e-9)
    );
    println!(
        "sum(id)       {:.3}s   {:.1} M rows/s",
        sum_seconds / per_run,
        rows as f64 / 1e6 / (sum_seconds / per_run).max(1e-9)
    );
    println!(
        "filter+sum    {:.3}s   {:.1} M rows/s   {matched} rows matched, sum {total:.2}",
        filter_seconds / per_run,
        rows as f64 / 1e6 / (filter_seconds / per_run).max(1e-9)
    );

    let clock = Instant::now();
    let verified = reader.verify()?;
    println!(
        "verify        {:.3}s   {} chunks",
        clock.elapsed().as_secs_f64(),
        verified.chunks
    );
    Ok(())
}

fn check_block(block: u64) -> Result<u32> {
    if block == 0 || block > u32::MAX as u64 {
        return Err(Error::Usage(
            "--block must be between 1 and 4294967295".to_string(),
        ));
    }
    Ok(block as u32)
}

fn column_index(reader: &SegmentReader, name: &str) -> Result<usize> {
    reader
        .schema()
        .iter()
        .position(|column| column.name == name)
        .ok_or_else(|| Error::Usage(format!("unknown column '{name}'")))
}

fn parse_filter(reader: &SegmentReader, text: &str) -> Result<Filter> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() != 3 {
        return Err(Error::Usage(
            "--where expects '<column> <operator> <value>'".to_string(),
        ));
    }
    let column = column_index(reader, parts[0])?;
    let op = CmpOp::parse(parts[1])
        .ok_or_else(|| Error::Usage(format!("unknown operator '{}'", parts[1])))?;
    match reader.schema()[column].dtype {
        DataType::Int64 => {
            let value = parts[2]
                .parse::<i64>()
                .map_err(|_| Error::Usage(format!("'{}' is not a valid int64", parts[2])))?;
            Ok(Filter::Int { column, op, value })
        }
        DataType::Float64 => {
            let value = parts[2]
                .parse::<f64>()
                .map_err(|_| Error::Usage(format!("'{}' is not a valid float64", parts[2])))?;
            Ok(Filter::Float { column, op, value })
        }
        other => Err(Error::Usage(format!(
            "column '{}' has type {} and cannot be filtered",
            reader.schema()[column].name,
            other.name()
        ))),
    }
}

fn print_stats(stats: &SegmentStats) {
    println!("rows          {}", stats.rows);
    println!("blocks        {}", stats.blocks);
    println!("file          {}", bytes(stats.file_bytes));
    println!();
    println!(
        "{:<12} {:<8} {:>8} {:>12} {:>12} {:>8}",
        "column", "type", "chunks", "encoded", "raw", "saved"
    );
    for column in &stats.columns {
        let saved = if column.raw_bytes == 0 {
            0.0
        } else {
            100.0 * (1.0 - column.encoded_bytes as f64 / column.raw_bytes as f64)
        };
        println!(
            "{:<12} {:<8} {:>8} {:>12} {:>12} {:>7.1}%",
            column.name,
            column.dtype.name(),
            column.chunks,
            bytes(column.encoded_bytes),
            bytes(column.raw_bytes),
            saved
        );
    }
    let encoded = stats.encoded_bytes();
    let raw = stats.raw_bytes();
    if raw > 0 {
        println!();
        println!(
            "column data   {} -> {} ({:.1}% smaller)",
            bytes(raw),
            bytes(encoded),
            100.0 * (1.0 - encoded as f64 / raw as f64)
        );
    }
}

fn bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

fn mib(value: u64) -> f64 {
    value as f64 / (1024.0 * 1024.0)
}
