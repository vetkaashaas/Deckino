from __future__ import annotations

import contextlib
import hashlib
import json
import math
import os
import random
import sqlite3
import time
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Iterable, Sequence

import numpy as np
import torch
from PIL import Image, ImageDraw, ImageEnhance, ImageFilter, UnidentifiedImageError
from torch import Tensor
from torch import nn
from torch.utils.data import DataLoader, Dataset
from torchvision.transforms import functional as TF

from .camera_augmentation import (AUGMENTATION_RECIPES, CAMERA_REAL_RECIPE, CAMERA_RETRIEVAL_RECIPE,
                                  DEFAULT_RECIPE, LEGACY_RECIPE,
                                  CameraDegradation, gpu_color_jitter, gpu_random_erasing)
from .events import TrainingTimer, emit
from .model import (
    CARD_ART_BOX,
    IMAGE_SIZE,
    NORMALIZE_MEAN,
    NORMALIZE_STD,
    ArcMarginProduct,
    EmbeddingNetwork,
    build_train_transform,
    camera_framing,
    crop_card_art,
    enable_cuda_tf32,
    hardlink_or_copy,
)

# v5: references are Scryfall's full-card image of each face, cut with the phone's recognition box.
ARTWORK_MANIFEST_SCHEMA_VERSION = 5
ARTWORK_ARTIFACT_SCHEMA_VERSION = 5
INDEX_SCHEMA_VERSION = 1
STRICT_TOP1 = 0.995
STRICT_TOP5 = 0.999
STRICT_PRECISION = 0.999
STRICT_COVERAGE = 0.95


@dataclass(frozen=True)
class ArtworkRecord:
    dataset_version: str
    image_path: str
    artwork_id: str
    illustration_id: str | None
    oracle_id: str
    oracle_ids: list[str]
    oracle_names: dict[str, str]
    printing_id: str
    card_name: str
    category: str
    role: str
    view_profile: str
    view_seed: int
    input_kind: str = "card"
    face_index: int = 0


