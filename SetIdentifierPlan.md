# Set Identifier Plan

Goal: name the exact printing (set) of a scanned card, not only the card and its artwork. Agreed 2026-11-29.

## Why

- The artwork model (`EmbeddingNetwork`, `model.py`) indexes one prototype per artwork (`illustration_id` + face). It
  answers card + artwork; printings that share the artwork look identical to it.
- Its crop is only the art box (`CARD_ART_BOX = (25, 48, 290, 216)` of the 315x440 card), so it never sees the set
  symbol, frame, border, stamps or collector line.
- Today the printing is picked by the API: `printingsByArtwork` (`Deckino.Api/Catalogue/CardEndpoints.cs:138`)
  returns the artwork's printings in `CatalogueSync.DefaultPrintingOrder`, and the app takes the first
  (`use-scanned-printing.ts`, `tray.ts` `lookUp`). Right only when the art was printed once.
- OCR of the collector line was rejected: it depends on frame era and language. We want one universal model.
- Foil is out of scope (no model detects it; finish comes from `finishFor` in `Deckino.App/src/api/binders.ts`).

## Design

Two stages, like the title-read fallback that only looks at the artwork model's top 5:

1. The artwork model locks card + artwork (unchanged, 98.6% top-1 on the benchmark).
2. Candidates = the printings with that artwork (usually 2-5). One candidate: done, no second model.
3. The **set model** scores only those candidates and returns the best, with confidence. Unsure (low score or small
   margin) keeps today's default printing.

The set model:

- Its own network and `.onnx` (MobileNetV3-Small, like the artwork model), not merged into `recognizer.onnx`. The
  artwork model stays frozen while we iterate; the set model runs once per locked card on a few sharp frames, not
  per frame, so the ~6 fps scan loop is unchanged.
- Input: the whole rectified card at higher resolution (e.g. 320x448), cut from the same frame with the corners we
  already have. Sees set symbol, frame, border, stamps, language. Input size does not change file size (~2.5 MB
  float16 / ~5 MB float32); it costs ~2.9x the artwork model's compute (~130-160 ms), acceptable once per card.
- Output: a small embedding per printing (e.g. 128 x int8 = 128 B). Scored only against the candidates.
- Training: one class per printing (`scryfall_id` + face), ArcFace + supervised contrastive like `train_artwork`,
  batches filled with other printings of the same artwork as hard negatives, camera augmentation
  (`camera_augmentation.py`), plus real labelled photos once there are any.
- On the phone (later): candidate embeddings come from the API with `printingsByArtwork`, so no bundled index; the
  app grows by the network only. New sets need no app update. Offline scans pick their printing when signal returns,
  as the tray already does.
- Limit to measure: in the 480x640 frame the set symbol is ~10-15 px. Frame/border/language differences show; two
  reprints that differ only by symbol may need a sharper crop (full-res still or a higher-res cut). Decide from the
  benchmark. Truly identical printings report "unsure".
- Measured 2026-11-30 (10 random queue photos): most cards are 150-210 px wide in the photo, symbol ~9-12 px. AI
  upscalers (Real-ESRGAN, BSRGAN, SwinIR) only sharpen readable symbols and invent shapes on unreadable ones; OCR of
  the collector line read the set only on cards 335+ px wide, and pre-M15 frames print no set code. Neither feeds the set model; Set Annotation's "Suggest via OCR"
  (PaddleOCR PP-OCRv6 via oar-ocr on the bottom strip, `collector_ocr.rs`) only preselects a printing for the person to check.
- Sharper input (with phase 5): when a card locks, also take a full-resolution still, cut the card out with the
  corners (mapped from the preview, then refined) at a fixed 630x880, and upload it beside the 480x640 frame (one per
  card, ~250 KB). The 480x640 frame stays: the finder, corner and artwork models train on what they see live.

## Data

- Scryfall: every paper printing is a free, exact label. Need one scan per printing (~100k+), not one per artwork as
  the Toolbox keeps now (~52k).
