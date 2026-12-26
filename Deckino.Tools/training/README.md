# Deckino training CLI

The Deckino Toolbox is the supported training entry point. It owns the local runtime,
CUDA package installation, paths, process cancellation, logs, stage ordering,
and result ZIP export. The CLI remains independently runnable for development
and CPU tests.

## Target environment

- Native Windows x64
- Python 3.12
- CUDA-capable NVIDIA GPU with at least 6,000 MiB VRAM
- Existing NVIDIA driver exposing CUDA
- PyTorch 2.4.1 and torchvision 0.19.1 from the CUDA 11.8 wheel index

Deckino does not install a GPU driver or the CUDA Toolkit. The Toolbox
installs only a private Python runtime when required, a local
virtual environment, the packages in `requirements-cuda.txt`, and cached
MobileNetV3 weights. The managed runtime is stored in
`%LOCALAPPDATA%\Deckino\training-runtime-v3`, which survives Toolbox updates.

## Installing the Toolbox on another PC

`Deckino.Tools/scripts/publish-tools.ps1` (on the dev PC) publishes a Velopack
release and uploads it to the bucket's `toolbox/` prefix with the bucket connection
saved on that PC's Dataset Sync page (`-SkipUpload` only packs it). Publishing needs
Rust on the dev PC; the installed Toolbox needs no runtime. Install once on
another PC with `Deckino.Toolbox-win-Setup.exe` (in `publish\releases`, and in the
bucket); it installs per user, without admin rights. After the bucket is connected
on that PC, the Toolbox looks for a newer release at start and every minute while it is open. The
sidebar then shows an update button: click it to download, then "Restart to update"
(refused while a run or import is going). A downloaded update you never restart
into installs at the next start.

The Toolbox keeps its data in `%LOCALAPPDATA%\Deckino\data` (an update
replaces the install folder). A build inside the repository and the `scripts/*.ps1`
model scripts use the same folder.
Moving from an older portable copy: move its `data` folder there before the first start. Set `TORCH_HOME` to a controlled Deckino runtime
directory when invoking the CLI manually.

When migrating from an older portable build whose private Python folder was
deleted, Tools repairs the broken Deckino-owned Windows Installer registration,
uninstalls it, and then creates the persistent runtime. Each maintenance step
writes both a live copyable activity entry and a complete installer log under
`data\training\install-logs`.

Deckino enumerates all CUDA adapters and selects the compatible device with the
most VRAM, even when it is not CUDA device zero. RTX 3060 Laptop and RTX 4070
Laptop profiles are validated. A 6 GB device uses batch 32 and an 8 GB device
uses batch 64; other compatible GPUs are allowed but identified as unvalidated.

```powershell
py -3.12 -m venv .venv
.\.venv\Scripts\python.exe -m pip install --no-cache-dir -r requirements-cuda.txt
.\.venv\Scripts\python.exe -m pip install --no-cache-dir --no-deps .
$env:TORCH_HOME = "$env:LOCALAPPDATA\Deckino\training-runtime-v3\torch-cache"
.\.venv\Scripts\deckino-training.exe cache-backbone
.\.venv\Scripts\deckino-training.exe doctor --require-cuda --minimum-vram-mb 6000
```

## Dataset preparation

Preparation validates the existing image cache and writes only metadata under
`data/exports/<dataset-version>/`. Images remain in `data/cards`; there is no
prepared image copy.

```powershell
deckino-training prepare --data-root D:\Deckino\data --dataset-version paper-v3
```

The schema-v3 `metadata.json` declares `image_root` relative to the manifest.
Rows use data-root-relative paths and are deterministically ordered. Preparation
reports paper eligibility, missing oracle IDs, incomplete downloads, missing
files, corrupt files, held-out artworks, and synthetic singleton views. Scan
progress is emitted periodically as JSON Lines.

## Artwork-prototype retrieval

The artwork-retrieval workflow keeps `oracle_id` as the public result but searches artwork prototypes, including alternate token printings in the camera-real-v2 index. The Toolbox runs these commands as one evidence-first workflow: when an existing v3 checkpoint is available it measures that checkpoint first and invokes `train-artwork` only when the index misses the strict gate. On a clean installation with no prior checkpoint, the comparison stages record a bootstrap skip and `train-artwork` creates the initial artwork model from pretrained MobileNetV3-Small weights.

