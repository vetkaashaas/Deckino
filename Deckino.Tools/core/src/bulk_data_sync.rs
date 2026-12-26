use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use flate2::read::MultiGzDecoder;
use reqwest::{StatusCode, Url};
use rusqlite::{OptionalExtension, Transaction, named_params};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::db::Database;
use crate::error::check;
use crate::scryfall::{
    ScryfallBulkDataEntryDto, ScryfallCardDto, ScryfallClient, ScryfallOracleCardDto, ensure_success_status_code,
    read_body, read_chunk,
};
use crate::sync_options::SyncOptions;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BulkSyncPhase {
    Checking,
    Downloading,
    Importing,
}

#[derive(Clone, Debug)]
pub struct BulkSyncStatus {
    pub stage: String,
    pub processed: i64,
    pub total: Option<i64>,
    pub phase: BulkSyncPhase,
}

impl BulkSyncStatus {
    fn new(stage: impl Into<String>, processed: i64, total: Option<i64>, phase: BulkSyncPhase) -> Self {
        Self { stage: stage.into(), processed, total, phase }
    }
}

/// A preview owns the staged download. A subsequent sync can import the same version directly.
pub struct PrintingPreview {
    path: PathBuf,
    version: String,
    pub by_set: Vec<(String, usize)>,
    pub cards: usize,
    pub printings: usize,
}

impl PrintingPreview {
    pub fn matches(&self, file: &BulkFreshness) -> bool {
        file.remote_updated_at == self.version && !file.up_to_date()
    }
}

impl Drop for PrintingPreview {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// One Scryfall bulk file as Scryfall last published it and as this computer last imported it.
#[derive(Clone, Debug)]
pub struct BulkFreshness {
    pub r#type: String,
    pub remote_updated_at: String,
    pub local_updated_at: Option<String>,
    pub synced_at: Option<String>,
}

impl BulkFreshness {
    pub fn up_to_date(&self) -> bool {
        self.local_updated_at.as_deref() == Some(self.remote_updated_at.as_str())
    }
}

#[derive(Clone, Debug)]
pub struct BulkSyncResult {
    pub cards_imported: i32,
    pub sets_upserted: i32,
    pub no_art_count: i32,
    pub oracle_cards_imported: i32,
    /// Paper printings added for artwork Scryfall's file lists under an online-only printing.
    pub paper_printings_added: i32,
    pub skipped_up_to_date: Vec<String>,
}

/// What the printing catalogue holds after `sync_printings`. `printings_imported` is None when Scryfall's
/// default_cards file hadn't changed since the last import.
#[derive(Clone, Debug)]
pub struct PrintingSyncResult {
    pub printings_imported: Option<i32>,
    /// Artworks on more than one paper printing: the ones the set identifier tells apart.
    pub shared_artworks: i64,
    pub printing_images: i64,
}

struct CardRow {
    id: String,
    oracle_id: Option<String>,
    illustration_id: Option<String>,
    is_paper: bool,
    name: String,
    set: String,
    collector: String,
    layout: Option<String>,
    released: Option<String>,
}

struct ImageRow {
    image_id: String,
    scryfall_id: String,
    face_index: i32,
    image_uri: String,
    illustration_id: Option<String>,
}

/// Scryfall's official set symbols, `<data root>/set-icons/<set code>.svg`.
pub const SET_ICONS_FOLDER: &str = "set-icons";

/// Per set: its name, release date and how many printings the file listed.
type SetCounts = HashMap<String, (String, Option<String>, i64)>;

pub struct BulkDataSyncService {
    database: Database,
    client: Arc<ScryfallClient>,
    options: SyncOptions,
}

impl BulkDataSyncService {
    pub fn new(database: Database, client: Arc<ScryfallClient>, options: SyncOptions) -> Self {
        Self { database, client, options }
    }