def _hash(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def _seed(value: str) -> int:
    return int(_hash(value)[:15], 16)


def _write_json(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )


def _write_jsonl(path: Path, values: Iterable[object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as stream:
        for value in values:
            stream.write(json.dumps(value, ensure_ascii=False, sort_keys=True))
            stream.write("\n")


def _category(name: str, type_line: str | None) -> str:
    if name in {"Plains", "Island", "Swamp", "Mountain", "Forest", "Wastes"}:
        return "basic_land"
    if type_line and "token" in type_line.casefold():
        return "token"
    return "card"


def prepare_artwork_dataset(data_root: Path, dataset_version: str) -> dict[str, Any]:
    data_root = data_root.resolve()
    connection = sqlite3.connect(data_root / "deckino.db")
    connection.row_factory = sqlite3.Row
    try:
        columns = {row[1] for row in connection.execute("PRAGMA table_info(cards)")}
        required = {"oracle_id", "illustration_id", "is_paper"}
        missing = required - columns
        if missing:
            raise ValueError(
                "Database is missing " + ", ".join(f"cards.{item}" for item in sorted(missing))
                + "; run the Deckino Toolbox and complete Scryfall Sync"
            )
        eligibility = connection.execute(
            """
            SELECT
              SUM(CASE WHEN is_paper = 1 THEN 1 ELSE 0 END) AS paper_rows,
              SUM(CASE WHEN is_paper = 1 AND oracle_id IS NULL THEN 1 ELSE 0 END) AS missing_oracle,
              SUM(CASE WHEN is_paper = 1 AND NOT EXISTS (
                        SELECT 1 FROM card_images i WHERE i.scryfall_id = cards.scryfall_id
                      ) THEN 1 ELSE 0 END) AS missing_card_image,
              (SELECT COUNT(*) FROM card_images i JOIN cards c ON c.scryfall_id = i.scryfall_id
               WHERE c.is_paper = 1 AND c.oracle_id IS NOT NULL
                 AND (i.status <> 'downloaded' OR i.file_path IS NULL)) AS incomplete_download
            FROM cards
            """
        ).fetchone()
        # One row per printed face: a double-faced card is recognised from either side.
        rows = connection.execute(
            """
            SELECT c.scryfall_id, c.oracle_id, i.illustration_id, i.face_index, c.name,
                   o.type_line, i.file_path
            FROM card_images i
            JOIN cards c ON c.scryfall_id = i.scryfall_id
            LEFT JOIN oracle_cards o ON o.oracle_id = c.oracle_id
            WHERE c.is_paper = 1 AND c.oracle_id IS NOT NULL
              -- Art Series cards ("Name // Name") reuse a real card's artwork under their own oracle, which made
              -- that artwork ambiguous and every scan of it rejected.
              AND COALESCE(c.layout, '') <> 'art_series'
              AND i.status = 'downloaded' AND i.file_path IS NOT NULL
            ORDER BY COALESCE(i.illustration_id, c.scryfall_id), c.scryfall_id, i.face_index
            """
        ).fetchall()
    finally:
        connection.close()

    eligible: dict[str, sqlite3.Row] = {}
    fallback_ids: list[str] = []
    excluded_missing = 0
    excluded_corrupt = 0
    artwork_oracles: dict[str, set[str]] = defaultdict(set)
    artwork_names: dict[str, dict[str, str]] = defaultdict(dict)
    from .artwork_real_photos import face_artwork_id
    # Deduplicate paths and verify images concurrently (libjpeg header verify releases the GIL),
    # then aggregate in exact SQL row order for deterministic manifest & conflict resolution.
    unique_paths = list(dict.fromkeys(row["file_path"] for row in rows))

    def _check_path(relative_path: str) -> tuple[str, str]:
        source = data_root / relative_path
        if not source.is_file():
            return relative_path, "missing"
        try:
            with Image.open(source) as image:
                image.verify()
        except (OSError, UnidentifiedImageError):
            return relative_path, "corrupt"
        return relative_path, "ok"

    if len(unique_paths) > 8:
        with ThreadPoolExecutor(max_workers=8) as pool:
            path_status = dict(pool.map(_check_path, unique_paths))
    else:
        path_status = dict(_check_path(path) for path in unique_paths)

    for index, row in enumerate(rows, start=1):
        status = path_status[row["file_path"]]
        if status == "missing":
            excluded_missing += 1
            continue
        if status == "corrupt":
            excluded_corrupt += 1
            continue
        artwork_id = face_artwork_id(row["illustration_id"], row["scryfall_id"], row["face_index"])
        if row["illustration_id"] is None:
            fallback_ids.append(artwork_id)
        artwork_oracles[artwork_id].add(row["oracle_id"])
        artwork_names[artwork_id][row["oracle_id"]] = row["name"]
        eligible.setdefault(artwork_id, row)
        if index % 500 == 0 or index == len(rows):
            emit(
                "prepare_artwork_progress",
                scanned=index,
                total=len(rows),
                artworks=len(eligible),
                missing=excluded_missing,
                corrupt=excluded_corrupt,
            )
    conflicts = {key: sorted(value) for key, value in artwork_oracles.items() if len(value) > 1}
    if len(eligible) < 2:
        raise ValueError("Fewer than two artwork identities are eligible")

    records: list[ArtworkRecord] = []
    labels: list[dict[str, Any]] = []
    roles = (
        ("prototype", "clean"),
        ("calibration", "medium"),
        ("test", "mild"),
        ("test", "medium"),
        ("diagnostic", "severe"),
    )
    for artwork_index, artwork_id in enumerate(sorted(eligible, key=_hash)):
        row = eligible[artwork_id]
        oracle_ids = sorted(artwork_oracles[artwork_id])
        relative = Path(row["file_path"]).as_posix()
        category = _category(row["name"], row["type_line"])
        labels.append(
            {
                "index": artwork_index,
                "artwork_id": artwork_id,
                "illustration_id": row["illustration_id"],
                "oracle_id": row["oracle_id"],
                "oracle_ids": oracle_ids,
                "oracle_names": artwork_names[artwork_id],
                "ambiguous": len(oracle_ids) > 1,
                "printing_id": row["scryfall_id"],
                "face_index": row["face_index"],
                "card_name": row["name"],
                "category": category,
            }
        )
        artwork_roles = (("prototype", "clean"),) if len(oracle_ids) > 1 else roles
        for role, profile in artwork_roles:
            records.append(
                ArtworkRecord(
                    dataset_version=dataset_version,
                    image_path=relative,
                    artwork_id=artwork_id,
                    illustration_id=row["illustration_id"],
                    oracle_id=row["oracle_id"],
                    oracle_ids=oracle_ids,
                    oracle_names=artwork_names[artwork_id],
                    printing_id=row["scryfall_id"],
                    card_name=row["name"],
                    category=category,
                    role=role,
                    view_profile=profile,
                    view_seed=_seed(f"{artwork_id}:{role}:{profile}"),
                    input_kind="card",
                    face_index=row["face_index"],
                )
            )
    records.sort(key=lambda item: (_hash(item.artwork_id), item.role, item.view_profile))
    root = data_root / "exports" / dataset_version
    metadata = {
        "schema_version": ARTWORK_MANIFEST_SCHEMA_VERSION,
        "dataset_version": dataset_version,
        "image_root": "../..",
        "artworks": len(labels),
        "oracle_cards": len({oracle_id for item in labels for oracle_id in item["oracle_ids"]}),
        "records": len(records),
        "roles": dict(Counter(item.role for item in records)),
    }
    report = {
        **metadata,
        "fallback_artwork_ids": len(fallback_ids),
        "fallback_examples": fallback_ids[:100],
        "excluded_missing": excluded_missing,
        "excluded_corrupt": excluded_corrupt,
        "paper_printings_scanned": int(eligibility["paper_rows"] or 0),
        "excluded_missing_oracle": int(eligibility["missing_oracle"] or 0),
        "excluded_missing_card_image": int(eligibility["missing_card_image"] or 0),
        "excluded_incomplete_download": int(eligibility["incomplete_download"] or 0),
        "ambiguous_illustrations": len(conflicts),
        "ambiguous_oracle_mappings": sum(len(value) for value in conflicts.values()),
        "ambiguous_examples": [
            {"artwork_id": artwork_id, "oracle_ids": oracle_ids}
            for artwork_id, oracle_ids in sorted(conflicts.items())[:100]
        ],
    }
    _write_json(root / "metadata.json", metadata)
    _write_json(root / "labels.json", {**metadata, "labels": labels})
    _write_json(root / "report.json", report)
    # The manifest is the workflow completion marker, so publish it last.
    _write_jsonl(root / "manifest.jsonl", (asdict(item) for item in records))
    emit("artwork_dataset_prepared", **report)
    return report


def read_artwork_manifest(path: Path) -> tuple[list[ArtworkRecord], Path]:
    metadata_path = path.parent / "metadata.json"
    if not metadata_path.is_file():
        raise ValueError("Artwork manifest metadata is missing")
    metadata = json.loads(metadata_path.read_text(encoding="utf-8"))
    if metadata.get("schema_version") != ARTWORK_MANIFEST_SCHEMA_VERSION:
        raise ValueError(f"Artwork manifests require schema v{ARTWORK_MANIFEST_SCHEMA_VERSION}; prepare the dataset again")
    root = (path.parent / metadata["image_root"]).resolve()
    records: list[ArtworkRecord] = []
    with path.open("r", encoding="utf-8") as stream:
        for line in stream:
            if line.strip():
                records.append(ArtworkRecord(**json.loads(line)))
    if not records or any(item.dataset_version != metadata["dataset_version"] for item in records):
        raise ValueError("Artwork manifest is empty or version-inconsistent")
    return records, root


# Recognition boxes already cut from the scans, under the data root (~5 GB). Scryfall's scans are progressive JPEGs,
# ~10x slower to read than the box saved on its own, and training reads every one every epoch. Named after the box and
# size, so changing either starts a new cache.
ART_CROP_SIDE = 256
ART_CROP_CACHE = f"art-crops/{'-'.join(map(str, CARD_ART_BOX))}-{ART_CROP_SIDE}"


def _reference(root: Path, record: ArtworkRecord, verified_cache: set[str] | None = None) -> Image.Image:
    """A manifest image as the phone sees that card: the recognition box of the full card."""
    cache_key = f"{record.input_kind}:{record.image_path}"
    cached = root / ART_CROP_CACHE / record.input_kind / record.image_path
    if verified_cache is not None and cache_key in verified_cache:
        try:
            with Image.open(cached) as image:
                image.load()
                return image.copy() if image.mode == "RGB" else image.convert("RGB")
        except (OSError, ValueError):
            verified_cache.discard(cache_key)
    source_path = root / record.image_path
    with contextlib.suppress(OSError, ValueError):
        # A scan downloaded again since its box was cut is cut again.
        if cached.stat().st_mtime >= source_path.stat().st_mtime:
            with Image.open(cached) as image:
                image.load()
                if verified_cache is not None:
                    verified_cache.add(cache_key)
                return image.copy() if image.mode == "RGB" else image.convert("RGB")
    with Image.open(source_path) as source:
        image = crop_card_art(source if source.mode == "RGB" else source.convert("RGB"), record.input_kind)
    # Every use resizes it to IMAGE_SIZE, so a short side of 256 loses nothing and halves the disk and the decode.
    scale = ART_CROP_SIDE / min(image.size)
    if scale < 1:
        image = image.resize((round(image.width * scale), round(image.height * scale)), Image.Resampling.LANCZOS)
    temporary = cached.with_name(f"{cached.name}.{os.getpid()}.tmp")
    # Only a cache: a full or read-only disk leaves training on the slow path.
    with contextlib.suppress(OSError):
        cached.parent.mkdir(parents=True, exist_ok=True)
        # Full-resolution colour: at its default 4:2:0, PIL blurs the colour of saturated art.
        image.save(temporary, "JPEG", quality=95, subsampling=0)
        temporary.replace(cached)
        if verified_cache is not None:
            verified_cache.add(cache_key)
    with contextlib.suppress(OSError):
        temporary.unlink(missing_ok=True)
    return image


def _view_image_from_resized(image: Image.Image, profile: str, seed: int) -> Image.Image:
    if profile != "clean":
        rng = random.Random(seed)
        strength = {"mild": 0.45, "medium": 0.8, "severe": 1.25}[profile]
        image = ImageEnhance.Brightness(image).enhance(1.0 + rng.uniform(-0.18, 0.18) * strength)
        image = ImageEnhance.Contrast(image).enhance(1.0 + rng.uniform(-0.16, 0.16) * strength)
        image = ImageEnhance.Color(image).enhance(1.0 + rng.uniform(-0.12, 0.12) * strength)
        if rng.random() < 0.65:
            image = image.filter(ImageFilter.GaussianBlur(rng.uniform(0.15, 0.8) * strength))
        angle = rng.uniform(-3.0, 3.0) * strength
        image = image.rotate(angle, resample=Image.Resampling.BICUBIC)
        if rng.random() < 0.55:
            band = max(2, int(IMAGE_SIZE * rng.uniform(0.03, 0.10) * strength))
            left = rng.randrange(-band, IMAGE_SIZE)
            opacity = int(255 * rng.uniform(0.08, 0.25))
            x0, x1 = max(0, left), min(IMAGE_SIZE, left + band)
            if x1 > x0:
                strip_w = x1 - x0
                strip = image.crop((x0, 0, x1, IMAGE_SIZE))
                blended = Image.composite(
                    Image.new("RGB", (strip_w, IMAGE_SIZE), "white"),
                    strip,
                    Image.new("L", (strip_w, IMAGE_SIZE), opacity),
                )
                image = image.copy()
                image.paste(blended, (x0, 0))
    return image


def _view(image: Image.Image, profile: str, seed: int) -> Tensor:
    resized = image.convert("RGB").resize((IMAGE_SIZE, IMAGE_SIZE), Image.Resampling.BICUBIC)
    processed = _view_image_from_resized(resized, profile, seed)
    tensor = TF.to_tensor(processed)
    return TF.normalize(tensor, NORMALIZE_MEAN, NORMALIZE_STD)


class ArtworkViewDataset(Dataset[tuple[Tensor, int]]):
    def __init__(self, root: Path, records: Sequence[ArtworkRecord], oracle_indices: dict[str, int]):
        self.root = root
        self.records = list(records)
        self.oracle_indices = oracle_indices

    def __len__(self) -> int:
        return len(self.records)

    def __getitem__(self, index: int) -> tuple[Tensor, int]:
        record = self.records[index]
        tensor = _view(_reference(self.root, record), record.view_profile, record.view_seed)
        return tensor, self.oracle_indices[record.oracle_id]


def _eval_view_params(profile: str, seed: int) -> tuple[float, float, float, float, float, int, int, float]:
    """Deterministic view parameters matching _view_image_from_resized's exact RNG draw sequence."""
    if profile == "clean":
        return 1.0, 1.0, 1.0, 0.0, 0.0, 0, 0, 0.0
    rng = random.Random(seed)
    strength = {"mild": 0.45, "medium": 0.8, "severe": 1.25}[profile]
    brightness = 1.0 + rng.uniform(-0.18, 0.18) * strength
    contrast = 1.0 + rng.uniform(-0.16, 0.16) * strength
    color = 1.0 + rng.uniform(-0.12, 0.12) * strength
    blur_sigma = (rng.uniform(0.15, 0.8) * strength) if rng.random() < 0.65 else 0.0
    angle = rng.uniform(-3.0, 3.0) * strength
    x0, x1, alpha = 0, 0, 0.0
    if rng.random() < 0.55:
        band = max(2, int(IMAGE_SIZE * rng.uniform(0.03, 0.10) * strength))
        left = rng.randrange(-band, IMAGE_SIZE)
        opacity = int(255 * rng.uniform(0.08, 0.25))
        x0, x1 = max(0, left), min(IMAGE_SIZE, left + band)
        if x1 > x0:
            alpha = opacity / 255.0
    return brightness, contrast, color, blur_sigma, angle, x0, x1, alpha


def _apply_eval_views_gpu(
    base_f32: Tensor,
    params: Sequence[tuple[float, float, float, float, float, int, int, float]],
) -> Tensor:
    """Apply deterministic eval/index views (brightness, contrast, color, blur, bicubic rotate, glare) on GPU.

    ``base_f32`` is [N, 3, H, W] float32 in [0, 1] matching one view per entry in ``params``.
    """
    from .camera_augmentation import _convolve_separable_gaussian, _get_luma_vec

    count, _, height, width = base_f32.shape
    if count == 0:
        return base_f32
    device = base_f32.device
    p = torch.tensor(params, dtype=torch.float32, device=device)
    brightness = p[:, 0].view(count, 1, 1, 1)
    contrast = p[:, 1].view(count, 1, 1, 1)
    color = p[:, 2].view(count, 1, 1, 1)
    blur_sigma = p[:, 3]
    angle_deg = p[:, 4]
    x0 = p[:, 5].view(count, 1, 1, 1)
    x1 = p[:, 6].view(count, 1, 1, 1)
    glare_alpha = p[:, 7].view(count, 1, 1, 1)

    luma_w = _get_luma_vec(device, torch.float32)
    x = (base_f32 * brightness).clamp(0.0, 1.0)
    luma = (x * luma_w).sum(dim=1, keepdim=True)
    mean_luma = luma.mean(dim=(2, 3), keepdim=True)
    x = (mean_luma + (x - mean_luma) * contrast).clamp(0.0, 1.0)
    luma = (x * luma_w).sum(dim=1, keepdim=True)
    x = (luma + (x - luma) * color).clamp(0.0, 1.0)

    # Max blur_sigma across mild/medium/severe is 0.8 * 1.25 = 1.0 (3*sigma = 3.0 -> kernel_size=9 is exact).
    blur_idx = torch.tensor([i for i, row in enumerate(params) if row[3] > 0.0], dtype=torch.long)
    if len(blur_idx):
        blur_idx = blur_idx.to(device, non_blocking=True)
        x[blur_idx] = _convolve_separable_gaussian(x[blur_idx], blur_sigma[blur_idx].view(-1, 1, 1, 1), kernel_size=9)

    rot_idx = torch.tensor([i for i, row in enumerate(params) if row[4] != 0.0], dtype=torch.long)
    if len(rot_idx):
        rot_idx = rot_idx.to(device, non_blocking=True)
        # PIL.Image.rotate(+angle) rotates counter-clockwise in screen coords (y down).
        # Output pixel (x', y') samples input (x'*cos - y'*sin, x'*sin + y'*cos).
        rad = angle_deg[rot_idx] * (math.pi / 180.0)
        cos_a = rad.cos()
        sin_a = rad.sin()
        zeros = torch.zeros_like(cos_a)
        theta = torch.stack((
            torch.stack((cos_a, -sin_a, zeros), dim=-1),
            torch.stack((sin_a, cos_a, zeros), dim=-1),
        ), dim=1)
        grid = nn.functional.affine_grid(theta, x[rot_idx].size(), align_corners=False)
        x[rot_idx] = nn.functional.grid_sample(
            x[rot_idx], grid, mode="bicubic", padding_mode="zeros", align_corners=False
        ).clamp(0.0, 1.0)

    glare_idx = torch.tensor([i for i, row in enumerate(params) if row[7] > 0.0], dtype=torch.long)
    if len(glare_idx):
        glare_idx = glare_idx.to(device, non_blocking=True)
        cols = torch.arange(width, device=device, dtype=torch.float32).view(1, 1, 1, width)
        mask = (cols >= x0[glare_idx]) & (cols < x1[glare_idx])
        alpha_sub = torch.where(mask, glare_alpha[glare_idx], torch.zeros((), device=device))
        x[glare_idx] = x[glare_idx] * (1.0 - alpha_sub) + alpha_sub

    return x


class _GroupedArtworkViewDataset(Dataset[tuple[Tensor, list[tuple[int, str, int]]]]):
    """Group evaluation views by source image so each artwork is opened and resized once,
    returning ONE compact uint8 base image per artwork (view synthesis runs batched on GPU)."""

    def __init__(self, root: Path, groups: Sequence[list[tuple[int, ArtworkRecord]]]) -> None:
        self.root = root
        self.groups = list(groups)
        self._verified_cache: set[str] = set()

    def __len__(self) -> int:
        return len(self.groups)

    def __getitem__(self, index: int) -> tuple[Tensor, list[tuple[int, str, int]]]:
        group = self.groups[index]
        source = _reference(self.root, group[0][1], self._verified_cache)
        resized = (source if source.mode == "RGB" else source.convert("RGB")).resize(
            (IMAGE_SIZE, IMAGE_SIZE), Image.Resampling.BICUBIC
        )
        return TF.pil_to_tensor(resized), [(orig_idx, rec.view_profile, rec.view_seed) for orig_idx, rec in group]


def _collate_grouped_views(
    batch: list[tuple[Tensor, list[tuple[int, str, int]]]],
) -> tuple[Tensor, list[int], list[int], list[tuple[float, float, float, float, float, int, int, float]]]:
    bases = torch.stack([item[0] for item in batch], dim=0)
    base_indices: list[int] = []
    orig_indices: list[int] = []
    params: list[tuple[float, float, float, float, float, int, int, float]] = []
    for base_pos, (_, specs) in enumerate(batch):
        for orig_idx, profile, seed in specs:
            base_indices.append(base_pos)
            orig_indices.append(orig_idx)
            params.append(_eval_view_params(profile, seed))
    return bases, base_indices, orig_indices, params


def _load_embedding(checkpoint_path: Path, device: torch.device) -> tuple[dict[str, Any], EmbeddingNetwork]:
    checkpoint = torch.load(checkpoint_path, map_location="cpu", weights_only=False)
    schema = int(checkpoint.get("artifact_schema_version", 0))
    if schema not in {3, 4, 5}:
        raise ValueError("Prototype indexing supports checkpoint schema v3 to v5")
    config = checkpoint["config"]
    model = EmbeddingNetwork(int(config["embedding_dim"]), pretrained=False)
    model.load_state_dict(checkpoint["model_state"])
    model.to(device).eval()
    return checkpoint, model


def _device(name: str, cuda_index: int | None) -> torch.device:
    if name == "cpu":
        return torch.device("cpu")
    if name == "auto" and not torch.cuda.is_available():
        return torch.device("cpu")
    if not torch.cuda.is_available():
        raise RuntimeError("CUDA is not available")
    index = 0 if cuda_index is None else cuda_index
    torch.cuda.set_device(index)
    return torch.device("cuda", index)


class PrototypeViewsDataset(Dataset[Tensor]):
    """A prototype's resized base uint8 image; its 4 mild views are synthesized batched on GPU."""

    def __init__(self, root: Path, records: Sequence[ArtworkRecord]) -> None:
        self.root = root
        self.records = list(records)
        self._verified_cache: set[str] = set()

    def __len__(self) -> int:
        return len(self.records)

    def __getitem__(self, index: int) -> Tensor:
        record = self.records[index]
        image = _reference(self.root, record, self._verified_cache)
        resized = (image if image.mode == "RGB" else image.convert("RGB")).resize(
            (IMAGE_SIZE, IMAGE_SIZE), Image.Resampling.BICUBIC
        )
        return TF.pil_to_tensor(resized)


class PairedArtworkDataset(Dataset[tuple[Tensor, Tensor, int]]):
    def __init__(self, root: Path, records: Sequence[ArtworkRecord], augmentation: str = LEGACY_RECIPE,
                 gpu_color_jitter: bool = False) -> None:
        self.root = root
        self.records = list(records)
        self._verified_cache: set[str] = set()
        # Camera recipes leave their damage to CameraDegradation, batched on the training device.
        self.transform = (
            build_train_transform(augmentation)
            if augmentation == LEGACY_RECIPE
            else camera_framing(include_color_jitter=not gpu_color_jitter)
        )

    def __len__(self) -> int:
        return len(self.records)

    def __getitem__(self, index: int) -> tuple[Tensor, Tensor, int]:
        image = _reference(self.root, self.records[index], self._verified_cache)
        return self.transform(image), self.transform(image), index


# Real photo pairs in every batch of the camera-real-v1 recipe: an eighth of the batch (at least one pair, at most
# four), so the scans of every artwork the model must know always fill most of it.
REAL_PAIRS_PER_BATCH = 4


def _real_pairs(batch_size: int) -> int:
    return max(1, min(REAL_PAIRS_PER_BATCH, batch_size // 16))


def _real_training_photos(root: Path, prototypes: Sequence[ArtworkRecord], record_path: Path,
                          resuming: bool, real_pairs: int) -> tuple[list[Any], Tensor]:
    """Labelled camera photos of the training cards, and each photo's class.

    A label names the exact printing but not the side photographed, so a photo's candidates are that printing's
    faces; training picks the face nearest both views. Single-faced printings have one candidate.
    """
    from .artwork_benchmark import benchmark_oracles
    from .artwork_real_photos import RealPhoto, load_real_photos
    classes = {item.artwork_id: index for index, item in enumerate(prototypes)}
    benchmarked = benchmark_oracles(root)
    if resuming and record_path.is_file():
        # A resumed run keeps the photos it started with, even if more were labelled meanwhile, minus cards
        # moved into the model benchmark since, and minus photos recorded before labels named the printing.
        labelled = [RealPhoto(root / item["image"], tuple(tuple(point) for point in item["corners"]), item["oracle_id"],
                              tuple(item.get("artwork_ids") or [item.get("artwork_id", "")]))
                    for item in json.loads(record_path.read_text(encoding="utf-8"))]
        held_out = [photo for photo in labelled if photo.oracle_id.lower() in benchmarked]
        photos = [photo for photo in labelled if photo.oracle_id.lower() not in benchmarked
                  and any(artwork in classes for artwork in photo.artwork_ids) and photo.image_path.is_file()]
    else:
        labelled = load_real_photos(root)
        held_out = [photo for photo in labelled if photo.oracle_id.lower() in benchmarked]
        photos = [photo for photo in labelled if photo.oracle_id.lower() not in benchmarked
                  and any(artwork in classes for artwork in photo.artwork_ids)]
        _write_json(record_path, [{"image": photo.image_path.relative_to(root).as_posix(),
                                   "corners": [list(point) for point in photo.corners], "oracle_id": photo.oracle_id,
                                   "artwork_ids": list(photo.artwork_ids)}
                                  for photo in photos])
    if len(photos) < real_pairs:
        raise ValueError(
            f"camera-real-v1 found {len(photos)} labelled camera photos to train on; label photos on the Card "
            "Identification page and sync the camera dataset to this computer first")
    # Rows are padded by repeating a candidate, which leaves the nearest-candidate choice unchanged.
    candidates = [[classes[artwork] for artwork in photo.artwork_ids if artwork in classes] for photo in photos]
    width = max((len(row) for row in candidates), default=1)
    matrix = torch.tensor([row + row[:1] * (width - len(row)) for row in candidates])
    emit("artwork_real_photos", labelled=len(labelled), training=len(photos), held_out=len(held_out),
         not_in_catalog=len(labelled) - len(held_out) - len(photos),
         cards=len({photo.oracle_id for photo in photos}))
    return photos, matrix


@torch.no_grad()
def _real_targets(embeddings: Tensor, candidates: Tensor, weights: Tensor) -> Tensor:
    """The class of each real photo pair: its card's artwork whose class centre is nearest both views."""
    pairs = candidates.shape[0]
    query = embeddings[:pairs] + embeddings[pairs:]
    # Normalize only the candidate rows of the ArcFace weights, not every class.
    centers = nn.functional.normalize(weights[candidates], dim=-1)
    scores = torch.einsum("pkd,pd->pk", centers, query)
    chosen = candidates.gather(1, scores.argmax(1, keepdim=True)).squeeze(1)
    return torch.cat((chosen, chosen))


def _endless(loader: DataLoader) -> Iterable[Any]:
    while True:
        yield from loader


def _supervised_contrastive_loss(embeddings: Tensor, labels: Tensor, temperature: float) -> Tensor:
    similarities = embeddings @ embeddings.T / temperature
    diagonal = torch.eye(embeddings.shape[0], dtype=torch.bool, device=embeddings.device)
    positives = labels.unsqueeze(0).eq(labels.unsqueeze(1)) & ~diagonal
    logits = similarities.masked_fill(diagonal, -torch.inf)
    log_probabilities = logits - torch.logsumexp(logits, dim=1, keepdim=True)
    return -(log_probabilities.masked_fill(~positives, 0).sum(dim=1) / positives.sum(dim=1)).mean()


def _build_artwork_checkpoint_payload(
    model: EmbeddingNetwork,
    head: ArcMarginProduct,
    optimizer: torch.optim.Optimizer,
    scheduler: torch.optim.lr_scheduler.LRScheduler,
    config: dict[str, Any],
    epoch: int,
    best_loss: float,
    best_epoch: int,
    epochs_without_improvement: int,
) -> dict[str, Any]:
    def cpu_backed(value: Any) -> Any:
        if isinstance(value, Tensor):
            return value.detach().cpu().clone()
        if isinstance(value, dict):
            return {key: cpu_backed(item) for key, item in value.items()}
        if isinstance(value, list):
            return [cpu_backed(item) for item in value]
        if isinstance(value, tuple):
            return tuple(cpu_backed(item) for item in value)
        return value

    return {
        "artifact_schema_version": ARTWORK_ARTIFACT_SCHEMA_VERSION,
        "identity_key": "artwork_id",
        "dataset_version": config["dataset_version"],
        "model_version": config["model_version"],
        "completed_epoch": epoch,
        "best_loss": best_loss,
        "best_epoch": best_epoch,
        "epochs_without_improvement": epochs_without_improvement,
        "model_state": {key: value.detach().cpu().clone() for key, value in model.state_dict().items()},
        "head_state": {key: value.detach().cpu().clone() for key, value in head.state_dict().items()},
        "optimizer_state": cpu_backed(optimizer.state_dict()),
        "scheduler_state": scheduler.state_dict(),
        "config": config,
    }


def _write_artwork_checkpoint_payload(payload: dict[str, Any], path: Path, best_path: Path | None = None) -> None:
    temporary = path.with_suffix(path.suffix + ".tmp")
    torch.save(payload, temporary)
    temporary.replace(path)
    if best_path is not None:
        hardlink_or_copy(path, best_path)


def _save_artwork_checkpoint(
    path: Path,
    model: EmbeddingNetwork,
    head: ArcMarginProduct,
    optimizer: torch.optim.Optimizer,
    scheduler: torch.optim.lr_scheduler.LRScheduler,
    config: dict[str, Any],
    epoch: int,
    best_loss: float,
    best_epoch: int,
    epochs_without_improvement: int,
) -> None:
    payload = _build_artwork_checkpoint_payload(
        model, head, optimizer, scheduler, config, epoch, best_loss, best_epoch, epochs_without_improvement
    )
    _write_artwork_checkpoint_payload(payload, path)


def train_artwork(
    manifest_path: Path,
    artifacts_root: Path,
    model_version: str,
    epochs: int,
    batch_size: int,
    learning_rate: float,
    workers: int,
    embedding_dim: int,
    pretrained: bool,
    resume_path: Path | None,
    device_name: str,
    seed: int,
    cuda_device_index: int | None,
    augmentation: str = DEFAULT_RECIPE,
) -> dict[str, Any]:
    if epochs < 1 or batch_size < 2:
        raise ValueError("epochs must be positive and paired artwork batch size must be at least two")
    if augmentation not in AUGMENTATION_RECIPES:
        raise ValueError(f"Augmentation must be one of {AUGMENTATION_RECIPES}")
    retrieval = augmentation == CAMERA_RETRIEVAL_RECIPE
    if (retrieval or augmentation == CAMERA_REAL_RECIPE) and batch_size < 4:
        # One scan pair and one real pair is the smallest batch that still holds both.
        raise ValueError(f"{augmentation} needs a batch size of at least 4")
    torch.manual_seed(seed)
    random.seed(seed)
    np.random.seed(seed)
    records, root = read_artwork_manifest(manifest_path)
    prototypes = [item for item in records if item.role == "prototype"]
    device = _device(device_name, cuda_device_index)
    enable_cuda_tf32(device)
    real_pairs = _real_pairs(batch_size)
    best_retrieval = ()
    negatives = {}
    scan_plan, photo_plan = [], []
    references = {}
    if retrieval:
        from .artwork_camera_training import camera_split, plan_batches, validation_run
        split, real_photos = camera_split(root, prototypes)
        real_pairs = min(len(real_photos), 8, max(1, batch_size // 8))
        classes = {p.artwork_id: i for i, p in enumerate(prototypes)}
        references = {p.artwork_id: i for i, p in enumerate(prototypes) if len(p.oracle_ids) == 1}
        candidates = [[classes[key] for key in p.artwork_ids
                       if key in classes and p.oracle_id in prototypes[classes[key]].oracle_ids] for p in real_photos]
        width = max(map(len, candidates))
        real_candidates = torch.tensor([row + row[:1] * (width - len(row)) for row in candidates])
        emit("artwork_real_photos", training=len(real_photos), validation=len(split.validation),
             calibration=len(split.calibration), held_out=split.excluded, fingerprint=split.fingerprint)
    elif augmentation == CAMERA_REAL_RECIPE:
        real_photos, real_candidates = _real_training_photos(
            root, prototypes, artifacts_root / model_version / "real-photos.json", resume_path is not None, real_pairs)
    else:
        real_photos, real_candidates = [], None
    # ponytail: no channels-last or cudnn.benchmark: with torch 2.4 / CUDA 11.8 they made epochs ~40% slower on the
    # laptop's RTX 4070 (405-429 s against 288 s, 2026-11-17); retry them after a torch/CUDA upgrade.
    model = EmbeddingNetwork(embedding_dim, pretrained=pretrained).to(device)
    head = ArcMarginProduct(embedding_dim, len(prototypes)).to(device)
    optimizer = torch.optim.AdamW(
        list(model.parameters()) + list(head.parameters()), lr=learning_rate, weight_decay=1e-4,
        fused=(device.type == "cuda"),
    )
    scheduler = torch.optim.lr_scheduler.CosineAnnealingLR(optimizer, T_max=max(1, epochs))
    start_epoch = 0
    best_loss = math.inf
    best_epoch = 0
    epochs_without_improvement = 0
    config = {
        "dataset_version": records[0].dataset_version,
        "model_version": model_version,
        "embedding_dim": embedding_dim,
        "artwork_classes": len(prototypes),
        "batch_size": batch_size,
        "learning_rate": learning_rate,
        "workers": workers,
        "seed": seed,
        "pretrained": pretrained,
        "arcface_margin": 0.35,
        "contrastive_weight": 0.2,
        "contrastive_temperature": 0.07,
        # Which training-view recipe produced this model (camera_augmentation.py).
        "augmentation": augmentation,
        "real_photos": len(real_photos),
        "real_photo_pairs_per_batch": real_pairs if real_photos else 0,
        # Real pairs take scan pairs' places, so an epoch over the scans takes more steps.
        "scan_pairs_per_batch": max(1, batch_size // 2 - (real_pairs if real_photos else 0)),
    }
    if retrieval:
        config.update(camera_split=split.fingerprint, validation_photos=len(split.validation),
                      calibration_photos=len(split.calibration), selection="camera-retrieval")
    if resume_path is not None:
        checkpoint = torch.load(resume_path, map_location="cpu", weights_only=False)
        if checkpoint.get("artifact_schema_version") != ARTWORK_ARTIFACT_SCHEMA_VERSION:
            raise ValueError(f"Artwork training can only resume artifact schema v{ARTWORK_ARTIFACT_SCHEMA_VERSION} checkpoints")
        if checkpoint.get("identity_key") != "artwork_id":
            raise ValueError("Checkpoint identity key is not artwork_id")
        if checkpoint.get("dataset_version") != config["dataset_version"]:
            raise ValueError("Checkpoint dataset version does not match the manifest")
        if checkpoint.get("model_version") != model_version:
            raise ValueError("Checkpoint model version does not match the requested run")
        saved_config = checkpoint.get("config", {})
        if int(saved_config.get("embedding_dim", -1)) != embedding_dim:
            raise ValueError("Checkpoint embedding dimension is incompatible")
        if int(saved_config.get("artwork_classes", -1)) != len(prototypes):
            raise ValueError("Checkpoint artwork label count is incompatible")
        if saved_config.get("augmentation", LEGACY_RECIPE) != augmentation:
            raise ValueError(f"Checkpoint was trained with '{saved_config.get('augmentation', LEGACY_RECIPE)}' "
                             f"augmentation; resuming with '{augmentation}' would mix recipes")
        if retrieval:
            if saved_config.get("camera_split") != split.fingerprint:
                raise ValueError("Camera split changed. Start a new run or restore the original snapshot.")
            best_retrieval = tuple(checkpoint["best_retrieval"])
            negatives = checkpoint["mined_negatives"]
        model.load_state_dict(checkpoint["model_state"])
        head.load_state_dict(checkpoint["head_state"])
        optimizer.load_state_dict(checkpoint["optimizer_state"])
        for optimizer_state in optimizer.state.values():
            for key, value in optimizer_state.items():
                if isinstance(value, Tensor):
                    optimizer_state[key] = value.to(device)
        scheduler.load_state_dict(checkpoint["scheduler_state"])
        start_epoch = int(checkpoint["completed_epoch"])
        best_loss = float(checkpoint.get("best_loss", math.inf))
        best_epoch = int(checkpoint.get("best_epoch", start_epoch))
        epochs_without_improvement = int(checkpoint.get("epochs_without_improvement", 0))
        emit("artwork_checkpoint_resumed", completed_epoch=start_epoch, optimizer_state=True)
    output = artifacts_root / model_version
    output.mkdir(parents=True, exist_ok=True)
    _write_json(output / "configuration.json", {
        "artifact_schema_version": ARTWORK_ARTIFACT_SCHEMA_VERSION,
        **config,
        "epochs": epochs,
    })
    use_gpu_color_jitter = augmentation != LEGACY_RECIPE
    loader = DataLoader(
        PairedArtworkDataset(root, prototypes, augmentation, gpu_color_jitter=use_gpu_color_jitter),
        # Real photo pairs take their places in the batch, so it stays the size the GPU profile was tested at.
        **({"batch_sampler": scan_plan} if retrieval else
           {"batch_size": config["scan_pairs_per_batch"], "shuffle": True, "drop_last": True}),
        num_workers=workers,
        pin_memory=device.type == "cuda",
        prefetch_factor=4 if workers else None,
        # On Windows each epoch would otherwise start every worker again, each importing torch.
        persistent_workers=workers > 0,
    )
    real_batches = None
    if real_photos:
        from .artwork_real_photos import RealPhotoPairDataset
        real_loader = DataLoader(
            RealPhotoPairDataset(real_photos, data_root=root, gpu_augment=True, references=references,
                                 scans=PrototypeViewsDataset(root, prototypes) if retrieval else None),
            **({"batch_sampler": photo_plan} if retrieval else
               {"batch_size": real_pairs, "shuffle": True, "drop_last": True}),
            # A few crops per step; two workers keep up without another full pool of torch processes.
            num_workers=min(2, workers),
            pin_memory=device.type == "cuda",
            prefetch_factor=4 if workers else None,
            persistent_workers=workers > 0,
        )
        if not retrieval:
            real_batches = _endless(real_loader)
    scaler = torch.amp.GradScaler("cuda", enabled=device.type == "cuda")
    degrade = None if augmentation == LEGACY_RECIPE else CameraDegradation()
    norm_mean = torch.tensor(NORMALIZE_MEAN, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    norm_std = torch.tensor(NORMALIZE_STD, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    if real_candidates is not None:
        real_candidates = real_candidates.to(device)
    completed_epoch = start_epoch
    # Offload 343 MB last.pt writes to a single background thread so disk I/O overlaps with the next epoch.
    save_pool = ThreadPoolExecutor(max_workers=1)
    pending_save = None
    timer = TrainingTimer(epochs)
    try:
        for epoch in range(start_epoch + 1, epochs + 1):
            timer.begin(epoch)
            started = reported = time.monotonic()
            model.train()
            head.train()
            total_loss = torch.zeros((), device=device)
            batches = 0
            # Sample 50 steps on epochs 1, 2, and 16 to emit exact GPU/CPU step timing diagnostics (<0.1s overhead).
            profile_epoch = device.type == "cuda" and epoch in (1, 2, 16)
            prof_counts = 0
            prof_data = prof_degrade = prof_backbone = prof_head_bwd = prof_opt = 0.0
            step_iter_end = time.perf_counter()
            if retrieval:
                plan_batches(scan_plan, photo_plan, len(prototypes), len(real_photos),
                             config["scan_pairs_per_batch"], real_pairs, negatives, seed + epoch)
                real_batches = iter(real_loader)
            for first, second, artwork_labels in loader:
                step_num = batches + 1
                do_prof = profile_epoch and 10 < step_num <= 60
                real_batch = next(real_batches) if real_batches is not None else None
                if do_prof:
                    torch.cuda.synchronize(device)
                    t_data_end = time.perf_counter()
                    prof_data += t_data_end - step_iter_end
                # Transfer pinned tensors before concatenating on GPU so pin_memory stays async.
                scan_views = torch.cat((first.to(device, non_blocking=True), second.to(device, non_blocking=True)))
                if degrade is not None:
                    scan_f32 = scan_views.to(dtype=torch.float32) * (1.0 / 255.0)
                    scan_f32 = gpu_color_jitter(scan_f32, contrast=0.15, saturation=0.15, hue=0.03, p=0.5)
                    scan_views = (degrade(scan_f32) - norm_mean) / norm_std
                views = [scan_views]
                if real_batch is not None:
                    real_first, real_second, photo_indices = real_batch
                    real_u8 = torch.cat((real_first.to(device, non_blocking=True),
                                         real_second.to(device, non_blocking=True)))
                    real_f32 = real_u8.to(dtype=torch.float32) * (1.0 / 255.0)
                    real_f32 = gpu_color_jitter(real_f32, brightness=0.2, contrast=0.2, saturation=0.15, hue=0.02, p=0.7)
                    real_f32 = gpu_random_erasing(real_f32, p=0.1, scale=(0.01, 0.06), ratio=(0.2, 4.0))
                    views.append((real_f32 - norm_mean) / norm_std)
                images = torch.cat(views) if len(views) > 1 else views[0]
                artwork_labels = artwork_labels.to(device, non_blocking=True)
                labels = torch.cat((artwork_labels, artwork_labels))
                if do_prof:
                    torch.cuda.synchronize(device)
                    t_degrade_end = time.perf_counter()
                    prof_degrade += t_degrade_end - t_data_end
                optimizer.zero_grad(set_to_none=True)
                with torch.autocast(device_type=device.type, enabled=device.type == "cuda"):
                    embeddings = model(images)
                embeddings_f32 = embeddings.float()
                if do_prof:
                    torch.cuda.synchronize(device)
                    t_backbone_end = time.perf_counter()
                    prof_backbone += t_backbone_end - t_degrade_end
                if real_batch is not None:
                    photo_indices_gpu = photo_indices.to(device, non_blocking=True)
                    labels = torch.cat((labels, _real_targets(
                        embeddings_f32[labels.shape[0]:].detach(), real_candidates[photo_indices_gpu],
                        head.weight.detach())))
                logits = head(embeddings_f32, labels)
                arcface_loss = nn.functional.cross_entropy(logits, labels)
                contrastive_loss = _supervised_contrastive_loss(embeddings_f32, labels, 0.07)
                loss = arcface_loss + 0.2 * contrastive_loss
                scaler.scale(loss).backward()
                if do_prof:
                    torch.cuda.synchronize(device)
                    t_head_bwd_end = time.perf_counter()
                    prof_head_bwd += t_head_bwd_end - t_backbone_end
                scaler.step(optimizer)
                scaler.update()
                if do_prof:
                    torch.cuda.synchronize(device)
                    t_opt_end = time.perf_counter()
                    prof_opt += t_opt_end - t_head_bwd_end
                    prof_counts += 1
                    if prof_counts == 50:
                        emit(
                            "artwork_step_timing",
                            epoch=epoch,
                            steps=prof_counts,
                            data_ms=round(prof_data / prof_counts * 1000.0, 2),
                            degrade_ms=round(prof_degrade / prof_counts * 1000.0, 2),
                            backbone_ms=round(prof_backbone / prof_counts * 1000.0, 2),
                            head_bwd_ms=round(prof_head_bwd / prof_counts * 1000.0, 2),
                            opt_ms=round(prof_opt / prof_counts * 1000.0, 2),
                            total_ms=round((prof_data + prof_degrade + prof_backbone + prof_head_bwd + prof_opt)
                                           / prof_counts * 1000.0, 2),
                        )
                total_loss = total_loss + loss.detach()
                batches += 1
                if batches == 1 or time.monotonic() - reported >= 10:
                    reported = time.monotonic()
                    emit("artwork_training_progress", epoch=epoch, epochs=epochs, batch=batches, batches=len(loader),
                         **timer.progress(batches, len(loader)))
                if profile_epoch and 10 <= step_num < 60:
                    torch.cuda.synchronize(device)
                    step_iter_end = time.perf_counter()
            scheduler.step()
            epoch_loss = float(total_loss.item()) / max(1, batches)
            improved = epoch_loss < best_loss - 1e-5
            if retrieval:
                improved = False
                if epoch == 1 or epoch % 5 == 0 or epoch == epochs:
                    key, metrics, negatives = validation_run(
                        model, root, prototypes, real_photos, split.validation, device, batch_size, workers)
                    improved = key > best_retrieval
                    if improved:
                        best_retrieval = key
                    emit("artwork_camera_validation", epoch=epoch, selected=improved,
                         mined_negatives=len(negatives), **metrics)
            if improved:
                best_loss = epoch_loss
                best_epoch = epoch
                epochs_without_improvement = 0
            else:
                epochs_without_improvement += 1
            if pending_save is not None:
                pending_save.result()
            payload = _build_artwork_checkpoint_payload(
                model, head, optimizer, scheduler, config, epoch, best_loss,
                best_epoch, epochs_without_improvement,
            )
            if retrieval:
                payload.update(best_retrieval=best_retrieval, mined_negatives=negatives)
            last_path = output / "last.pt"
            pending_save = save_pool.submit(
                _write_artwork_checkpoint_payload, payload, last_path, (output / "best.pt") if improved else None
            )
            emit(
                "artwork_epoch_completed",
                epoch=epoch,
                epochs=epochs,
                loss=epoch_loss,
                elapsed_seconds=time.monotonic() - started,
                **timer.finish(),
            )
            completed_epoch = epoch
            if not retrieval and epoch >= 10 and epochs_without_improvement >= 5:
                emit(
                    "artwork_early_stopped",
                    completed_epoch=epoch,
                    best_epoch=best_epoch,
                    patience=5,
                )
                break
    finally:
        try:
            if pending_save is not None:
                pending_save.result()
        finally:
            save_pool.shutdown(wait=True)
    return {"model_version": model_version, "completed_epoch": completed_epoch, "best_loss": best_loss}


@torch.inference_mode()
def build_index(
    manifest_path: Path,
    checkpoint_path: Path,
    output_root: Path,
    device_name: str,
    batch_size: int,
    cuda_device_index: int | None,
    workers: int = 0,
) -> dict[str, Any]:
    records, root = read_artwork_manifest(manifest_path)
    prototypes = [item for item in records if item.role == "prototype"]
    device = _device(device_name, cuda_device_index)
    enable_cuda_tf32(device)
    checkpoint, model = _load_embedding(checkpoint_path, device)
    dim = int(checkpoint["config"]["embedding_dim"])
    all_vectors = torch.empty((len(prototypes), dim), device=device, dtype=torch.float32)
    labels: list[dict[str, Any]] = []
    norm_mean = torch.tensor(NORMALIZE_MEAN, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    norm_std = torch.tensor(NORMALIZE_STD, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    # Workers send 1 uint8 base image per artwork (20x less IPC than 5 FP32 views); mild views run on GPU.
    # Each artwork expands to 5 views (batch_size=64 -> 320 views/forward on 8 GB, 32 -> 160 on 6 GB).
    loader = DataLoader(PrototypeViewsDataset(root, prototypes), batch_size=batch_size, num_workers=workers,
                        prefetch_factor=4 if workers else None, pin_memory=device.type == "cuda")
    for batch_index, base_u8 in enumerate(loader):
        start = batch_index * batch_size
        batch_records = prototypes[start : start + batch_size]
        count = len(batch_records)
        base_f32 = base_u8.to(device, non_blocking=True).to(dtype=torch.float32) * (1.0 / 255.0)
        mild_params = [_eval_view_params("mild", item.view_seed + offset)
                       for item in batch_records for offset in range(1, 5)]
        mild_base = base_f32.unsqueeze(1).expand(count, 4, 3, IMAGE_SIZE, IMAGE_SIZE).reshape(
            count * 4, 3, IMAGE_SIZE, IMAGE_SIZE
        )
        mild_views = _apply_eval_views_gpu(mild_base, mild_params).reshape(count, 4, 3, IMAGE_SIZE, IMAGE_SIZE)
        all_views = torch.cat((base_f32.unsqueeze(1), mild_views), dim=1).reshape(
            count * 5, 3, IMAGE_SIZE, IMAGE_SIZE
        )
        images = (all_views - norm_mean) / norm_std
        with torch.autocast(device_type=device.type, enabled=device.type == "cuda"):
            embedded = model(images).float().reshape(count, 5, -1).mean(dim=1)
        all_vectors[start : start + count] = torch.nn.functional.normalize(embedded, dim=1)
        labels.extend(
            {
                "index": start + offset,
                "artwork_id": item.artwork_id,
                "oracle_id": item.oracle_id,
                "oracle_ids": item.oracle_ids,
                "oracle_names": item.oracle_names,
                "ambiguous": len(item.oracle_ids) > 1,
                "printing_id": item.printing_id,
                "face_index": item.face_index,
                "card_name": item.card_name,
                "category": item.category,
            }
            for offset, item in enumerate(batch_records)
        )
        emit("index_progress", completed=min(start + batch_size, len(prototypes)), total=len(prototypes))
    if checkpoint["config"].get("augmentation") == CAMERA_RETRIEVAL_RECIPE:
        from .artwork_camera_training import embed, token_variants
        variants = token_variants(root, prototypes)
        if variants:
            extra = embed(model, PrototypeViewsDataset(root, variants), device, batch_size, workers)
            originals = {p.artwork_id: i for i, p in enumerate(prototypes)}
            # Near-identical references only consume top-K slots and can swap places after fp16 packing.
            base_rows = [originals[p.artwork_id] for p in variants]
            base_vectors = all_vectors[base_rows].cpu().numpy()
            variant_vectors = extra.cpu().numpy()
            kept = []
            by_art = {}
            for i, item in enumerate(variants):
                siblings = by_art.setdefault(item.artwork_id, [base_vectors[i]])
                if any(row @ variant_vectors[i] >= .995 for row in siblings):
                    continue
                siblings.append(variant_vectors[i])
                base = labels[base_rows[i]]
                labels.append({**base, "index": len(labels), "printing_id": item.printing_id,
                               "face_index": item.face_index, "variant": True})
                kept.append(i)
            all_vectors = torch.cat((all_vectors, extra[kept]))
            emit("artwork_token_variants", references=len(kept))
    matrix = all_vectors.cpu().numpy().astype(np.float32, copy=False)
    output_root.mkdir(parents=True, exist_ok=True)
    vector_path = output_root / "index.f32"
    matrix.tofile(vector_path)
    metadata = {
        "index_schema_version": INDEX_SCHEMA_VERSION,
        "artifact_schema_version": ARTWORK_ARTIFACT_SCHEMA_VERSION,
        "dataset_version": prototypes[0].dataset_version,
        "checkpoint_model_version": checkpoint["model_version"],
        "checkpoint_file": checkpoint_path.name,
        "count": len(labels),
        "embedding_dimension": int(matrix.shape[1]),
        "dtype": "float32",
        "normalization": "l2",
        "vectors_sha256": hashlib.sha256(memoryview(matrix).cast("B")).hexdigest(),
        "labels_sha256": hashlib.sha256(
            json.dumps(labels, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
        ).hexdigest(),
    }
    _write_json(output_root / "index-metadata.json", metadata)
    _write_json(output_root / "index-labels.json", {**metadata, "labels": labels})
    inference_checkpoint = output_root.parent / "embedding.pt"
    inference_temporary = inference_checkpoint.with_suffix(".pt.tmp")
    torch.save(
        {
            "artifact_schema_version": ARTWORK_ARTIFACT_SCHEMA_VERSION,
            "identity_key": "artwork_prototype",
            "dataset_version": prototypes[0].dataset_version,
            "model_version": checkpoint["model_version"],
            "source_checkpoint": checkpoint_path.name,
            "config": {
                "embedding_dim": int(matrix.shape[1]),
                "augmentation": checkpoint.get("config", {}).get("augmentation", LEGACY_RECIPE),
                "camera_split": checkpoint["config"].get("camera_split"),
            },
            "model_state": {key: value.detach().cpu() for key, value in model.state_dict().items()},
        },
        inference_temporary,
    )
    inference_temporary.replace(inference_checkpoint)
    emit("prototype_index_built", **metadata)
    return metadata


def _load_index(index_root: Path) -> tuple[dict[str, Any], list[dict[str, Any]], np.ndarray]:
    metadata = json.loads((index_root / "index-metadata.json").read_text(encoding="utf-8"))
    if metadata.get("index_schema_version") != INDEX_SCHEMA_VERSION:
        raise ValueError("Unsupported prototype index schema")
    if metadata.get("artifact_schema_version") != ARTWORK_ARTIFACT_SCHEMA_VERSION:
        raise ValueError(f"Prototype index requires artifact schema v{ARTWORK_ARTIFACT_SCHEMA_VERSION}")
    vector_path = index_root / "index.f32"
    if hashlib.sha256(vector_path.read_bytes()).hexdigest() != metadata["vectors_sha256"]:
        raise ValueError("Prototype index checksum mismatch")
    labels = json.loads((index_root / "index-labels.json").read_text(encoding="utf-8"))["labels"]
    labels_hash = hashlib.sha256(
        json.dumps(labels, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
    ).hexdigest()
    if labels_hash != metadata.get("labels_sha256") or len(labels) != int(metadata["count"]):
        raise ValueError("Prototype index labels checksum or count mismatch")
    vectors = np.fromfile(vector_path, dtype=np.float32).reshape(
        int(metadata["count"]), int(metadata["embedding_dimension"])
    )
    return metadata, labels, vectors


def _thresholds(scores: np.ndarray, margins: np.ndarray, correct: np.ndarray,
                minimum_score: float | None = None) -> dict[str, Any]:
    score_grid = np.linspace(-0.2, 0.95, 116)
    if minimum_score is not None:
        score_grid = np.arange(round(minimum_score * 100), 96) / 100.
    margin_grid = np.linspace(0.0, 0.30, 61)
    n_samples = len(scores)
    n_s, n_m = len(score_grid), len(margin_grid)
    if n_samples == 0:
        return {
            "score_threshold": float(score_grid[-1]),
            "margin_threshold": float(margin_grid[-1]),
            "target_precision": STRICT_PRECISION,
            "minimum_coverage": STRICT_COVERAGE,
            "calibration_precision": 0.0,
            "calibration_coverage": 0.0,
            "qualified": False,
        }
    # Bin each sample into the highest (score_grid[i], margin_grid[j]) cell it qualifies for (>=),
    # then a reverse 2D cumsum computes exact accepted & correct counts across all 7,076 threshold pairs in O(N).
    s_bin = np.searchsorted(score_grid, scores, side="right") - 1
    m_bin = np.searchsorted(margin_grid, margins, side="right") - 1
    valid = (s_bin >= 0) & (m_bin >= 0)
    total_hist = np.zeros((n_s, n_m), dtype=np.int64)
    correct_hist = np.zeros((n_s, n_m), dtype=np.int64)
    if valid.any():
        np.add.at(total_hist, (s_bin[valid], m_bin[valid]), 1)
        corr_valid = valid & correct.astype(bool)
        if corr_valid.any():
            np.add.at(correct_hist, (s_bin[corr_valid], m_bin[corr_valid]), 1)
    accepted_counts = total_hist[::-1, ::-1].cumsum(axis=0).cumsum(axis=1)[::-1, ::-1]
    correct_counts = correct_hist[::-1, ::-1].cumsum(axis=0).cumsum(axis=1)[::-1, ::-1]
    coverages = accepted_counts / float(n_samples)
    with np.errstate(divide="ignore", invalid="ignore"):
        precisions = np.where(accepted_counts > 0, correct_counts / accepted_counts, 0.0)

    best: tuple[float, float, float, float] | None = None
    qualified_mask = (precisions >= STRICT_PRECISION) & (coverages >= STRICT_COVERAGE)
    if minimum_score is not None:
        # At the camera floor prefer as many safe answers as possible, including below the coverage goal.
        qualified_mask = precisions >= STRICT_PRECISION
    if qualified_mask.any():
        for i, j in zip(*np.nonzero(qualified_mask)):
            candidate = (float(coverages[i, j]), float(precisions[i, j]),
                         float(score_grid[i]), float(margin_grid[j]))
            if best is None or candidate[:2] > best[:2]:
                best = candidate
        coverage, precision, score_threshold, margin_threshold = best
    else:
        best_fallback: tuple[float, float, float, float] | None = None
        for i in range(n_s):
            for j in range(n_m):
                candidate = (float(precisions[i, j]), float(coverages[i, j]),
                             float(score_grid[i]), float(margin_grid[j]))
                if best_fallback is None or candidate > best_fallback:
                    best_fallback = candidate
        precision, coverage, score_threshold, margin_threshold = best_fallback
    return {
        "score_threshold": score_threshold,
        "margin_threshold": margin_threshold,
        "target_precision": STRICT_PRECISION,
        "minimum_coverage": STRICT_COVERAGE,
        "calibration_precision": precision,
        "calibration_coverage": coverage,
        "qualified": precision >= STRICT_PRECISION and coverage >= STRICT_COVERAGE,
    }


@torch.inference_mode()
def _predict(
    model: EmbeddingNetwork,
    records: Sequence[ArtworkRecord],
    root: Path,
    index_vectors: np.ndarray,
    index_labels: list[dict[str, Any]],
    device: torch.device,
    batch_size: int,
    workers: int = 0,
) -> list[dict[str, Any]]:
    if not records:
        return []
    enable_cuda_tf32(device)
    oracle_ids = sorted({oracle_id for item in index_labels for oracle_id in item.get("oracle_ids", [item["oracle_id"]])})
    oracle_to_index = {value: index for index, value in enumerate(oracle_ids)}
    expanded_proto_cpu: list[int] = []
    expanded_oracle_cpu: list[int] = []
    oracle_to_expanded: list[list[int]] = [[] for _ in range(len(oracle_ids))]
    for prototype_index, item in enumerate(index_labels):
        for oracle_id in item.get("oracle_ids", [item["oracle_id"]]):
            oracle_index = oracle_to_index[oracle_id]
            exp_idx = len(expanded_proto_cpu)
            expanded_proto_cpu.append(prototype_index)
            expanded_oracle_cpu.append(oracle_index)
            oracle_to_expanded[oracle_index].append(exp_idx)
    expanded_prototype_indices = torch.tensor(expanded_proto_cpu, device=device)
    prototype_oracles = torch.tensor(expanded_oracle_cpu, device=device)
    prototypes = torch.from_numpy(index_vectors).to(device)
    norm_mean = torch.tensor(NORMALIZE_MEAN, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    norm_std = torch.tensor(NORMALIZE_STD, dtype=torch.float32, device=device).view(1, 3, 1, 1)

    # Group views by artwork image so each image is opened and resized once instead of up to 4x.
    grouped_map: dict[tuple[str, str], list[tuple[int, ArtworkRecord]]] = defaultdict(list)
    for orig_idx, record in enumerate(records):
        grouped_map[(record.input_kind, record.image_path)].append((orig_idx, record))
    groups = list(grouped_map.values())
    eval_batch_views = max(batch_size, 256)
    avg_views_per_group = max(1, len(records) // max(1, len(groups)))
    groups_per_batch = max(1, eval_batch_views // avg_views_per_group)
    # No worker processes for a set too small to need them (an empty one would still start them).
    num_workers = min(workers, len(groups))
    loader = DataLoader(
        _GroupedArtworkViewDataset(root, groups),
        batch_size=groups_per_batch,
        num_workers=num_workers,
        collate_fn=_collate_grouped_views,
        pin_memory=device.type == "cuda",
        prefetch_factor=4 if num_workers else None,
    )
    results: list[dict[str, Any] | None] = [None] * len(records)
    completed = 0
    k_top = min(5, len(oracle_ids))
    for base_u8, base_indices, orig_indices, view_params in loader:
        count = len(orig_indices)
        base_f32 = base_u8.to(device, non_blocking=True).to(dtype=torch.float32) * (1.0 / 255.0)
        base_idx_gpu = torch.tensor(base_indices, dtype=torch.long, device=device)
        views_f32 = _apply_eval_views_gpu(base_f32[base_idx_gpu], view_params)
        images = (views_f32 - norm_mean) / norm_std
        with torch.autocast(device_type=device.type, enabled=device.type == "cuda"):
            query = model(images).float()
        similarities = query @ prototypes.T
        expanded_similarities = similarities[:, expanded_prototype_indices]
        collapsed = torch.full((count, len(oracle_ids)), -math.inf, device=device)
        collapsed.scatter_reduce_(
            1,
            prototype_oracles.unsqueeze(0).expand(count, -1),
            expanded_similarities,
            reduce="amax",
            include_self=True,
        )
        values, indices = collapsed.topk(k_top, dim=1)
        # Single D2H transfer per batch instead of 4.23 million scalar GPU syncs!
        values_cpu = values.cpu().tolist()
        indices_cpu = indices.cpu().tolist()

        # Gather winning prototype scores for multi-prototype oracles in ONE vectorized GPU lookup per batch.
        multi_rows: list[int] = []
        multi_cols: list[int] = []
        multi_spans: dict[tuple[int, int], tuple[int, int, list[int]]] = {}
        for row in range(count):
            for rank in range(k_top):
                oracle_index = indices_cpu[row][rank]
                exp_list = oracle_to_expanded[oracle_index]
                if len(exp_list) > 1:
                    start_pos = len(multi_rows)
                    multi_rows.extend([row] * len(exp_list))
                    multi_cols.extend(exp_list)
                    multi_spans[(row, rank)] = (start_pos, start_pos + len(exp_list), exp_list)
        if multi_rows:
            multi_scores = expanded_similarities[
                torch.tensor(multi_rows, device=device),
                torch.tensor(multi_cols, device=device),
            ].cpu().tolist()
        else:
            multi_scores = []

        for row in range(count):
            orig_idx = orig_indices[row]
            record = records[orig_idx]
            candidates: list[dict[str, Any]] = []
            for rank in range(k_top):
                oracle_index = indices_cpu[row][rank]
                exp_list = oracle_to_expanded[oracle_index]
                if len(exp_list) == 1:
                    prototype_index = expanded_proto_cpu[exp_list[0]]
                else:
                    s_pos, e_pos, exp_list = multi_spans[(row, rank)]
                    best_local = max(range(e_pos - s_pos), key=lambda offset: multi_scores[s_pos + offset])
                    prototype_index = expanded_proto_cpu[exp_list[best_local]]
                prototype_label = index_labels[prototype_index]
                candidates.append(
                    {
                        "oracle_id": oracle_ids[oracle_index],
                        "score": float(values_cpu[row][rank]),
                        "artwork_id": prototype_label["artwork_id"],
                        "printing_id": prototype_label["printing_id"],
                        "card_name": prototype_label["card_name"],
                        "ambiguous_artwork": bool(prototype_label.get("ambiguous", False)),
                    }
                )
            results[orig_idx] = {
                "artwork_id": record.artwork_id,
                "actual_oracle_id": record.oracle_id,
                "category": record.category,
                "view_profile": record.view_profile,
                "predicted_oracle_id": candidates[0]["oracle_id"],
                "predicted_artwork_id": candidates[0]["artwork_id"],
                "predicted_printing_id": candidates[0]["printing_id"],
                "score": candidates[0]["score"],
                "margin": candidates[0]["score"] - candidates[1]["score"],
                "top5_correct": any(item["oracle_id"] == record.oracle_id for item in candidates),
                "candidates": candidates,
            }
        completed += count
        emit("index_evaluation_progress", completed=completed, total=len(records))
    return [item for item in results if item is not None]


def _metrics(predictions: Sequence[dict[str, Any]], thresholds: dict[str, Any]) -> dict[str, Any]:
    score = float(thresholds["score_threshold"])
    margin = float(thresholds["margin_threshold"])
    correct = [item["actual_oracle_id"] == item["predicted_oracle_id"] for item in predictions]
    accepted = [item["score"] >= score and item["margin"] >= margin for item in predictions]
    accepted_count = sum(accepted)
    accepted_correct = sum(ok and take for ok, take in zip(correct, accepted, strict=True))
    return {
        "samples": len(predictions),
        "top1": sum(correct) / len(predictions),
        "top5": sum(bool(item["top5_correct"]) for item in predictions) / len(predictions),
        "accepted": accepted_count,
        "accepted_precision": accepted_correct / accepted_count if accepted_count else 0.0,
        "coverage": accepted_count / len(predictions),
    }


def evaluate_index(
    manifest_path: Path,
    checkpoint_path: Path,
    index_root: Path,
    output_path: Path,
    device_name: str,
    batch_size: int,
    cuda_device_index: int | None,
    workers: int = 0,
) -> dict[str, Any]:
    records, root = read_artwork_manifest(manifest_path)
    metadata, labels, vectors = _load_index(index_root)
    if metadata["dataset_version"] != records[0].dataset_version:
        raise ValueError("Index dataset version does not match artwork manifest")
    device = _device(device_name, cuda_device_index)
    checkpoint, model = _load_embedding(checkpoint_path, device)
    if metadata["checkpoint_model_version"] != checkpoint["model_version"]:
        raise ValueError("Index checkpoint model version does not match the selected checkpoint")
    if int(metadata["embedding_dimension"]) != int(checkpoint["config"]["embedding_dim"]):
        raise ValueError("Index embedding dimension does not match the selected checkpoint")
    calibration_records = [item for item in records if item.role == "calibration"]
    test_records = [item for item in records if item.role == "test"]
    diagnostic_records = [item for item in records if item.role == "diagnostic"]
    # Evaluate all three roles in a single grouped DataLoader pass (1 worker pool spawn, 1 image open/resize per artwork).
    all_eval_records = calibration_records + test_records + diagnostic_records
    all_predictions = _predict(model, all_eval_records, root, vectors, labels, device, batch_size, workers)
    n_cal = len(calibration_records)
    n_test = len(test_records)
    calibration_predictions = all_predictions[:n_cal]
    test_predictions = all_predictions[n_cal : n_cal + n_test]
    diagnostic_predictions = all_predictions[n_cal + n_test :]
    thresholds = _thresholds(
        np.asarray([item["score"] for item in calibration_predictions]),
        np.asarray([item["margin"] for item in calibration_predictions]),
        np.asarray([item["actual_oracle_id"] == item["predicted_oracle_id"] for item in calibration_predictions]),
    )
    overall = _metrics(test_predictions, thresholds)
    groups: dict[str, Any] = {}
    oracle_counts = Counter(
        oracle_id for item in labels if not item.get("variant") for oracle_id in item.get("oracle_ids", [item["oracle_id"]])
    )
    group_members = {
        "singleton_artwork": [item for item in test_predictions if oracle_counts[item["actual_oracle_id"]] == 1],
        "alternate_artwork": [item for item in test_predictions if oracle_counts[item["actual_oracle_id"]] > 1],
        "basic_land": [item for item in test_predictions if item["category"] == "basic_land"],
        "token": [item for item in test_predictions if item["category"] == "token"],
    }
    for name, values in group_members.items():
        groups[name] = _metrics(values, thresholds) if values else None
    subgroup_qualified = all(
        value is None or value["top1"] >= 0.99 for value in groups.values()
    )
    qualified = (
        overall["top1"] >= STRICT_TOP1
        and overall["top5"] >= STRICT_TOP5
        and overall["accepted_precision"] >= STRICT_PRECISION
        and overall["coverage"] >= STRICT_COVERAGE
        and subgroup_qualified
    )
    failures = [
        item for item in test_predictions
        if item["actual_oracle_id"] != item["predicted_oracle_id"]
        or item["score"] < thresholds["score_threshold"]
        or item["margin"] < thresholds["margin_threshold"]
    ]
    failure_path = output_path.with_name("retrieval-failures.jsonl")
    _write_jsonl(failure_path, failures[:1000])
    report = {
        "retrieval_report_schema_version": 1,
        "artifact_schema_version": ARTWORK_ARTIFACT_SCHEMA_VERSION,
        "dataset_version": records[0].dataset_version,
        "checkpoint_model_version": checkpoint["model_version"],
        "training_augmentation": checkpoint.get("config", {}).get("augmentation", LEGACY_RECIPE),
        "index_schema_version": INDEX_SCHEMA_VERSION,
        "qualified": qualified,
        "targets": {
            "top1": STRICT_TOP1,
            "top5": STRICT_TOP5,
            "accepted_precision": STRICT_PRECISION,
            "coverage": STRICT_COVERAGE,
            "subgroup_top1": 0.99,
        },
        "thresholds": thresholds,
        "test": overall,
        "groups": groups,
        "severe_diagnostic": _metrics(diagnostic_predictions, thresholds),
        "failure_report": failure_path.name,
        "calibration_samples": len(calibration_predictions),
        "test_samples": len(test_predictions),
        "ambiguous_artworks": sum(bool(item.get("ambiguous", False)) for item in labels),
        "ambiguous_policy": "indexed_for_detection_but_rejected_without_a_unique_oracle",
    }
    if checkpoint["config"].get("augmentation") == CAMERA_RETRIEVAL_RECIPE:
        from .artwork_camera_training import calibrate
        report["camera"] = calibrate(model, root, [p for p in records if p.role == "prototype"],
                                     checkpoint["config"]["camera_split"], vectors, labels,
                                     device, batch_size, workers)
        report["token_variants"] = sum(bool(label.get("variant")) for label in labels)
    _write_json(output_path, report)
    _write_json(output_path.with_name("artwork-thresholds.json"), {
        **({"camera_thresholds": report["camera"]} if "camera" in report else {}),
        "artifact_schema_version": ARTWORK_ARTIFACT_SCHEMA_VERSION,
        "dataset_version": records[0].dataset_version,
        "checkpoint_model_version": checkpoint["model_version"],
        **thresholds,
    })
    emit("prototype_evaluation_completed", report_path=str(output_path), **report)
    return report


@torch.inference_mode()
def recognize_index(
    checkpoint_path: Path,
    index_root: Path,
    image_path: Path | Sequence[Path],
    thresholds_path: Path,
    device_name: str,
    cuda_device_index: int | None,
) -> dict[str, Any] | list[dict[str, Any]]:
    metadata, labels, vectors = _load_index(index_root)
    thresholds = json.loads(thresholds_path.read_text(encoding="utf-8"))
    device = _device(device_name, cuda_device_index)
    enable_cuda_tf32(device)
    checkpoint, model = _load_embedding(checkpoint_path, device)
    if metadata["checkpoint_model_version"] != checkpoint["model_version"]:
        raise ValueError("Index checkpoint model version does not match the selected checkpoint")
    if thresholds.get("artifact_schema_version") != ARTWORK_ARTIFACT_SCHEMA_VERSION:
        raise ValueError(f"Artwork thresholds require artifact schema v{ARTWORK_ARTIFACT_SCHEMA_VERSION}")
    if thresholds.get("dataset_version") != metadata["dataset_version"]:
        raise ValueError("Artwork thresholds dataset version does not match the index")
    if thresholds.get("checkpoint_model_version") != checkpoint["model_version"]:
        raise ValueError("Artwork thresholds checkpoint does not match the selected checkpoint")
    single_input = isinstance(image_path, Path)
    image_paths = [image_path] if single_input else list(image_path)
    prototypes_gpu = torch.from_numpy(vectors).to(device)
    results: list[dict[str, Any]] = []
    # A full card (a manifest reference) is cut to the recognition box; an art-sized image is used as is.
    with torch.inference_mode():
        for path in image_paths:
            with Image.open(path) as image:
                query = model(_view(crop_card_art(image if image.mode == "RGB" else image.convert("RGB"), "auto"),
                                    "clean", 0).unsqueeze(0).to(device))
            scores = query @ prototypes_gpu.T
            oracle_best: dict[str, tuple[float, dict[str, Any]]] = {}
            for index, score in enumerate(scores[0].tolist()):
                label = labels[index]
                for oracle_id in label.get("oracle_ids", [label["oracle_id"]]):
                    previous = oracle_best.get(oracle_id)
                    if previous is None or score > previous[0]:
                        oracle_best[oracle_id] = (score, label)
            candidates = sorted(
                ((score, oracle_id, label) for oracle_id, (score, label) in oracle_best.items()),
                key=lambda item: item[0],
                reverse=True,
            )[:5]
            best_score, best_oracle_id, best_label = candidates[0]
            margin = best_score - candidates[1][0]
            ambiguous_artwork = bool(best_label.get("ambiguous", False))
            best_card_name = best_label.get("oracle_names", {}).get(best_oracle_id, best_label["card_name"])
            rejected = (
                ambiguous_artwork
                or best_score < thresholds["score_threshold"]
                or margin < thresholds["margin_threshold"]
            )
            result = {
                "dataset_version": metadata["dataset_version"],
                "model_version": checkpoint["model_version"],
                "image_path": str(path),
                "rejected": rejected,
                "oracle_id": None if rejected else best_oracle_id,
                "card_name": None if rejected else best_card_name,
                "candidate_oracle_id": best_oracle_id,
                "candidate_card_name": best_card_name,
                "candidate_artwork_id": best_label["artwork_id"],
                "cosine_score": best_score,
                "margin": margin,
                "score_threshold": thresholds["score_threshold"],
                "margin_threshold": thresholds["margin_threshold"],
                "ambiguous_artwork": ambiguous_artwork,
                "candidate_oracle_ids": best_label.get("oracle_ids", [best_label["oracle_id"]]),
                "rejection_reason": (
                    "ambiguous_artwork" if ambiguous_artwork
                    else "below_confidence_threshold" if rejected
                    else None
                ),
                "candidates": [
                    {
                        "oracle_id": item[1],
                        "card_name": item[2].get("oracle_names", {}).get(item[1], item[2]["card_name"]),
                        "score": item[0],
                    }
                    for item in candidates
                ],
            }
            emit("prototype_recognition", **result)
            results.append(result)
    return results[0] if single_input else results