```powershell
deckino-training prepare-artwork --data-root D:\Deckino\data --dataset-version paper-art-v4
deckino-training build-index --manifest D:\Deckino\data\exports\paper-art-v4\manifest.jsonl --checkpoint D:\Deckino\data\training\artifacts\mobilenetv3s-512-v3\best.pt --output-root D:\Deckino\data\training\artifacts\mobilenetv3s-512-art-v4\index --device cuda --cuda-device-index 0
deckino-training evaluate-index --manifest D:\Deckino\data\exports\paper-art-v4\manifest.jsonl --checkpoint D:\Deckino\data\training\artifacts\mobilenetv3s-512-v3\best.pt --index-root D:\Deckino\data\training\artifacts\mobilenetv3s-512-art-v4\index --output D:\Deckino\data\training\artifacts\mobilenetv3s-512-art-v4\retrieval-report.json --device cuda --cuda-device-index 0
deckino-training train-artwork --manifest D:\Deckino\data\exports\paper-art-v4\manifest.jsonl --artifacts-root D:\Deckino\data\training\artifacts --model-version mobilenetv3s-512-art-v4 --epochs 30 --batch-size 64 --workers 4 --embedding-dim 512 --learning-rate 3e-4 --seed 20260823 --pretrained --device cuda --cuda-device-index 0
deckino-training recognize-index --checkpoint D:\Deckino\data\training\artifacts\mobilenetv3s-512-v3\best.pt --index-root D:\Deckino\data\training\artifacts\mobilenetv3s-512-art-v4\index --thresholds D:\Deckino\data\training\artifacts\mobilenetv3s-512-art-v4\artwork-thresholds.json --image <art-crop.jpg> --device cuda --cuda-device-index 0
```

### Camera-realistic training views

`train-artwork --augmentation camera-v1` trains on views degraded like a phone frame (`camera_augmentation.py`). Each effect
is randomised independently, in the order a camera applies them:
- **The card:** printed-ink look (lifted blacks, paper texture), sleeve haze, soft
  glare and sheen.
- **Light and lens:** white-balance casts, dim-room underexposure and overexposure,
  vignetting, and motion, defocus or Gaussian blur.
- **Sensor and processing:** noise that grows with gain in dim light, the phone's
  colour denoising, VGA-level resolution loss, sharpening halos and JPEG.

About 15% of views stay clean, because prototypes are built from clean scans.
DataLoader workers only frame and colour-jitter each view; the camera effects run on whole batches on the
training GPU. The scans' recognition boxes are cached under the data root in `art-crops/` (~5 GB, written
during the first epoch), because decoding Scryfall's progressive scans took most of the workers' time.
`--augmentation legacy` reproduces the transform earlier models used. The
checkpoint config records the recipe and `evaluate-index` reports it as
`training_augmentation`.

The strict retrieval gate is synthetic, so the Toolbox no longer skips training
when the prior model passes it but was trained with another recipe.

`--augmentation camera-real-v2` is the Toolbox and CLI default. Start a fresh run
after syncing the camera and benchmark folders. At batch size 64 the trainer uses
eight camera pairs. Half the single-face pairs use the catalogue reference as the
second view. Uncertain sides keep both photo views. The trainer mines close wrong
cards from training queries and includes up to four in the next batches.

Real photos are grouped by card, printing and related frames. Validation retrieves
against the clean catalogue after epoch one, every five epochs and at the end.
The best checkpoint prioritizes precision, top five, coverage and top one.
Independent calibration uses the finished index with its float16 references,
including distinct downloaded token faces for known unambiguous illustrations.
The split fingerprint protects resumes and calibration. Synthetic checks still run.
Use `camera-real-v1` only to reproduce older training.

### Set identification

Start **Train Combined** from a fresh run for revision 2. The 20-epoch recipe
reserves scan slots for a different set of the same illustration whenever an
eligible single-face camera photo has a competitor. Five or more candidate
printings double the sampling weight. A ranking loss compares each query with
the matching scan and its competitor. Later epochs mix mined competitors with
random choices. The total number of images per batch stays within the GPU profile.

Validation and calibration use the app's float32 bilinear crop. Selection checks
99% precision and at most one wrong automatic set, then balances the deficits
against 85% coverage, 95% first-set accuracy and 95% accuracy below 180 px.
Exact printing accuracy breaks ties. Selection uses scale 30 and a 90% cutoff.
Only the separate calibration photos fit the exported scale. Keep the locked
benchmark for the final comparison.

### Model benchmark (held out)

The benchmark's photos live in `training/camera/benchmark`, beside `camera/imports`, and
sync to the bucket's own `benchmark/v1/` prefix, so no trainer reads them. Photos get there
from the Photo Library's Benchmark tab (dropped in, or Move to benchmark for training photos
without drawn corners or a reviewed label) and are labelled on the Annotator and Identify
Card pages with their Benchmark switch. Cards with a reviewed benchmark label are never
trained on as photos either; artwork training stops until a benchmark Sync now has finished
on the PC, so it knows every PC's benchmark cards (`artwork_benchmark.py`).

