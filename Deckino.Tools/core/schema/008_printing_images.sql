-- Faces of every other paper printing of an artwork printed more than once (the set identifier's references).
-- card_images keeps one printing per artwork for artwork training; these are the rest, in their own folder.
CREATE TABLE IF NOT EXISTS printing_images (
  image_id        TEXT PRIMARY KEY,
  scryfall_id     TEXT NOT NULL REFERENCES cards (scryfall_id),
  face_index      INTEGER NOT NULL,
  illustration_id TEXT,
  image_uri       TEXT NOT NULL,
  status          TEXT NOT NULL DEFAULT 'pending'
                  CHECK (status IN ('pending', 'downloaded', 'failed')),
  file_path       TEXT,
  file_bytes      INTEGER,
  error           TEXT,
  updated_at      TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS ix_printing_images_status ON printing_images (status);
CREATE INDEX IF NOT EXISTS ix_printing_images_scryfall ON printing_images (scryfall_id);
CREATE INDEX IF NOT EXISTS ix_printing_images_illustration ON printing_images (illustration_id);
-- Set Annotation looks up every printing of a photo's artwork in both tables.
CREATE INDEX IF NOT EXISTS ix_card_images_illustration ON card_images (illustration_id);
