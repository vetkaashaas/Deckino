//! Read the local training split only. A timestamp comparison cannot distinguish
//! a newly imported annotation from one edited or downloaded again.
use super::*;
use chrono::{DateTime, NaiveDateTime, Utc};
use deckino_core::{camera_annotation::CardIdentityStatus, n0};

pub struct Summary {
    pub source: String,
    pub changes: String,
    explanation: String,
}

impl Default for Summary {
    fn default() -> Self {
        Self {
            source: "Reading local library…".into(),
            changes: "Checking training photos…".into(),
            explanation: String::new(),
        }
    }
}

impl Summary {
    pub fn failed(message: String) -> Self {
        Self { source: "Library unavailable".into(), changes: "Changes unavailable".into(), explanation: message }
    }

    pub fn details(&self) -> Div {
        v_flex()
            .child(heading(self.source.clone(), 17.))
            .child(ui::muted(self.changes.clone()))
            .child(ui::muted(self.explanation.clone()))
    }
}

pub fn inspect(services: &Services, model: Model) -> anyhow::Result<Summary> {
    let finder = matches!(model, Model::Finder);
    let exporter = &services.training_result_exporter;
    let version = if finder {
        exporter.read_current_extraction_pointer().map(|p| p.model_version)
    } else {
        exporter.read_current_artwork_pointer().map(|p| p.model_version)
    };
    let since = version
        .as_deref()
        .and_then(|id| id.rsplit_once("-run-")?.1.get(..15))
        .and_then(|s| NaiveDateTime::parse_from_str(s, "%Y%m%dT%H%M%S").ok())
        .map(|d| d.and_utc());
    let store = &services.camera_annotation_store;
    let (photos, skipped) = store.scan_queue(|path, marked| {
        if !marked {
            return None;
        }
        if finder {
            return Some((None, false));
        }
        let identity = store.try_load_identity(path)?;
        match identity.status.as_str() {
            CardIdentityStatus::CONFIRMED => Some((identity.reviewed_utc, false)),
            CardIdentityStatus::CORRECTED => Some((identity.reviewed_utc, true)),
            _ => None,
        }
    })?;
    let mut cards = 0usize;
    let mut empty = 0usize;
    let mut changed = 0usize;
    let mut corrected = 0usize;
    for entry in photos {
        if !entry.photo.is_annotated {
            continue;
        }
        if entry.corners.is_some() {
            cards += 1;
        } else if finder
            && store.try_load(&entry.photo.annotation_path).is_some_and(|a| !a.card_cut_off && !a.card_present)
        {
            empty += 1;
        } else {
            continue;
        }
        if let Some(start) = since {
            let stamp = if finder {
                std::fs::metadata(&entry.photo.annotation_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .map(DateTime::<Utc>::from)
            } else {
                entry.label.0
            };
            if stamp.is_some_and(|t| t > start) {
                changed += 1;
                corrected += usize::from(entry.label.1);
            }
        }
    }
    let (source, changes, description) = if finder {
        (format!("{} marked cards · {} no-card photos",n0(cards),n0(empty)),
        format!("{} labels added or updated",n0(changed)),
        "Based on local corner-label file times. Syncing older labels can also update those times. Cut-off cards are excluded.".to_string())
    } else {
        let images: i64 = services.database.open()?.query_row(
            "SELECT COUNT(*) FROM card_images i JOIN cards c USING(scryfall_id)
             WHERE c.is_paper=1 AND c.oracle_id IS NOT NULL AND i.status='downloaded'",
            [],
            |row| row.get(0),
        )?;
        (format!("{} paper images · {} labelled photos",n0(images),n0(cards)),
        format!("{} matches reviewed · {} corrected",n0(changed),n0(corrected)),
        "Includes confirmed and corrected card matches with marked corners. Changes use the latest review time on each photo.".to_string())
    };
    let baseline = version
        .as_deref()
        .filter(|_| since.is_some())
        .map(|v| format!("Since the current model started on {}.", ui::run_time(v)));
    Ok(Summary {
        source,
        changes: if baseline.is_some() { changes } else { "No dated current model to compare".into() },
        explanation: format!(
            "{} {description} Unreadable photos skipped: {}.",
            baseline.unwrap_or_default(),
            n0(skipped)
        ),
    })
}