`score-benchmark` replays the phone's pipeline (extractor, refiner, recognizer, title-read
fallback) on the benchmark for one extractor and one artwork model. A valid outline
that passes presence and orientation but misses the geometry margin gets one
refined artwork-only attempt. A recovered name leaves the finder result unchanged.
The app excludes those frames from set inference and training uploads. The Toolbox's Model
Benchmarks page runs it for every version, caches each score under the benchmark's labels,
and compares two versions photo by photo.

Before training, check that the views resemble real frames:

```powershell
deckino-training preview-artwork-augmentation --data-root $env:LOCALAPPDATA\Deckino\data --output $env:LOCALAPPDATA\Deckino\data\training\augmentation-preview\camera-v1
```

It writes `augmentation-preview.html`: sampled art crops, clean and as training
views, next to real recognition crops cut from the annotated camera photos exactly
as the phone cuts them. It also writes `summary.json` with brightness, contrast,
sharpness, noise and saturation percentiles for clean scans, legacy views, camera-v1
views and real crops, plus the cost per view. After training, `probe-artwork-camera`
on the real photos decides whether the recipe actually helped. Keep those photos
out of training so the probe stays fair.

The schema-v4 manifest is no-copy and records Scryfall `illustration_id`, printing metadata, artwork identity, oracle identity, and independent prototype/calibration/test roles. When one illustration ID belongs to multiple oracle cards, the prototype retains every mapping and recognition rejects it as `ambiguous_artwork`; these fundamentally indistinguishable art crops are reported and excluded from single-answer accuracy. The float32 index carries a checksum and evaluation collapses the highest artwork scores to distinct oracle candidates before calculating top-1/top-5 and rejection metrics.

## CUDA smoke and training

```powershell
deckino-training accelerator-smoke `
  --manifest D:\Deckino\data\exports\paper-v3\manifest.jsonl `
  --device cuda --cuda-device-index 0 --batch-size 64 --embedding-dim 512

deckino-training train `
  --manifest D:\Deckino\data\exports\paper-v3\manifest.jsonl `
  --artifacts-root D:\Deckino\data\training\artifacts `
  --model-version mobilenetv3s-512-v3 `
  --device cuda --cuda-device-index 0 --pretrained --batch-size 64 --epochs 20 `
  --workers 4 --embedding-dim 512 --learning-rate 3e-4 --seed 20260823
