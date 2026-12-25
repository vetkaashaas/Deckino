//! Summary from the same Python catalogue and camera split that train-set uses.
use serde::Deserialize;

#[derive(Deserialize)]
pub struct SetDashboard {
    pub changes: DatasetChanges,
    pub training: usize,
    pub labelled: usize,
    pub validation: usize,
    pub calibration: usize,
    pub benchmark: usize,
    pub excluded: usize,
    pub pending: usize,
    pub proxy: usize,
    pub unreadable: usize,
    pub missing: usize,
    pub cards: usize,
    pub sets: usize,
    pub printings: usize,
    pub artworks: usize,
    pub multi_cards: usize,
    pub promos: usize,
    pub difficulty: Difficulty,
    pub coverage: Vec<SetCoverage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Comparison {
    First,
    Unchanged,
    Estimate,
    Snapshot,
    Unavailable,
}

#[derive(Deserialize)]
pub struct DatasetChanges {
    pub mode: Comparison,
    pub version: Option<String>,
    pub date: Option<String>,
    pub recipe: Option<String>,
    pub previous: Option<usize>,
    pub reviewed_since: Option<usize>,
    pub added: Option<usize>,
    pub removed: Option<usize>,
    pub corrected: Option<usize>,
    pub entered: Option<usize>,
    pub left: Option<usize>,
    pub new_sets: Option<usize>,
    pub new_printings: Option<usize>,
    pub error: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Difficulty {
    pub unknown: usize,
    pub single: usize,
    pub same: usize,
    pub few: usize,
    pub many: usize,
    pub ten: usize,
}

#[derive(Deserialize)]
pub struct SetCoverage {
    pub code: String,
    pub name: String,
    pub photos: usize,
    pub represented: usize,
    pub available: usize,
}