    pub async fn sync_all(
        &self,
        progress: &(dyn Fn(BulkSyncStatus) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<BulkSyncResult> {
        std::fs::create_dir_all(self.options.bulk_directory())?;

        progress(BulkSyncStatus::new("checking Scryfall", 0, None, BulkSyncPhase::Checking));
        let entries = self.get_bulk_entries(cancel).await?;
        let mut skipped = Vec::new();
        let mut cards_imported = 0;
        let mut sets_upserted = 0;
        let mut no_art = 0;
        let mut oracle_imported = 0;
        let card_image_catalog_empty = self.is_card_image_catalog_empty()?;
        let mut artwork_imported = false;

        // Import oracle rows first so printing rows can safely reference them.
        let oracle_cards = entries.iter().find(|e| e.r#type == "oracle_cards");
        if let Some(oracle_cards) = oracle_cards
            && !self.is_up_to_date("oracle_cards", &oracle_cards.updated_at)?
        {
            progress(BulkSyncStatus::new(
                format!("downloading {}", oracle_cards.r#type),
                0,
                None,
                BulkSyncPhase::Downloading,
            ));
            let file = self.download_to_file(oracle_cards, "oracle_cards", progress, cancel).await?;
            progress(BulkSyncStatus::new("importing oracle cards", 0, None, BulkSyncPhase::Importing));
            oracle_imported = run_blocking(|| self.import_oracle_cards(&file, progress, cancel))?;
            std::fs::remove_file(&file)?;
            self.mark_synced("oracle_cards", &oracle_cards.updated_at)?;
        } else if let Some(oracle_cards) = oracle_cards {
            skipped.push(oracle_cards.r#type.clone());
        }

        let unique_artwork = entries.iter().find(|e| e.r#type == "unique_artwork");
        if let Some(unique_artwork) = unique_artwork
            && (card_image_catalog_empty || !self.is_up_to_date("unique_artwork", &unique_artwork.updated_at)?)
        {
            progress(BulkSyncStatus::new(
                format!("downloading {}", unique_artwork.r#type),
                0,
                None,
                BulkSyncPhase::Downloading,
            ));
            let file = self.download_to_file(unique_artwork, "unique_artwork", progress, cancel).await?;
            progress(BulkSyncStatus::new("importing cards", 0, None, BulkSyncPhase::Importing));
            (cards_imported, sets_upserted, no_art) =
                run_blocking(|| self.import_unique_artwork(&file, progress, cancel))?;
            std::fs::remove_file(&file)?;
            self.mark_synced("unique_artwork", &unique_artwork.updated_at)?;
            artwork_imported = true;
        } else if let Some(unique_artwork) = unique_artwork {
            skipped.push(unique_artwork.r#type.clone());
        }

        // Only after unique_artwork was imported: its online-only printings are what the searches look for, and
        // they take minutes (Scryfall allows two searches a second).
        let paper_printings_added =
            if artwork_imported { self.add_paper_printings_of_online_art(progress, cancel).await? } else { 0 };

        Ok(BulkSyncResult {
            cards_imported,
            sets_upserted,
            no_art_count: no_art,
            oracle_cards_imported: oracle_imported,
            paper_printings_added,
            skipped_up_to_date: skipped,
        })
    }

    /// Explicitly requested by the user. The metadata endpoint alone has no per-set changes.
    pub async fn preview_printings(
        &self,
        progress: &(dyn Fn(BulkSyncStatus) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<PrintingPreview> {
        let entry = self
            .get_bulk_entries(cancel)
            .await?
            .into_iter()
            .find(|f| f.r#type == "default_cards")
            .ok_or_else(|| anyhow!("Missing Scryfall printings file."))?;
        std::fs::create_dir_all(self.options.bulk_directory())?;
        let name = format!("preview-{}", uuid::Uuid::new_v4());
        let mut preview = PrintingPreview {
            path: self.options.bulk_directory().join(format!("{name}.download")),
            version: entry.updated_at.clone(),
            by_set: Vec::new(),
            cards: 0,
            printings: 0,
        };
        self.download_to_file(&entry, &name, progress, cancel).await?;
        progress(BulkSyncStatus::new("Comparing paper printings", 0, None, BulkSyncPhase::Importing));
        run_blocking(|| {
            let connection = self.database.open()?;
            let ids = |sql: &str| -> rusqlite::Result<HashSet<String>> {
                connection.prepare(sql)?.query_map([], |row| row.get(0))?.collect()
            };
            let known = ids("SELECT scryfall_id FROM cards")?;
            let mut oracles = ids("SELECT oracle_id FROM oracle_cards")?;
            let mut sets = HashMap::new();
            let reader = BufReader::new(MultiGzDecoder::new(std::fs::File::open(&preview.path)?));
            for line in reader.lines() {
                check(cancel)?;
                let line = line?;
                if line.trim().is_empty() {
                    continue;
                }
                let Some(card) = serde_json::from_str::<Option<ScryfallCardDto>>(&line)? else { continue };
                if card.set.is_empty() || !card.is_available_in_paper() || known.contains(&card.id) {
                    continue;
                }
                preview.printings += 1;
                if card_rows(&card).0.oracle_id.is_some_and(|id| oracles.insert(id)) {
                    preview.cards += 1;
                }
                let name = format!("{}  ·  {}", card.set.to_uppercase(), card.set_name.unwrap_or_default());
                *sets.entry(name).or_insert(0usize) += 1;
            }
            preview.by_set = sets.into_iter().collect();
            preview.by_set.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            Ok(preview)
        })
    }

    /// Every paper printing (Scryfall's default_cards) joins the catalogue, and the faces of each artwork printed more
    /// than once that card_images doesn't hold (it keeps one printing per artwork) queue in printing_images: the set
    /// identifier tells those printings apart. The file
    /// is several hundred MB and its images ~10 GB. Needs oracle_cards imported first (`sync_all`).
    pub async fn sync_printings(
        &self,
        progress: &(dyn Fn(BulkSyncStatus) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<PrintingSyncResult> {
        self.sync_previewed_printings(None, progress, cancel).await
    }

    pub async fn sync_previewed_printings(
        &self,
        preview: Option<PrintingPreview>,
        progress: &(dyn Fn(BulkSyncStatus) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<PrintingSyncResult> {
        std::fs::create_dir_all(self.options.bulk_directory())?;
        progress(BulkSyncStatus::new("checking Scryfall", 0, None, BulkSyncPhase::Checking));
        let entries = self.get_bulk_entries(cancel).await?;
        let entry = entries
            .iter()
            .find(|e| e.r#type == "default_cards")
            .ok_or_else(|| anyhow!("Scryfall's bulk data lists no default_cards file."))?;
        let mut printings_imported = None;
        if !self.is_up_to_date("default_cards", &entry.updated_at)? {
            let file =
                if let Some(staged) = preview.as_ref().filter(|p| p.version == entry.updated_at && p.path.is_file()) {
                    staged.path.clone()
                } else {
                    progress(BulkSyncStatus::new("downloading default_cards", 0, None, BulkSyncPhase::Downloading));
                    self.download_to_file(entry, "default_cards", progress, cancel).await?
                };
            progress(BulkSyncStatus::new("importing printings", 0, None, BulkSyncPhase::Importing));
            printings_imported = Some(run_blocking(|| self.import_default_cards(&file, progress, cancel))?);
            std::fs::remove_file(&file)?;
            self.mark_synced("default_cards", &entry.updated_at)?;
        }
        let connection = self.database.open()?;
        let (shared_artworks, printing_images) = connection.query_row(
            "SELECT COUNT(DISTINCT illustration_id), COUNT(*) FROM printing_images",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(PrintingSyncResult { printings_imported, shared_artworks, printing_images })
    }

    fn import_default_cards(
        &self,
        path: &Path,
        progress: &(dyn Fn(BulkSyncStatus) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<i32> {
        let batch_size = self.options.import_batch_size;
        let mut set_counts = SetCounts::new();
        let mut ensured_sets = HashSet::new();
        let mut batch = Vec::with_capacity(batch_size);
        let mut faces = Vec::new();
        let mut processed: i64 = 0;

        let mut connection = self.database.open()?;
        let transaction = connection.transaction()?;
        let known_oracles: HashSet<String> = transaction
            .prepare("SELECT oracle_id FROM oracle_cards")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;

        let reader = BufReader::new(MultiGzDecoder::new(std::fs::File::open(path)?));
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            check(cancel)?;
            let Some(dto) = serde_json::from_str::<Option<ScryfallCardDto>>(&line)? else { continue };
            let (mut row, images) = card_rows(&dto);
            // Digital-only printings stay out: the catalogue keeps only the ones unique_artwork lists.
            if dto.set.is_empty() || !row.is_paper {
                continue;
            }
            // A card newer than the last oracle import: named when Sync printings next imports a changed
            // default_cards after Scryfall Sync has the oracle.
            if row.oracle_id.as_ref().is_some_and(|id| !known_oracles.contains(id)) {
                row.oracle_id = None;
            }
            processed += 1;
            count_set(&mut set_counts, &dto);
            // Art Series cards stay out of the set identifier (they aren't playable printings of the artwork).
            if row.layout.as_deref() != Some("art_series") {
                faces.extend(images);
            }
            batch.push(row);
            if batch.len() >= batch_size {
                ensure_sets(&transaction, &batch, &mut ensured_sets, &set_counts)?;
                flush_cards(&transaction, &mut batch)?;
                progress(BulkSyncStatus::new("importing printings", processed, None, BulkSyncPhase::Importing));
            }
        }
        if !batch.is_empty() {
            ensure_sets(&transaction, &batch, &mut ensured_sets, &set_counts)?;
            flush_cards(&transaction, &mut batch)?;
        }

        // A face's artwork is shared when another paper printing shows the same illustration.
        let mut printings_by_art: HashMap<&str, HashSet<&str>> = HashMap::new();
        for face in &faces {
            if let Some(art) = &face.illustration_id {
                printings_by_art.entry(art).or_default().insert(&face.scryfall_id);
            }
        }
        let shared: HashSet<String> = printings_by_art
            .into_iter()
            .filter(|(_, printings)| printings.len() > 1)
            .map(|(art, _)| art.to_string())
            .collect();
        let in_card_images: HashSet<String> = transaction
            .prepare("SELECT image_id FROM card_images")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut kept: Vec<ImageRow> = faces
            .into_iter()
            .filter(|face| {
                face.illustration_id.as_ref().is_some_and(|art| shared.contains(art))
                    && !in_card_images.contains(&face.image_id)
            })
            .collect();
        let kept_ids: HashSet<&str> = kept.iter().map(|face| face.image_id.as_str()).collect();
        let stale: Vec<String> = transaction
            .prepare("SELECT image_id FROM printing_images")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|id| !kept_ids.contains(id.as_str()))
            .collect();
        drop(kept_ids);
        delete_images(&transaction, "printing_images", &stale)?;
        flush_images(&transaction, "printing_images", &mut kept)?;
        transaction
            .execute("UPDATE sets SET card_count = (SELECT COUNT(*) FROM cards c WHERE c.set_code = sets.code)", [])?;
        transaction.commit()?;
        progress(BulkSyncStatus::new("printings imported", processed, None, BulkSyncPhase::Importing));
        Ok(processed as i32)
    }

    /// Scryfall's unique_artwork file lists each artwork once, under a printing it picks. When that printing is
    /// online-only (Vintage Masters, Magic Online promos), art later printed on paper (a Duel Deck reprint) looked
    /// digital-only: the printing picker hid it and artwork training never downloaded it. Scryfall's search finds
    /// the paper printings of those cards; each one showing such an artwork joins the catalogue with its images.
    /// "Has a paper face in card_images", not "has a paper card": Sync printings puts every paper printing in cards
    /// (their faces in printing_images), which would hide newly reprinted online art from artwork training.
    async fn add_paper_printings_of_online_art(
        &self,
        progress: &(dyn Fn(BulkSyncStatus) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<i32> {
        let (oracles, mut online_art) = {
            let connection = self.database.open()?;
            let rows = connection
                .prepare(
                    "SELECT d.oracle_id, d.illustration_id FROM cards d
                    WHERE d.is_paper = 0 AND d.oracle_id IS NOT NULL AND d.illustration_id IS NOT NULL
                      AND NOT EXISTS (SELECT 1 FROM card_images i JOIN cards p ON p.scryfall_id = i.scryfall_id
                                      WHERE p.is_paper = 1 AND i.illustration_id = d.illustration_id)",
                )?
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut oracles: Vec<String> = rows.iter().map(|row| row.0.clone()).collect();
            oracles.sort();
            oracles.dedup();
            (oracles, rows.into_iter().map(|row| row.1).collect::<HashSet<_>>())
        };
        #[derive(Deserialize)]
        struct SearchPage {
            data: Vec<ScryfallCardDto>,
            next_page: Option<String>,
        }
        // Twenty oracle ids keep each search well under Scryfall's query length limit.
        let mut found = Vec::new();
        for (index, chunk) in oracles.chunks(20).enumerate() {
            progress(BulkSyncStatus::new(
                "finding paper printings of online-only art",
                (index * 20) as i64,
                Some(oracles.len() as i64),
                BulkSyncPhase::Importing,
            ));
            let ids: Vec<String> = chunk.iter().map(|id| format!("oracleid:{id}")).collect();
            let query = format!("game:paper ({})", ids.join(" or "));
            let mut url = Url::parse_with_params(
                "https://api.scryfall.com/cards/search",
                &[("q", query.as_str()), ("unique", "art")],
            )?;
            loop {
                let response = self.search(&url, cancel).await?;
                // Search answers 404 when nothing matches: none of these cards was ever printed on paper.
                if response.status() == StatusCode::NOT_FOUND {
                    break;
                }
                let page: SearchPage =
                    serde_json::from_slice(&read_body(ensure_success_status_code(response)?, cancel).await?)?;
                for card in page.data {
                    let (row, images) = card_rows(&card);
                    if row.is_paper && row.illustration_id.as_ref().is_some_and(|art| online_art.remove(art)) {
                        found.push((card, row, images));
                    }
                }
                match page.next_page {
                    Some(next) => url = Url::parse(&next)?,
                    None => break,
                }
            }
        }
        if found.is_empty() {
            return Ok(0);
        }
        let added = found.len() as i32;
        run_blocking(|| -> Result<()> {
            let mut connection = self.database.open()?;
            let transaction = connection.transaction()?;
            let mut set_counts = SetCounts::new();
            for (card, _, _) in &found {
                let name = card.set_name.clone().unwrap_or_else(|| card.set.clone());
                set_counts.entry(card.set.clone()).or_insert((name, card.released_at.clone(), 0)).2 += 1;
            }
            let (mut batch, mut images): (Vec<CardRow>, Vec<ImageRow>) = (Vec::new(), Vec::new());
            for (_, row, card_images) in found {
                batch.push(row);
                images.extend(card_images);
            }
            ensure_sets(&transaction, &batch, &mut HashSet::new(), &set_counts)?;
            flush_cards(&transaction, &mut batch)?;
            // A face now in card_images leaves printing_images (it keeps the faces card_images doesn't hold).
            let moved: Vec<String> = images.iter().map(|image| image.image_id.clone()).collect();
            delete_images(&transaction, "printing_images", &moved)?;
            flush_images(&transaction, "card_images", &mut images)?;
            transaction.execute(
                "UPDATE sets SET card_count = (SELECT COUNT(*) FROM cards c WHERE c.set_code = sets.code)",
                [],
            )?;
            transaction.commit()?;
            Ok(())
        })?;
        Ok(added)
    }

    /// Scryfall's official symbol of every set, for Set Annotation to show under each printing. Only the missing
    /// ones download: a re-run asks Scryfall for its set list and nothing more. Returns (downloaded, failed); a
    /// symbol that fails is tried again on the next sync.
    pub async fn sync_set_icons(
        &self,
        progress: &(dyn Fn(BulkSyncStatus) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(usize, usize)> {
        use futures::StreamExt;
        #[derive(Deserialize)]
        struct SetList {
            data: Vec<SetDto>,
        }
        #[derive(Deserialize)]
        struct SetDto {
            code: String,
            icon_svg_uri: Option<String>,
        }
        let folder = self.options.data_root.join(SET_ICONS_FOLDER);
        std::fs::create_dir_all(&folder)?;
        progress(BulkSyncStatus::new("checking set symbols", 0, None, BulkSyncPhase::Checking));
        let url = Url::parse("https://api.scryfall.com/sets")?;
        let response = ensure_success_status_code(self.client.get(&url, cancel).await?)?;
        let sets: SetList = serde_json::from_slice(&read_body(response, cancel).await?)?;
        // Many sets share a symbol (promos, tokens): each SVG downloads once and is written for every set using it.
        let mut missing: HashMap<String, Vec<PathBuf>> = HashMap::new();
        for set in sets.data {
            let path = folder.join(format!("{}.svg", Self::sanitize_file_name(&set.code.to_lowercase())));
            if let Some(uri) = set.icon_svg_uri
                && !path.exists()
            {
                missing.entry(uri).or_default().push(path);
            }
        }
        let total = missing.len();
        let (mut done, mut downloaded, mut failed) = (0, 0, 0);
        let mut downloads = futures::stream::iter(missing)
            .map(|(uri, paths)| async move {
                let bytes = async {
                    let response = ensure_success_status_code(self.client.get(&Url::parse(&uri)?, cancel).await?)?;
                    read_body(response, cancel).await
                }
                .await;
                (paths, bytes)
            })
            .buffer_unordered(16);
        while let Some((paths, bytes)) = downloads.next().await {
            check(cancel)?;
            done += 1;
            progress(BulkSyncStatus::new(
                "downloading set symbols",
                done as i64,
                Some(total as i64),
                BulkSyncPhase::Downloading,
            ));
            let Ok(bytes) = bytes else {
                failed += paths.len();
                continue;
            };
            for path in paths {
                std::fs::write(&path, &bytes)?;
                downloaded += 1;
            }
        }
        Ok((downloaded, failed))
    }

    /// Scryfall allows its search two requests a second, a fifth of the rest of its API: each search waits its turn,
    /// and a 429 (too many requests) waits longer and tries again.
    async fn search(&self, url: &Url, cancel: &CancellationToken) -> Result<reqwest::Response> {
        let mut attempt = 0;
        loop {
            let wait = if attempt == 0 { 600 } else { 5_000 * attempt };
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_millis(wait)) => {}
                _ = cancel.cancelled() => return Err(crate::error::Cancelled.into()),
            }
            let response = self.client.get(url, cancel).await?;
            if response.status() != StatusCode::TOO_MANY_REQUESTS || attempt == 3 {
                return Ok(response);
            }
            attempt += 1;
        }
    }

    /// Path.GetInvalidFileNameChars (Windows) replaced with '_'.
    pub fn sanitize_file_name(value: &str) -> String {
        value
            .chars()
            .map(|ch| if crate::camera_dataset_sync_service::is_invalid_file_name_char(ch) { '_' } else { ch })
            .collect()
    }

    async fn get_bulk_entries(&self, cancel: &CancellationToken) -> Result<Vec<ScryfallBulkDataEntryDto>> {
        #[derive(Deserialize)]
        struct BulkList {
            data: Vec<ScryfallBulkDataEntryDto>,
        }
        let url = Url::parse("https://api.scryfall.com/bulk-data")?;
        let response = ensure_success_status_code(self.client.get(&url, cancel).await?)?;
        let body = read_body(response, cancel).await?;
        Ok(serde_json::from_slice::<BulkList>(&body)?.data)
    }

    fn is_up_to_date(&self, bulk_type: &str, remote_updated_at: &str) -> Result<bool> {
        let connection = self.database.open()?;
        let stored: Option<String> = connection
            .query_row(
                "SELECT updated_at FROM sync_state WHERE bulk_type = $type",
                named_params! {"$type": bulk_type},
                |row| row.get(0),
            )
            .optional()?;
        Ok(stored.as_deref() == Some(remote_updated_at))
    }

    fn is_card_image_catalog_empty(&self) -> Result<bool> {
        let connection = self.database.open()?;
        let count: i64 = connection.query_row("SELECT COUNT(*) FROM card_images", [], |row| row.get(0))?;
        Ok(count == 0)
    }

    /// Compares Scryfall's published bulk files with the last import, without downloading anything.
    pub async fn check_freshness(&self, cancel: &CancellationToken) -> Result<Vec<BulkFreshness>> {
        let entries = self.get_bulk_entries(cancel).await?;
        let connection = self.database.open()?;
        let mut statement = connection
            .prepare("SELECT bulk_type AS Type, updated_at AS UpdatedAt, synced_at AS SyncedAt FROM sync_state")?;
        let local = statement
            .query_map([], |row| Ok((row.get::<_, String>(0)?, (row.get::<_, String>(1)?, row.get::<_, String>(2)?))))?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        Ok(entries
            .into_iter()
            .filter(|entry| ["oracle_cards", "unique_artwork", "default_cards"].contains(&entry.r#type.as_str()))
            .map(|entry| {
                let row = local.get(&entry.r#type);
                BulkFreshness {
                    local_updated_at: row.map(|row| row.0.clone()),
                    synced_at: row.map(|row| row.1.clone()),
                    remote_updated_at: entry.updated_at,
                    r#type: entry.r#type,
                }
            })
            .collect())
    }

    fn mark_synced(&self, bulk_type: &str, updated_at: &str) -> Result<()> {
        let connection = self.database.open()?;
        connection.execute(
            "INSERT INTO sync_state (bulk_type, updated_at, synced_at)
            VALUES ($type, $updated, $synced)
            ON CONFLICT(bulk_type) DO UPDATE SET
              updated_at = $updated,
              synced_at = $synced",
            named_params! {"$type": bulk_type, "$updated": updated_at, "$synced": round_trip_utc_now()},
        )?;
        Ok(())
    }

    async fn download_to_file(
        &self,
        entry: &ScryfallBulkDataEntryDto,
        name: &str,
        progress: &(dyn Fn(BulkSyncStatus) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<PathBuf> {
        let path = self.options.bulk_directory().join(format!("{name}.download"));
        let url = Url::parse(&entry.jsonl_download_uri)?;
        let mut response = ensure_success_status_code(self.client.get(&url, cancel).await?)?;
        let total = response.content_length().map(|total| total as i64);
        let mut target = tokio::fs::File::create(&path).await?;
        let mut written: i64 = 0;
        let mut last_reported: i64 = -1;
        while let Some(chunk) = read_chunk(&mut response, cancel).await? {
            target.write_all(&chunk).await?;
            written += chunk.len() as i64;
            if written - last_reported > (4 << 20) {
                last_reported = written;
                progress(BulkSyncStatus::new(
                    format!("downloading {name}"),
                    written >> 20,
                    total.map(|t| t >> 20),
                    BulkSyncPhase::Downloading,
                ));
            }
        }
        target.flush().await?;
        Ok(path)
    }

    fn import_unique_artwork(
        &self,
        path: &Path,
        progress: &(dyn Fn(BulkSyncStatus) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(i32, i32, i32)> {
        let batch_size = self.options.import_batch_size;
        let mut set_counts = SetCounts::new();
        let mut ensured_sets = HashSet::new();
        let mut batch = Vec::with_capacity(batch_size);
        let mut images = Vec::with_capacity(batch_size);
        let mut listed_images = HashSet::new();
        let mut processed: i64 = 0;
        let mut no_art = 0;

        let mut connection = self.database.open()?;
        let transaction = connection.transaction()?;

        let reader = BufReader::new(MultiGzDecoder::new(std::fs::File::open(path)?));
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            check(cancel)?;

            let Some(dto) = serde_json::from_str::<Option<ScryfallCardDto>>(&line)? else { continue };
            if dto.set.is_empty() {
                continue;
            }
            processed += 1;

            let (row, card_images) = card_rows(&dto);
            if dto.resolve_card_images().is_empty() {
                no_art += 1;
            }
            listed_images.extend(card_images.iter().map(|image| image.image_id.clone()));
            batch.push(row);
            images.extend(card_images);

            count_set(&mut set_counts, &dto);

            if batch.len() >= batch_size {
                ensure_sets(&transaction, &batch, &mut ensured_sets, &set_counts)?;
                flush_cards(&transaction, &mut batch)?;
                flush_images(&transaction, "card_images", &mut images)?;
                progress(BulkSyncStatus::new("importing cards", processed, None, BulkSyncPhase::Importing));
            }
        }

        if !batch.is_empty() {
            ensure_sets(&transaction, &batch, &mut ensured_sets, &set_counts)?;
            flush_cards(&transaction, &mut batch)?;
            flush_images(&transaction, "card_images", &mut images)?;
        }

        // A face now in card_images leaves printing_images: Scryfall picked another printing of a shared artwork.
        let listed: Vec<String> = listed_images.iter().cloned().collect();
        delete_images(&transaction, "printing_images", &listed)?;

        // Faces the file no longer lists for a paper printing (a single image now split into faces, a printing gone
        // digital-only) leave the download queue and training. The file never lists the paper printings added for
        // online-only art (add_paper_printings_of_online_art); they stay while that art is online-only in the file.
        // ponytail: if Scryfall later lists such art under another paper printing, both keep their images until the
        // catalogue is rebuilt.
        let stale: Vec<String> = transaction
            .prepare(
                "SELECT i.image_id FROM card_images i LEFT JOIN cards c ON c.scryfall_id = i.scryfall_id
                WHERE c.illustration_id IS NULL
                   OR NOT EXISTS (SELECT 1 FROM cards d WHERE d.is_paper = 0 AND d.illustration_id = c.illustration_id
                                    AND d.scryfall_id <> c.scryfall_id)",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|id| !listed_images.contains(id))
            .collect();
        // Once Sync printings has run, a face that leaves card_images because the file now lists its artwork under
        // another paper printing is still one of that artwork's printings: it moves to printing_images (downloaded
        // again there) instead of vanishing from Set Annotation and a resumed set run until the next import.
        let printings_synced: bool = transaction.query_row(
            "SELECT EXISTS (SELECT 1 FROM sync_state WHERE bulk_type = 'default_cards')",
            [],
            |row| row.get(0),
        )?;
        if printings_synced {
            let now = round_trip_utc_now();
            for chunk in stale.chunks(900) {
                let placeholders = vec!["?"; chunk.len()].join(",");
                let parameters = std::iter::once(now.as_str()).chain(chunk.iter().map(String::as_str));
                transaction.execute(
                    &format!(
                        "INSERT OR IGNORE INTO printing_images
                           (image_id, scryfall_id, face_index, illustration_id, image_uri, status, updated_at)
                         SELECT i.image_id, i.scryfall_id, i.face_index, i.illustration_id, i.image_uri, 'pending', ?
                         FROM card_images i JOIN cards c ON c.scryfall_id = i.scryfall_id
                         WHERE i.image_id IN ({placeholders}) AND c.is_paper = 1 AND c.layout IS NOT 'art_series'
                           AND EXISTS (SELECT 1 FROM card_images o
                                       WHERE o.illustration_id = i.illustration_id AND o.scryfall_id <> i.scryfall_id)"
                    ),
                    rusqlite::params_from_iter(parameters),
                )?;
            }
        }
        delete_images(&transaction, "card_images", &stale)?;

        transaction
            .execute("UPDATE sets SET card_count = (SELECT COUNT(*) FROM cards c WHERE c.set_code = sets.code)", [])?;

        transaction.commit()?;
        progress(BulkSyncStatus::new("cards imported", processed, None, BulkSyncPhase::Importing));
        Ok((processed as i32, set_counts.len() as i32, no_art))
    }

    fn import_oracle_cards(
        &self,
        path: &Path,
        progress: &(dyn Fn(BulkSyncStatus) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<i32> {
        let mut imported: i64 = 0;
        let mut buffer = Vec::with_capacity(self.options.import_batch_size);

        let mut connection = self.database.open()?;
        let transaction = connection.transaction()?;

        let reader = BufReader::new(MultiGzDecoder::new(std::fs::File::open(path)?));
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            check(cancel)?;

            let Some(dto) = serde_json::from_str::<Option<ScryfallOracleCardDto>>(&line)? else { continue };
            imported += 1;
            buffer.push(dto);

            if buffer.len() >= self.options.import_batch_size {
                flush_oracle(&transaction, &mut buffer)?;
                progress(BulkSyncStatus::new("importing oracle cards", imported, None, BulkSyncPhase::Importing));
            }
        }
        if !buffer.is_empty() {
            flush_oracle(&transaction, &mut buffer)?;
        }
        transaction.commit()?;
        Ok(imported as i32)
    }
}

/// A printing's catalogue row and, when it is on paper, its images (one per printed face).
fn card_rows(dto: &ScryfallCardDto) -> (CardRow, Vec<ImageRow>) {
    let faces = dto.resolve_card_images();
    let is_paper = dto.is_available_in_paper();
    let row = CardRow {
        id: dto.id.clone(),
        // A reversible card (REX Command Tower, SLD basics) carries its oracle id on each face, not the card.
        oracle_id: dto.oracle_id.clone().or_else(|| {
            dto.card_faces.as_ref().and_then(|faces| faces.first()).and_then(|face| face.oracle_id.clone())
        }),
        illustration_id: faces
            .first()
            .and_then(|face| face.illustration_id.clone())
            .or_else(|| dto.illustration_id.clone()),
        is_paper,
        name: dto.name.clone(),
        set: dto.set.clone(),
        collector: dto.collector_number.clone(),
        layout: dto.layout.clone(),
        released: dto.released_at.clone(),
    };
    let images = if is_paper {
        faces
            .into_iter()
            .map(|face| ImageRow {
                image_id: face.image_id,
                scryfall_id: dto.id.clone(),
                face_index: face.face_index,
                image_uri: face.image_uri,
                illustration_id: face.illustration_id,
            })
            .collect()
    } else {
        Vec::new()
    };
    (row, images)
}

fn count_set(set_counts: &mut SetCounts, dto: &ScryfallCardDto) {
    match set_counts.get_mut(&dto.set) {
        Some(entry) => {
            if let Some(set_name) = &dto.set_name {
                entry.0 = set_name.clone();
            }
            if entry.1.is_none() {
                entry.1 = dto.released_at.clone();
            }
            entry.2 += 1;
        }
        None => {
            let name = dto.set_name.clone().unwrap_or_else(|| dto.set.clone());
            set_counts.insert(dto.set.clone(), (name, dto.released_at.clone(), 1));
        }
    }
}

fn ensure_sets(
    transaction: &Transaction,
    batch: &[CardRow],
    ensured: &mut HashSet<String>,
    set_counts: &SetCounts,
) -> Result<()> {
    let mut statement = transaction.prepare_cached(
        "INSERT INTO sets (code, name, card_count, released_at)
        VALUES ($code, $name, 0, $released)
        ON CONFLICT(code) DO UPDATE SET
          name = $name",
    )?;
    for row in batch {
        if !ensured.insert(row.set.clone()) {
            continue;
        }
        let (name, released_at, _) = &set_counts[&row.set];
        statement.execute(named_params! {"$code": row.set, "$name": name, "$released": released_at})?;
    }
    Ok(())
}

fn flush_cards(transaction: &Transaction, batch: &mut Vec<CardRow>) -> Result<()> {
    let mut statement = transaction.prepare_cached(
        "INSERT INTO cards (scryfall_id, oracle_id, illustration_id, is_paper, name, set_code, collector_number, layout, released_at)
        VALUES ($id, $oracleId, $illustrationId, $isPaper, $name, $set, $collector, $layout, $released)
        ON CONFLICT(scryfall_id) DO UPDATE SET
          oracle_id = $oracleId,
          illustration_id = $illustrationId,
          is_paper = $isPaper,
          name = $name,
          set_code = $set,
          collector_number = $collector,
          layout = $layout,
          released_at = $released",
    )?;
    for row in batch.iter() {
        statement.execute(named_params! {
            "$id": row.id,
            "$oracleId": row.oracle_id,
            "$illustrationId": row.illustration_id,
            "$isPaper": row.is_paper,
            "$name": row.name,
            "$set": row.set,
            "$collector": row.collector,
            "$layout": row.layout,
            "$released": row.released,
        })?;
    }
    batch.clear();
    Ok(())
}

/// `table` is card_images or printing_images: a constant, never input.
fn delete_images(transaction: &Transaction, table: &str, image_ids: &[String]) -> Result<()> {
    for chunk in image_ids.chunks(900) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        transaction.execute(
            &format!("DELETE FROM {table} WHERE image_id IN ({placeholders})"),
            rusqlite::params_from_iter(chunk),
        )?;
    }
    Ok(())
}

/// `table` is card_images or printing_images: a constant, never input.
fn flush_images(transaction: &Transaction, table: &str, images: &mut Vec<ImageRow>) -> Result<()> {
    // A changed image URI means Scryfall replaced the scan, so the cached file is downloaded again.
    let mut statement = transaction.prepare_cached(&format!(
        "INSERT INTO {table}
          (image_id, scryfall_id, face_index, illustration_id, image_uri, status, updated_at)
        VALUES ($imageId, $scryfallId, $faceIndex, $illustrationId, $imageUri, 'pending', $now)
        ON CONFLICT(image_id) DO UPDATE SET
          illustration_id = $illustrationId,
          image_uri = $imageUri,
          status = CASE WHEN image_uri = $imageUri THEN status ELSE 'pending' END,
          file_path = CASE WHEN image_uri = $imageUri THEN file_path ELSE NULL END,
          file_bytes = CASE WHEN image_uri = $imageUri THEN file_bytes ELSE NULL END,
          error = CASE WHEN image_uri = $imageUri THEN error ELSE NULL END,
          updated_at = $now"
    ))?;
    for image in images.iter() {
        statement.execute(named_params! {
            "$imageId": image.image_id,
            "$scryfallId": image.scryfall_id,
            "$faceIndex": image.face_index,
            "$illustrationId": image.illustration_id,
            "$imageUri": image.image_uri,
            "$now": round_trip_utc_now(),
        })?;
    }
    images.clear();
    Ok(())
}

fn flush_oracle(transaction: &Transaction, buffer: &mut Vec<ScryfallOracleCardDto>) -> Result<()> {
    let mut statement = transaction.prepare_cached(
        "INSERT INTO oracle_cards (oracle_id, name, mana_cost, type_line, oracle_text)
        VALUES ($id, $Name, $ManaCost, $TypeLine, $OracleText)
        ON CONFLICT(oracle_id) DO UPDATE SET
          name = $Name,
          mana_cost = $ManaCost,
          type_line = $TypeLine,
          oracle_text = $OracleText",
    )?;
    for dto in buffer.iter() {
        statement.execute(named_params! {
            "$id": dto.oracle_id,
            "$Name": dto.name,
            "$ManaCost": dto.mana_cost,
            "$TypeLine": dto.type_line,
            "$OracleText": dto.oracle_text,
        })?;
    }
    buffer.clear();
    Ok(())
}

/// DateTime.UtcNow.ToString("o"): seven fractional digits and a Z, as the C# Toolbox stores timestamps.
pub(crate) fn round_trip_utc_now() -> String {
    round_trip_utc(Utc::now())
}

/// DateTime.ToString("o") for a UTC time.
pub fn round_trip_utc(time: DateTime<Utc>) -> String {
    format!("{}.{:07}Z", time.format("%Y-%m-%dT%H:%M:%S"), time.timestamp_subsec_nanos().min(999_999_999) / 100)
}

/// Long SQLite and file work (the C# ran it under Task.Run): on a multi-threaded runtime the worker hands its other
/// tasks on first, so the import doesn't stall them.
pub(crate) fn run_blocking<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}