```

The Toolbox normally supplies the selected device index and adaptive batch
automatically through its one-click production workflow. Resume with
`--resume <model-version>\last.pt`. Checkpoints store CPU tensors
and schema-v3 version metadata. CUDA runs use automatic mixed precision. CUDA
out-of-memory failures emit a structured recommendation to retry with batch 32.

## Card extraction

Card extraction is a standalone **320px MobileNetV3-Small geometry-aware** pipeline. It does not import
the artwork identity model or share its weights. Managed Corner Annotator
sidecars are read from `data/training/camera/imports`, full-card normal images
are cached separately under `data/training/extraction/full-cards`, and the
working manifest is written beneath `data/exports`. Each run retains its own
checksummed manifest and metadata snapshot alongside its checkpoints.

The **Include synthetic cards** checkbox is off by default. With it off, preparation
uses only managed annotated imports (positive cards and real No Card photos), skips
Scryfall discovery/downloads, and excludes all generated scenes and extraction
background assets, even if cached files exist. With it on, the existing automatic
full-card cache and synthetic scene generation are included, but synthetic examples
are capped at 20% of sampled training examples. Only real validation photos select
checkpoints; synthetic evaluation is separate. Matching unfinished
runs resume; changing the setting starts a fresh model and retains previous model
artifacts. The selection is recorded in workflow state, dataset metadata, and reports.
Older checkpoints remain readable for previews and baseline comparisons. Recipe 12 starts a fresh run.

Each real photo is its own split group: a big photo session is spread over
train, validation and test like photos taken one at a time, never sent whole to
one split. Source sidecars are never rewritten. Exact and conservative
near-duplicates (bursts of the same frame) merge groups before global
75/12.5/12.5 assignment. Established
assignments never move; new capture groups fill validation/test towards 12.5% each,
so validation grows with the dataset instead of staying near 70 positives. Exact copies are
counted once; conflicting duplicate labels or established splits fail explicitly.
`data/training/extraction/capture-splits-v3.json` (started fresh on 2026-11-18, when
splits moved from capture days to single photos) preserves existing assignments
as photos arrive or synthetic inclusion changes. This is an internal file, not
an additional operator step. Missing real validation/test sets remain unavailable;
training photos are never substituted for them.

The Corner Annotator's condition field is saved with the current annotation and
is also used as the default for a newly imported folder. Use a small consistent
vocabulary: the chips (`on-surface`, `in-hand`, `binder` or `stack` for where the
card is, then `sleeve`, `toploader`, `glare`, `close-up`, `low-light`, `blur`).
`on-surface` is the plain baseline; untagged photos report as `unlabeled`. Preparation reports
real counts, independent source groups, orientation counts, and the exact
validation/test shortfalls against production-quality targets.

The backbone's strides 4/8/16/32 feed a 48-channel GroupNorm decoder. Recipe 9
predicts one generic four-peak 80×80 corner map plus four semantic corner maps,
subcell offsets, a complete-card mask, readable-orientation class, and fused
usable-card presence. The semantic maps add only a 1×1 head and do not make the
MobileNetV3 backbone heavier. The orientation head sees a pooled 2×2 spatial grid
instead of a layout-erasing global average, adding roughly 0.24M net parameters while
keeping the convolutional backbone unchanged. Local 5×5 NMS retains eight peaks from the strongest
generic or semantic response; valid four-point combinations are ranked by mean log
corner confidence plus twice polygon-to-mask IoU. Semantic corner scores provide
the primary printed `TopLeft, TopRight, BottomRight, BottomLeft` assignment, with
the global orientation class as a secondary vote. Screen-clockwise geometry is
anchored to the screen's top-left corner (`min(x+y)`), moving orientation-class
boundaries away from the common nearly upright and sideways poses. Older checkpoints
retain their original topmost-vertex decoder. Serving ambiguity covers both geometry
selection and semantic ordering. Backbone BatchNorm statistics stay
frozen, including during fine-tuning.

Recipe 9 fixes the sub-cell precision of recipe 8, whose offset head measured barely
better than predicting zero and whose peak landed in the correct cell less than half
the time, even on training photos. Each corner Gaussian is now centred on the exact
position (the nearest cell stays the single focal peak), so the heatmap itself carries
sub-cell information. The offset head gains a 3×3 depthwise refinement and is
supervised on all nine cells around each corner with targets up to ±1.5 cells, so a
peak one cell away still decodes the exact corner. `offset_range` (1.5, or 0.5 for
older checkpoints) is stored in the checkpoint and the mobile manifest.

Recipe 10 gives the card mask the whole image. Recipe 9's 1×1 mask head judged each cell
from its own features and left holes over card artwork, which close up looks like a scene;
the mask-overlap gate (`MINIMUM_MASK_IOU`) then rejected good outlines. The mask head now
adds the deepest backbone features and three dilated 3×3 blocks at 40×40 (~19M extra
multiply-adds on a 165M finder). The exported outputs are unchanged, so the app's decoder
reads recipe-9 and recipe-10 models alike.

Recipe 11 keeps that network and changes validation to the phone's actual path:
a 480px-short-side RGB frame, nearest-neighbour letterboxing, the shared phone
geometry decoder, and two-pass rounded GridSample refinement. Raw/EMA checkpoint
selection, serving calibration and locked evaluation all use this path. Training
augmentation remains unchanged. Historical evaluations are immutable; re-evaluate
an existing checkpoint into a new output directory.

### Full-resolution corner refiner

A 320px input places corners to roughly one 4px heatmap cell, 15-25px on an imported
2048px photo. `train-extraction-refiner` trains a second MobileNetV3-Small stage on
128px crops taken from the photograph itself. Each crop is warped into a canonical
frame: the coarse corner at the centre, the edge to the next corner pointing right and
the edge to the previous corner pointing down, so every corner looks like the top-left
corner of an upright card. A stride-2 soft-argmax gives the corner in crop pixels, and
a Laplace uncertainty head is trained on detached errors. Crops cover ±7.5% of the
card diagonal; the photo is box-reduced first so a crop pixel never spans more than
about two source pixels. Training perturbs the labels with a coarse-stage-like error
(shared similarity jitter plus per-corner noise), photometric camera augmentation,
crop-scale jitter and mirrored corners. Inference runs two passes. Each corner keeps
its coarse position when its predicted uncertainty exceeds 1.5% of the card diagonal
(provisional; tune it from `refined_corner_rate` and the refined-vs-coarse bootstrap) or
when it leaves the crop; an invalid refined quad falls back entirely. Box reduction
maps working pixel i to source pixels [i·factor, (i+1)·factor) exactly.

Refiner training still uses perturbed full-photo crops. Recipe 11 selects weights
using cached **actual** predictions from the run's `best.pt` on real validation
photos, including No Card photos and invalid coarse geometry. Each candidate runs
both phone refinement passes. Rank capped worst-corner error, p95 worst-corner
error, then capped mean error. Reject a candidate that worsens the p95, pushes more
than 1% of the validation card photos to a corner over 4% error (or pushes any
without fixing more than it pushes), or increases more than 2% of the photos' worst
corner error by more than 1% of the diagonal. Shares, not zero: one hard photo (a
thumb over a corner, a second card behind the card) vetoed a refiner that fixed ~27
others. The hurt photos stay listed in each epoch's selection. The first candidate is checked
against coarse-only results; later candidates are checked against the selected
refiner. If none passes, training fails explicitly and the previous model is kept.
The 1% guard is a documented development tolerance, not a blind qualification claim.
`refiner-selection.json` and `refiner-validation-coarse.jsonl` retain the policy,
coarse-checkpoint hash, validation membership and selection evidence. Resume
requires the same policy and coarse checkpoint. No real test or benchmark-library
photos participate in training selection.

Classical edge-line fitting was evaluated first and rejected: on black-bordered cards
over dark surfaces, the printed frame was the strongest straight line, which made
held-out error worse (1.45% to 2.28% of the diagonal).

`evaluate-extraction --refiner` serves refined corners for calibration, test and
comparison metrics, and also records a coarse-only ablation and the baseline
extractor with the new refiner. The Toolbox runs the refiner stage between training
and evaluation and exports `refiner.pt`, `refiner-config.json` and
`refiner-history.json` in recipe 9 bundles. Suggestions, manual previews, and
`export-extraction-mobile` (`refiner.onnx` plus its crop contract) use it when present.

### Corner convention

Each corner is the intersection of the card's two straight edges (`edge-intersection-v1`),
never a point on the rounded arc, and it excludes sleeves. The Corner Annotator shows
this guidance, draws dashed extensions of every edge past its corners, and records
`CornerConvention` in each saved positive sidecar. **Snap to card edges** runs the
refiner on the annotator's own four points; Undo restores them. Preparation reports
`real_positive_corner_conventions`; labels saved earlier are `unrecorded`.

The diagnostics stage runs the read-only `audit-extraction-labels`, which ranks every
annotated positive by its disagreement with the refined corners. The report
`diagnostics/label-audit/label-audit.json` and zoomed corner previews ship in the result
ZIP: review the flagged photos in the Corner Annotator and save corrections. A
consistently positive `median_radial_offset` means labels sit inside the edge
intersection (for example on the arc).

Training uses label-preserving camera augmentation in memory, keeping 25% unchanged,
biasing transformed positives toward the four phone-camera rotations while retaining arbitrary angles, and
using reflected source texture outside the warp. Bounded exposure, white-balance,
shadow, glare, blur, motion, noise, and resolution degradation model phone-camera
variation. The objective is 2× peak-normalized generic corner focal loss +
peak-normalized semantic corner focal loss + 0.75× semantic-role CE at the four
annotated cells + 2× Smooth L1 offsets over the 3×3 cells around each corner + mask BCE + mask Dice + label-smoothed
orientation CE + class-balanced presence BCE. AdamW uses five head-only epochs at 1e-3, then
backbone 3e-5 / heads 3e-4 with cosine decay, AMP, at least 32 updates/epoch,
and always the full 150 epochs (no early stopping); the best validation epoch is kept.

Real training samples target 75% positive / 25% negative; positive sampling mixes
natural-photo, capture-group-balanced, and readable-orientation-balanced draws.
Orientation-balanced draws also balance capture groups within an orientation so
video-frame bursts do not dominate a rare rotation. Enabled synthetic data remains
capped at 20%. An EMA copy begins after backbone unfreezing; raw and EMA
weights are evaluated each epoch and only the stronger candidate is exported.
There is no separate precision-finishing stage.

The preparation report counts orientations and capture conditions by split.
Condition tags are optional. Missing or rare tags do not affect dataset readiness.
All photos count toward their split's totals, including untagged photos (`unlabeled`).

Recipe 12 mines training positives with low geometry margins or low presence as
well as invalid or inaccurate corners. High-presence negatives count even with
invalid geometry. The sampling budget stays fixed.

`phone-calibrated-coverage-v10` skips the five warm-up epochs on full runs.
Raw and EMA weights compete at jointly calibrated presence and ambiguity cutoffs.
The target is at least 98% raw recall, 99% raw and accepted precision and at most
1% raw and accepted false positives. An infeasible raw gate is reported explicitly.
Among eligible weights, correct warp coverage leads, followed by fewer false finds
and lower robust corner error. With fewer than 20 positives, continuous geometry
leads because one photo moves coverage by more than five points. Ties keep the
earlier checkpoint. Final calibration uses the middle of equivalent cutoffs.
Fewer than 200 validation negatives remains provisional.
The inspected test set is a development regression benchmark; it cannot support a
fresh blind qualification claim. Preview testing and Corner Annotator suggestions
automatically use the newest valid `extractor-run-<timestamp>` directory under
`data/training/artifacts`. The timestamp is read from the directory name; no preview
pointer file is required. Incomplete or inconsistent artifact directories are skipped.

Baseline discovery follows the preserved run chain, then searches completed
extraction artifacts if that chain is missing. The current candidate, identity
artifacts and disposable learning checks are excluded. Both checkpoints are
calibrated independently on exactly the same current real validation photos;
the primary comparison runs each extractor with its own preserved `refiner.pt`,
when present. Missing or changed refiners recorded by the baseline's evaluation
fail explicitly. The coarse-only bootstrap compares both extractors without
refinement; both cross-combinations (old extractor/new refiner and new
extractor/old refiner) are separate ablations.
`baseline-comparison.json` records hashes, sample membership, both metric sets,
and explicit unavailability reasons. A paired image-level bootstrap (2,000 resamples)
reports each geometry delta with a 95% interval and flags significant improvements or
regressions, both for the served (refined) corners and for the coarse extractor alone. Unknown/overlapping baseline training
membership prevents an unbiased improvement claim. That report is required in
new-selection ZIPs; previously completed evaluations are not silently rerun.

Manual previews and up to 20 validation/test gallery samples get four-corner
`*-heatmaps.png` and `*-heatmaps.json` diagnostics. Cyan marks the serving output,
yellow the strongest heatmap cell, red the annotation when available. Relative
heat intensity, normalized entropy and the strongest competing peak outside four
cells are inspection aids, not calibrated confidence. These diagnostics never
change decoding, semantic corner order, acceptance or annotations. Legacy 192px
models explicitly report that heatmaps are unavailable. Files are included in
the existing checksummed diagnostics export; no new buttons are needed.

Regression tests were added but local tests/builds/training are intentionally not
run on the AMD machine. Validate the workflow and compare real validation results
on the NVIDIA machine before claiming any accuracy improvement.

Validation overlays include numbered predicted/annotated corners and boundary
review hints; failure reasons distinguish confidence, geometry, corner and warp
errors. Prior supplied test failures were inspected during recipe design: results
are locked regression checks, not a claim of fresh blind qualification. Baseline
comparisons disclose training overlap and only claim improvement for higher
validation correct-warp coverage without worse mean/p95 error or negative acceptance.

AMP gradient overflows skip the optimizer update and retry the same batch at a
reduced loss scale, up to 16 retries. Logs show each retry and affected parameters;
only successful updates count toward training/learning-check progress. Loss scale
and retry totals are checkpointed. Persistent overflow, non-finite forward loss,
or non-finite gradients without AMP still stop the run. This recovery fix is
retained in recipe 8, including recovery from a learning check interrupted before
its first update. Older recipes remain preview-only compatible.

Inspect any foreign four-corner collection before writing an adapter; unknown
coordinate units, order, EXIF handling, negative labels, grouping, and rights
are never guessed.

```powershell
deckino-training inspect-extraction-dataset `
  --input-root D:\owned-corner-dataset `
  --output D:\owned-corner-dataset\format-report.json