- Real photos: Scryfall alone won't do (artwork model: 99.99% synthetic vs 88.9% on real photos before real-photo
  training; real crops are very soft, sharpness ~0.7 vs Scryfall ~20, and set details are tiny).
- The 4,625 labelled photos already have corners, card and a `PrintingId`, but the printing was preselected (Identify
  Card preselects the model's match, `card_identification.rs:143`; phone captures save the app's default). Not a
  trusted set label until checked.

## Decisions

1. **Single-printing artworks:** the set annotator's queue picks them up, sets their set instantly, saves (and syncs
   to S3), and moves on to the next photo without asking.
2. **Storage:** in the existing `._identity.json` (already synced via S3 / Dataset Sync). Add a marker that the set
   was checked, e.g. `PrintingReviewedUtc`. Training trusts only checked or single-printing labels, never the
   preselected default. Saving on Identify Card must not clear a checked set unless the card itself changes.
3. **Ordering:** filter/sort buttons like the other annotator pages (newest first, weakest first, etc.). Largest card
   first by default: a symbol is only readable on the bigger cards. "Can't tell" (`PrintingUnreadableUtc`) takes a
   photo whose symbol blur or glare hides out of the queue, and "Proxy" (`PrintingProxyUtc`) one that is no real
   printing; neither is ever a set label. On the phone, glare is beaten by
   scoring a few frames per locked card.
4. **Benchmark:** benchmark photos get set labels too (Benchmark switch), never trained on, only scored. Real
   training photos split for validation per photo, like the extractor.
5. **Before a model exists:** the page still works, listing candidates with the API's default printing preselected
   and no confidence. Labelling can start while the laptop trains the base model.

## Phases

- [x] **1. Catalogue.** (2026-11-30) Download every paper printing's Scryfall image; know which printings share each artwork
      (illustration id + face). Count how many labelled photos have shared art (the size of the annotation queue).
- [ ] **2. Models section: Set Identifier page.** Training stage on Scryfall images only → first base model. Run
      bundle to the bucket (`training-runs/set/...`) like extraction/artwork runs, Model Sync pull on other PCs,
      `current-set.json` pointer. Built 2026-11-30; the first base model still has to train on the NVIDIA laptop.
- [x] **3. Annotator section: Set annotation page.** (2026-11-30) Loads only photos identified on the Identify Card page. Shows
      the artwork's candidate printings, the set model's confidence per candidate, preselects its best guess.
      Single-printing photos auto-saved (decision 1). Sort/filter buttons (decision 3). Saves to `._identity.json`,
      syncs to S3.
- [ ] **4. Retrain with real photos.** Set training uses Scryfall + checked set labels. Add a printing score to
      `score-benchmark` and the Model Benchmarks page. Training on checked labels built 2026-11-30 (set-evaluation.json
      scores held-out and benchmark photos); `score-set-benchmark` and the Model Benchmarks set section (A/B,
      chart per run) built 2026-12-01. Still to do: a retrained run on the checked labels.
- [ ] **5. App.** `printing.onnx` as step 2 of `identify()`, candidate embeddings from `printingsByArtwork`; only
      once the benchmark says it's good enough.

## Related code

- Artwork training: `Deckino.Tools/training/src/deckino_training/artwork.py`, `model.py`, `artwork_real_photos.py`,
  `camera_augmentation.py`, `artwork_mobile.py`, `artwork_benchmark.py`, `benchmark_scoring.py`
- Toolbox: `Deckino.Tools/core/src/identity_production_workflow.rs`, `camera_annotation.rs` (`CardIdentity`),
  `card_catalogue_lookup.rs`, `card_images.rs`, `training_run_sync.rs`, `model_benchmark.rs`;
  `app/src/pages/card_identification.rs`
- App: `Deckino.App/src/recognition/identify.ts`, `src/scan/tray.ts`, `src/scan/use-scanned-printing.ts`
