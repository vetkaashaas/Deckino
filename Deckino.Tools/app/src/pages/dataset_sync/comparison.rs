//! The pair of versions that were preserved by the last sync.
use super::*;
use crate::images;
use deckino_core::card_images::CardImageService;
use std::path::Path;

pub(super) struct CopyView {
    pub title: String,
    pub image: Option<Arc<RenderImage>>,
    pub details: Vec<String>,
}
pub(super) type Comparison = [CopyView; 2];

fn thumbnail(path: &Path) -> Option<Arc<RenderImage>> {
    let decoded = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    Some(images::from_rgba(decoded.thumbnail(510, 430).into_rgba8()))
}

fn label_art(services: &Services, id: &str) -> anyhow::Result<(String, Option<Arc<RenderImage>>)> {
    let connection = services.database.open()?;
    let (title,file):(String,Option<String>)=connection.query_row(
        "SELECT c.name || '  ·  ' || upper(c.set_code) || ' #' || c.collector_number,
            COALESCE((SELECT file_path FROM printing_images WHERE scryfall_id=c.scryfall_id AND status='downloaded' LIMIT 1),
                     (SELECT file_path FROM card_images WHERE scryfall_id=c.scryfall_id AND status='downloaded' LIMIT 1))
         FROM cards c WHERE c.scryfall_id=?1",[id],|row|Ok((row.get(0)?,row.get(1)?)))?;
    Ok((title, file.and_then(|f| thumbnail(&CardImageService::absolute_path(&services.sync_options.data_root, &f)))))
}

pub(super) fn load(services: &Services, conflict: &DatasetSyncConflict) -> anyhow::Result<Comparison> {
    let sync = if services.benchmark_dataset_sync.owns_key(&conflict.object_key) {
        &services.benchmark_dataset_sync
    } else {
        &services.camera_dataset_sync
    };
    let local = sync.local_path_from_key(&conflict.object_key)?;
    let json = conflict.relative_path.to_ascii_lowercase().ends_with(".json");
    let mut documents = Vec::new();
    let mut read = |path: &Path, hash: &str| -> anyhow::Result<CopyView> {
        let size = std::fs::metadata(path)?.len();
        let mut view = CopyView { title: format!("{} bytes", n0(size)), image: None, details: Vec::new() };
        if json && size < 8 * 1024 * 1024 {
            let contents = std::fs::read(path)?;
            let document: serde_json::Value =
                serde_json::from_slice(contents.strip_prefix(&[239, 187, 191]).unwrap_or(&contents))?;
            if let Some(id) = document["PrintingId"].as_str()
                && let Ok((title, art)) = label_art(services, id)
            {
                view.title = title;
                view.image = art;
            }
            documents.push(document);
        } else if !json {
            view.image = thumbnail(path);
        }
        view.details.push(format!("SHA-256  ·  {}", hash.chars().take(12).collect::<String>()));
        Ok(view)
    };
    let mut views = [read(&local, &conflict.local_sha256)?, read(&conflict.remote_copy_path, &conflict.remote_sha256)?];
    if documents.len() == 2 {
        let mut fields =
            documents.iter().filter_map(|doc| doc.as_object()).flat_map(|obj| obj.keys()).collect::<Vec<_>>();
        fields.sort_unstable();
        fields.dedup();
        for key in fields.into_iter().filter(|key| documents[0].get(*key) != documents[1].get(*key)).take(30) {
            for (view, doc) in views.iter_mut().zip(&documents) {
                let value = doc.get(key).map_or("Missing".into(), |v| v.to_string());
                let value = if value.chars().count() > 120 {
                    format!("{}…", value.chars().take(120).collect::<String>())
                } else {
                    value
                };
                view.details.push(format!("{key}  ·  {value}"));
            }
        }
    }
    Ok(views)
}