deckino-training prepare-extraction `
  --data-root $env:LOCALAPPDATA\Deckino\data --dataset-version corners-v1 `
  --seed 20260824

deckino-training extraction-smoke `
  --manifest $env:LOCALAPPDATA\Deckino\data\exports\corners-v1\manifest.jsonl `
  --device cuda --cuda-device-index 0 --batch-size 32 --steps 2

deckino-training train-extraction `
  --manifest $env:LOCALAPPDATA\Deckino\data\exports\corners-v1\manifest.jsonl `
  --artifacts-root $env:LOCALAPPDATA\Deckino\data\training\artifacts `
  --model-version extractor-mnv3-geometry-320-recipe8 --device cuda --cuda-device-index 0 `
  --pretrained --batch-size 32 --epochs 150 --workers 4 `
  --learning-rate 3e-4 --seed 20260824
```

CLI preparation also defaults to annotated imports only. Add `--include-synthetic`
to opt in; `--synthetic-per-card 4 --max-full-cards 5000` then controls generation.
Those numeric limits alone no longer enable synthetic data. Use a fresh dataset
version when changing inputs through the CLI; the WPF button handles this automatically.

The Card Extraction page is the supported one-button operator experience. Before
full training, its **real-photo learning check** selects up to 16 positive and eight
negative training photos and attempts to fit them without augmentation in at most
1,000 updates. It requires mean corner error ≤1.5%, ≥95% all-four accuracy within
4%, and ≥95% presence precision/recall when both classes exist. Corner errors are
measured from whichever corner the model counts from: 16 photos are too few to
learn which way up a sideways card is, so orientation accuracy is reported but
judged by full training, whose corner scores count a wrong start corner. Missing classes
are reported. Inference and reloaded predictions must match. A failure stops the
full run and writes loss diagnostics/overlays; its disposable checkpoint never
initializes production training. The CLI equivalent is `extraction-learning-check`
with the same manifest/artifacts/model/device/batch/workers/seed arguments (use a
separate model version ending in `-learning`).

