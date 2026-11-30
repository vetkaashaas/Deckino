//! One module per page: the old view model and its React page together. Each exposes
//! `pub fn entry(services, window, cx) -> PageEntry`.

use std::sync::Arc;

use deckino_core::services::Services;
use gpui_kit::*;

use crate::shell::PageEntry;

mod annotator;
mod card_identification;
pub(crate) mod dataset_sync;
mod extraction_training;
mod model_benchmarks;
mod model_sync;
mod photo_library;
mod runner;
mod set_annotation;
mod set_training;
mod sync;

/// The sidebar's order (grouped in shell.rs).
pub fn build(services: Arc<Services>, window: &mut Window, cx: &mut App) -> Vec<PageEntry> {
    vec![
        sync::entry(services.clone(), window, cx),
        dataset_sync::entry(services.clone(), window, cx),
        model_sync::entry(services.clone(), window, cx),
        model_benchmarks::entry(services.clone(), window, cx),
        annotator::entry(services.clone(), window, cx),
        card_identification::entry(services.clone(), window, cx),
        set_annotation::entry(services.clone(), window, cx),
        photo_library::entry(services.clone(), window, cx),
        extraction_training::entry(services.clone(), window, cx),
        runner::entry(services.clone(), window, cx),
        set_training::entry(services, window, cx),
    ]
}
