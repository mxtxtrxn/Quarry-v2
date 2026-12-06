//! Deterministic dataset generator.
//!
//! The generator exists so examples and benchmarks can be reproduced from a
//! seed. Every string is a reserved or obviously synthetic value; no real
//! names, addresses or domains are involved.

use crate::codec::{Column, DataType};
use crate::format::ColumnDef;

pub fn schema() -> Vec<ColumnDef> {
    vec![
        ColumnDef::new("id", DataType::Int64),
        ColumnDef::new("tenant", DataType::Utf8),
        ColumnDef::new("email", DataType::Utf8),
        ColumnDef::new("amount", DataType::Float64),
        ColumnDef::new("active", DataType::Bool),
        ColumnDef::new("region", DataType::Utf8),
    ]
}

/// SplitMix64, used only to make generated data reproducible.
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        SplitMix64 { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            0
        } else {
            self.next_u64() % bound
        }
    }

    pub fn next_bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }
}

/// Produces blocks of rows with a stable shape.
pub struct Generator {
    rng: SplitMix64,
    next_id: i64,
}

impl Generator {
    pub fn new(seed: u64) -> Self {
        Generator {
            rng: SplitMix64::new(seed),
            next_id: 1,
        }
    }

    pub fn block(&mut self, rows: usize) -> Vec<Column> {
        let mut id = Vec::with_capacity(rows);
        let mut tenant = Vec::with_capacity(rows);
        let mut email = Vec::with_capacity(rows);
        let mut amount = Vec::with_capacity(rows);
        let mut active = Vec::with_capacity(rows);
        let mut region = Vec::with_capacity(rows);

        for _ in 0..rows {
            let current = self.next_id;
            self.next_id += 1;

            id.push(current);
            tenant.push(format!("tenant-{:04}", self.rng.below(64)));
            email.push(format!("user-{current:07}@example.com"));
            amount.push(self.rng.below(1_000_000) as f64 / 100.0);
            active.push(self.rng.next_bool());
            region.push(format!(
                "region-{}",
                (b'a' + self.rng.below(8) as u8) as char
            ));
        }

        vec![
            Column::Int64(id),
            Column::Utf8(tenant),
            Column::Utf8(email),
            Column::Float64(amount),
            Column::Bool(active),
            Column::Utf8(region),
        ]
    }
}