The full action resumes compatible `last.pt`, calibrates on real validation,
evaluates locked real test groups once for the checkpoint, and exports
`deckino-extraction-results-*.zip` plus a compact cross-PC handoff ZIP. It optionally compares the previous model on
the same validation photos and reports known/unknown previous training overlap.
Development targets are mean ≤3%, p95 ≤8%, ≥80% all-four accuracy and ≥90% correct
warp coverage. Qualification requires calibration, accuracy and real-camera test
coverage. From evaluation schema 8, condition tags are diagnostic only. For tagged
conditions with at least three source groups and a positive example, the report flags
recall below 95% or accepted warp success below 90% for review. Earlier evaluations
retain their original results. Previews and export remain available even when
qualification fails. Schema-v2 exports include grouping evidence, split
assignments, dataset metadata/manifest, learning-check report, training history,
selection evidence, thresholds, failure previews and verified SHA-256 checksums.
Source photographs and absolute machine paths are excluded. ONNX, TFLite,
mobile wiring, and automatic label acceptance are deliberately outside this pipeline.

## Move a model to another PC

Train on the NVIDIA machine; use the model on any other Windows PC. Runs travel
through the private Railway bucket (connect it once per PC on **Dataset Sync**).

When an extraction or artwork run finishes on the training PC, the Toolbox
uploads its checksummed bundle to `training-runs/<extraction|artwork>/<model-version>.zip`
in the bucket. Every Toolbox start also uploads the newest finished run of each
kind that the bucket doesn't have yet (an upload that failed, a run that finished
before the bucket was connected, or one trained before runs went through the bucket).

On any other PC, **Model Sync, Training runs** lists every run in the bucket,
newest first, and marks the ones current on that PC. **Pull to this PC** downloads
the run and imports it, which makes it that PC's current model of its kind: Card
Identification and the annotator's corner suggestions use it, and **Build phone
files** exports it.

Import unpacks an extraction run into `data/training/artifacts/<model-version>/`
and writes `data/training/current-extraction.json`; an artwork run writes
`data/training/current-artwork.json`. No GPU is required. Without the bucket, the
headless flags still move ZIPs by hand: `--pack-extraction-handoff [model-version]`,
`--import-extraction <zip>`, `--pack-artwork [model-version]` and `--import-artwork <zip>`.

### Artwork identity model

Import verifies every ZIP checksum, requires `embedding.pt`, the prototype index,
`artwork-thresholds.json` and both reports, and unpacks into a staging folder first.
The index size and vector SHA-256 must match `index-metadata.json`, and the
thresholds must belong to the same checkpoint and dataset as the index. Only then
does it replace `data/training/artifacts/<model-version>/`; an existing folder of
that name is kept as `<model-version>.replaced-<timestamp>`. It writes
`data/training/current-artwork.json` with the prototype count, dataset and
qualification state.

## Export for the Android app

Automatic: `scripts/deckino-android-dev.ps1` calls
`scripts/ensure-extraction-mobile.ps1` before Metro starts. When
`data/training/current-extraction.json` points at a newer model than the App
assets, it runs `export-extraction-mobile` on CPU into
`data/training/mobile/extractor/<model-version>/` and copies the result into
`Deckino.App/assets/models/extractor/`. Later starts are a no-op; pass
`-Force` to `ensure-extraction-mobile.ps1` to re-run the export and copy.

This writes ONNX with ImageNet normalize inside the graph and checks PyTorch vs
ONNX corner parity. TFLite is produced when `onnx2tf` is installed, but current
converters collapse the 80×80 heatmap heads, so the App loads `extractor.onnx`
through ONNX Runtime. Rebuild the Android dev client after copying the model.

The Corner Annotator has an optional **Suggest corners with current model** helper.
It is off by default and starts a persistent CPU worker only while enabled. The
worker loads the newest completed extraction artifact once, proposes four ordered
corners for each newly opened unannotated photo, and never writes images, diagnostics,
or sidecars. Geometrically valid guesses are shown even when production confidence
or ambiguity thresholds would reject them, with an explicit warning. The operator
must review or adjust the points and click **Save & next** before they become training
labels. Manual input cancels pending results, suggested points are one undoable edit,
and stale replies cannot be applied to a later photo.

### Artwork model for the app

**Build phone files** on the Card Embeddings page (or
`deckino-training export-artwork-mobile --artifacts-root data/training/artifacts`)
packs the imported artwork model on CPU into
`data/training/mobile/artwork/<model-version>/`:

- `embedding.onnx`: input `image` [1, 3, 224, 224] RGB in [0, 1] with ImageNet
  normalization inside the graph; output `embedding`, L2-normalized. The export
  fails if ONNX Runtime differs from PyTorch by more than 1e-4.
- `index.float16.bin` (default; `--index-dtype int8` adds `index.scales.f32`,
  `float32` keeps full precision): row-major, little-endian prototype vectors. The
  export fails unless the packed index keeps at least 99.9% top-1 agreement with the
  float32 index on 2,000 near-duplicate queries.
- `labels.json`: an oracle table (id, name) plus one entry per prototype (artwork,
  printing, oracle indices, ambiguous flag).
- `mobile-manifest.json`: the query preprocessing (the extraction
  `recognition_crop_v1` region of the 315x440 rectified card, stretched to 224x224),
  the decision rule and calibrated thresholds, file checksums and parity results.
- `fixture.json` + `fixture-inputs.f32`: two reference inputs with their expected
  embeddings and decisions, plus index-row queries covering oracle collapse and
  ambiguous-artwork rejection. The app's implementation must reproduce them.

The decision matches `recognize-index`: score every prototype by dot product, keep
the best score per oracle, reject an ambiguous artwork (one illustration shared by
several cards), and require both the score and top-2 margin thresholds.

What the app actually ships (`app_files` in the manifest):

- `recognizer.onnx`: the whole recognition as one native graph. Inputs: `frame`,
  the upright camera frame as planar uint8 RGB [1, 3, H, W], and `grid_transform`,
  a 3x3 matrix from the card corners (`recognition_grid_transform`). The graph cuts
  the crop with GridSample, embeds it, scores the float16 index held as a constant
  (`scores = embedding @ index^T`) and returns `top_scores` / `top_prototypes`
  (128) plus `embedding`. The export fails unless the in-graph crop matches the
  float64 reference crop within 1e-4, and the graph plus the app's top-K rule
  (`decide_top_k`) reproduce the full-index decision on the fixture and on 2,000
  noisy index queries.
- `app-labels.json`: oracle ids and names, each prototype's oracle(s), ambiguous
  prototypes (about 2.5 MB instead of the 15 MB `labels.json`).
- `app_decision` stores the independently fitted camera score and runner-up margin.
  Calibration keeps the 0.50 minimum because positive crops cannot establish empty-frame
  safety. Older models default to 0.50 and zero margin. Explicit overrides are available
  with `--app-score-threshold` and `--app-margin-threshold`.

The crop comes straight from the phone's upright 480x640 frame with one homography
and bilinear sampling; `phone_recognition_crop` is the reference, and
`fixture-crop-source.u8` / `fixture-crops.f32` pin it. The app only computes the
3x3 grid transform, which `grid_cases` in the fixture pin. `scripts/ensure-artwork-mobile.ps1` (run by
`scripts/deckino-android-dev.ps1`) exports the current imported model, runs
`Deckino.App/scripts/verify-artwork-model.mjs` - the app's TypeScript must reproduce
the fixture exactly - and copies the three app files into the Expo app.

`deckino-training probe-artwork-camera --training-root data/training` replays the
phone path on every annotated camera photo (shrunk to a 480 px short side and fed to
`recognizer.onnx` with the grid transform from the labelled corners, then the app's
decision; No Card photos give a
card-shaped centre crop) and writes `artifacts/<model-version>/camera-probe/`:
`summary.json` with a score/margin threshold grid, `rows.json`, and a
`camera-probe.html` contact sheet. Re-run it after every new artwork model before
trusting the app threshold.

## Camera evaluation and recognition

Each labeled camera-card folder is named with an oracle ID and contains
`capture.json` plus `normal`, `glare`, `low_light`, `perspective`, and
`alternate` images. The complete set must include foil, borderless, and unusual
layout traits.

```powershell
deckino-training prepare-camera `
  --input-root D:\captures `
  --output-root D:\Deckino\data\training\camera\camera-v1 `
  --dataset-manifest D:\Deckino\data\exports\paper-v3\manifest.jsonl `
  --camera-version camera-v1

deckino-training evaluate `
  --manifest D:\Deckino\data\exports\paper-v3\manifest.jsonl `
  --checkpoint D:\Deckino\data\training\artifacts\mobilenetv3s-512-v3\best.pt `
  --camera-manifest D:\Deckino\data\training\camera\camera-v1\camera-manifest.jsonl `
  --device cuda --batch-size 64 --workers 4

deckino-training recognize `
  --checkpoint D:\Deckino\data\training\artifacts\mobilenetv3s-512-v3\best.pt `
  --image D:\captures\test-card.jpg --device cuda
```

Production evaluation compares `best.pt` and `last.pt`, chooses the stronger
checkpoint (ties prefer `best.pt`), and writes version-checked evaluation and
threshold artifacts. Camera evaluation is intentionally not run in the offline identity phase.
Recognition loads calibrated thresholds and emits either an oracle ID/card name
or a low-confidence rejection. Every CLI command writes structured JSON Lines
to stdout.
