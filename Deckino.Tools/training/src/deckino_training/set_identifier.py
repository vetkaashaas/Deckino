"""Set identifier: tells apart the paper printings that share one artwork, from the whole card.

The artwork model (artwork.py) names the card and its artwork; printings that reuse the artwork look identical to it.
This model sees the whole rectified card (set symbol, frame, border, stamps, language) and is only ever asked to rank
the few printings of one artwork, so it trains on exactly that: one class per printed face of every artwork printed
more than once, with each batch made of whole artwork groups so the other printings are the negatives.

References are Scryfall's scans: card_images (one printing per artwork) plus printing_images (the other printings),
both downloaded by the Toolbox's Set Identifier page. Real photos count only when their ``._identity.json`` has a
``PrintingReviewedUtc`` (the set was checked on the Set Annotation page), never the preselected default. Cards in the
model benchmark are never trained on; benchmark photos with a checked set are only scored.
"""
from __future__ import annotations

import contextlib
import hashlib
import json
import math
import os
import random
import sqlite3
import subprocess
import sys
import time
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Iterator, Sequence

import numpy as np
import torch
from PIL import Image
from torch import Tensor, nn
from torch.nn import functional as F
from torch.utils.data import DataLoader, Dataset, Sampler
from torchvision import io as tv_io
from torchvision import transforms
from torchvision.transforms import functional as TF

from .artwork import _device, _real_targets, _supervised_contrastive_loss, _write_json
from .artwork_benchmark import LABEL_STATUSES
from .artwork_camera_probe import CORNER_NAMES
from .artwork_mobile import _homography
from .camera_augmentation import CameraDegradation, _convolve_separable_gaussian, _haze, _occlude, gpu_color_jitter
from .events import TrainingTimer, emit
from .extraction_phone import phone_frame, phone_frame_size
from .set_competition import SetCompetition, reference_ranking_loss, selection_key
from .model import NORMALIZE_MEAN, NORMALIZE_STD, ArcMarginProduct, EmbeddingNetwork, enable_cuda_tf32, hardlink_or_copy
from .set_dashboard import SNAPSHOT, save_snapshot
from .set_splits import PhotoSplit, SetPhoto, benchmark_cohort, split_photos

SET_SCHEMA_VERSION = 1
# The whole card as the network sees it (width, height): ~1.4 px of input per rectified-card pixel, so the set
# symbol keeps what the frame has of it. The network's size doesn't depend on it.
CARD_SIZE = (320, 448)
EMBEDDING_DIM = 128
# Scans cut down once to a little over CARD_SIZE (Scryfall's are progressive JPEGs, slow to decode every epoch).
REFERENCE_SIZE = (352, 492)
REFERENCE_CACHE = f"set-cards/{REFERENCE_SIZE[0]}x{REFERENCE_SIZE[1]}"
# Printings of one artwork in a batch, at most; reprinted basics have dozens.
GROUP_CAP = 8
REAL_PAIRS_PER_BATCH = 8
# Minimum held-out real validation photos required for validation-based checkpointing and confidence calibration.
MIN_VALIDATION_FOR_SELECTION = 20
# Default softmax scale (ArcFace scale) when no real-photo calibration is available; calibrated in [8, 30] otherwise.
CONFIDENCE_SCALE = 30.0
CALIBRATION_SCALE_RANGE = (8.0, 30.0)
# Corner misplacement, as a share of the card: about the extractor's typical miss.
CORNER_JITTER = 0.02
REAL_CORNER_JITTER = 0.015
# Loss weights: emphasize within-artwork printing discrimination (the inference task) over 80k-way global separation.
GLOBAL_LOSS_WEIGHT = 0.5
ARTWORK_LOSS_WEIGHT = 2.0
ARTWORK_LABEL_SMOOTHING = 0.05
CONTRASTIVE_WEIGHT = 0.25
RECIPES = ("baseline", "balanced", "details", "hard", "combined")


class _DetailNetwork(EmbeddingNetwork):
    """Keep the same phone input and backbone. Pack detail crops inside the exported graph."""

    def forward(self, images: Tensor) -> Tensor:
        def resize(region: Tensor, height: int, width: int) -> Tensor:
            return F.interpolate(region, size=(height, width), mode="bilinear", align_corners=False)

        # Full card with border, symbol and both lower corners of the art box, then both halves of the footer.
        card = resize(images, 336, 240)
        details = torch.cat([resize(images[:, :, y:y + 84, x:x + 60], 112, 80)
                             for y, x in ((222, 252), (166, 8), (166, 252))], dim=2)
        footer = resize(images[:, :, 392:448, :], 112, 320)
        return super().forward(torch.cat((torch.cat((card, details), dim=3), footer), dim=2))


def _network(recipe: str, dimension: int, pretrained: bool) -> EmbeddingNetwork:
    if recipe not in RECIPES:
        raise ValueError(f"Unknown set training recipe: {recipe}")
    network = _DetailNetwork if recipe in ("details", "combined") else EmbeddingNetwork
    return network(dimension, pretrained=pretrained)


def _artwork_loss(logits: Tensor, valid: Tensor, targets: Tensor) -> Tensor:
    # Built-in smoothing would assign probability to -inf padding in shorter artwork groups.
    log_probs = F.log_softmax(logits.masked_fill(~valid, -torch.inf), dim=1)
    nll = -log_probs.gather(1, targets[:, None]).squeeze(1)
    smooth = -log_probs.masked_fill(~valid, 0.).sum(1) / valid.sum(1)
    return torch.lerp(nll, smooth, ARTWORK_LABEL_SMOOTHING).mean()


def _hard_pair_loss(embeddings: Tensor, labels: Tensor, artwork: Tensor, printing: Tensor) -> Tensor:
    """Pull paired views closer than the strongest different printing of this same artwork in the batch."""
    scores = embeddings @ embeddings.T
    same = printing[:, None] == printing[None, :]
    siblings = artwork[:, None] == artwork[None, :]
    positives = labels[:, None] == labels[None, :]
    positives.fill_diagonal_(False)
    hardest_positive = scores.masked_fill(~positives, 2.).amin(1)
    hardest_negative = scores.masked_fill(~siblings | same, -2.).amax(1)
    return F.relu(0.1 + hardest_negative - hardest_positive).mean()


@dataclass(frozen=True)
class PrintingFace:
    printing_id: str
    face_index: int
    illustration_id: str
    image_path: str
    set_code: str
    collector_number: str
    name: str
    oracle_id: str = ""

    @property
    def key(self) -> str:
        return f"{self.printing_id}:{self.face_index}"


def _hash(value: str) -> int:
    return int(hashlib.sha256(value.encode("utf-8")).hexdigest()[:15], 16)


def _existing_image_paths(data_root: Path) -> set[str]:
    """Walk card-images/ and printing-images/ once via os.walk instead of ~80k NTFS is_file() syscalls."""
    existing: set[str] = set()
    for folder in ("card-images", "printing-images"):
        root = data_root / folder
        if not root.is_dir():
            continue
        for dirpath, _, filenames in os.walk(root):
            rel_dir = os.path.relpath(dirpath, data_root).replace("\\", "/")
            prefix = "" if rel_dir == "." else f"{rel_dir}/"
            for name in filenames:
                existing.add(f"{prefix}{name}".lower())
    return existing


def load_printing_faces(data_root: Path, check_files: bool = True) -> tuple[list[PrintingFace], dict[str, int]]:
    """Every downloaded face of an artwork with more than one paper printing, and what was left out."""
    connection = sqlite3.connect(f"{(data_root / 'deckino.db').resolve().as_uri()}?mode=ro", uri=True)
    try:
        if not connection.execute("SELECT 1 FROM sqlite_master WHERE name = 'printing_images'").fetchone():
            raise ValueError("The catalogue has no printing images yet: run the Set Identifier page's catalogue stage")
        images = """
            SELECT scryfall_id, face_index, illustration_id, status, file_path FROM card_images
            UNION ALL
            SELECT scryfall_id, face_index, illustration_id, status, file_path FROM printing_images"""
        columns = {row[1] for row in connection.execute("PRAGMA table_info(cards)")}
        oracle = "lower(c.oracle_id)" if "oracle_id" in columns else "NULL"
        rows = connection.execute(f"""
            SELECT i.scryfall_id, i.face_index, i.illustration_id, i.status, i.file_path,
                   c.set_code, c.collector_number, c.name, {oracle}
            FROM ({images}) i JOIN cards c ON c.scryfall_id = i.scryfall_id
            WHERE c.is_paper = 1 AND i.illustration_id IS NOT NULL
              AND COALESCE(c.layout, '') <> 'art_series'
            ORDER BY i.illustration_id, c.scryfall_id, i.face_index""").fetchall()
    finally:
        connection.close()
    groups: dict[str, list[tuple]] = defaultdict(list)
    for row in rows:
        groups[row[2]].append(row)
    existing_paths = _existing_image_paths(data_root) if check_files else None
    faces: list[PrintingFace] = []
    report = {"not_downloaded": 0, "missing_file": 0}
    # A face in both tables (Scryfall Sync moved the artwork's card_images printing since Sync printings) is one class.
    seen: set[str] = set()
    for art, members in groups.items():
        if len({member[0] for member in members}) < 2:
            continue
        for printing, face, _, status, path, set_code, collector, name, oracle_id in members:
            if f"{printing.lower()}:{int(face)}" in seen:
                continue
            if status != "downloaded" or not path:
                report["not_downloaded"] += 1
            elif existing_paths is not None:
                norm_path = path.replace("\\", "/").lstrip("./").lower()
                if norm_path not in existing_paths and not (data_root / path).is_file():
                    report["missing_file"] += 1
                else:
                    faces.append(PrintingFace(printing.lower(), int(face), art, path, set_code, collector, name, oracle_id or ""))
                    seen.add(faces[-1].key)
            else:
                faces.append(PrintingFace(printing.lower(), int(face), art, path, set_code, collector, name, oracle_id or ""))
                seen.add(faces[-1].key)
    # A group whose other printings never downloaded has nothing to tell apart.
    by_art: dict[str, set[str]] = defaultdict(set)
    for face in faces:
        by_art[face.illustration_id].add(face.printing_id)
    faces = [face for face in faces if len(by_art[face.illustration_id]) > 1]
    return faces, report


def load_set_photos(root: Path, *, review: Counter[str] | None = None,
                    shared: set[str] | None = None) -> list[SetPhoto]:
    """Photos under ``root`` whose set was checked (``PrintingReviewedUtc``) and whose four corners are drawn."""
    photos: list[SetPhoto] = []
    for identity_path in sorted(root.rglob("*._identity.json")):
        try:
            identity = json.loads(identity_path.read_text(encoding="utf-8-sig"))
        except (OSError, ValueError):
            continue
        if identity.get("Status") not in LABEL_STATUSES or not identity.get("OracleId") or not identity.get("PrintingId"):
            continue
        if identity.get("PrintingUnreadableUtc") or identity.get("PrintingProxyUtc"):
            if review is not None:
                review["proxy" if identity.get("PrintingProxyUtc") else "unreadable"] += 1
            continue
        if not identity.get("PrintingReviewedUtc") and review is None:
            continue
        annotation_path = identity_path.with_name(identity_path.name.replace("._identity.json", "._annotations.json"))
        if not annotation_path.is_file():
            continue
        try:
            annotation = json.loads(annotation_path.read_text(encoding="utf-8-sig"))
        except (OSError, ValueError):
            continue
        if not annotation.get("CardPresent") or any(not annotation.get(name) for name in CORNER_NAMES) \
                or not identity.get("ImageFile"):
            continue
        image_path = identity_path.parent / identity["ImageFile"]
        if image_path.parent == identity_path.parent and image_path.is_file():
            if not identity.get("PrintingReviewedUtc"):
                if review is not None and shared is not None and identity["PrintingId"].lower() in shared:
                    review["pending"] += 1
                continue
            photos.append(SetPhoto(image_path, tuple((annotation[name]["X"], annotation[name]["Y"]) for name in CORNER_NAMES),
                                   identity["OracleId"].lower(), identity["PrintingId"].lower(), identity["PrintingReviewedUtc"]))
    return photos


def _camera_split(data_root: Path, faces: Sequence[PrintingFace], *, review: Counter[str] | None = None,
                  shared: set[str] | None = None) -> tuple[PhotoSplit, list[SetPhoto], list[SetPhoto]]:
    camera = data_root / "training" / "camera"
    labelled = load_set_photos(camera / "imports", review=review, shared=shared)
    benchmark = load_set_photos(camera / "benchmark")
    printings = {face.printing_id for face in faces}
    eligible = [photo for photo in labelled if photo.printing_id in printings]
    split = split_photos(data_root, eligible, benchmark)
    return split, benchmark_cohort(benchmark), labelled


def _corner_box(width: int, height: int) -> list[tuple[float, float]]:
    return [(0., 0.), (width - 1., 0.), (width - 1., height - 1.), (0., height - 1.)]


def _warp(image: Image.Image, corners: Sequence[tuple[float, float]], fill: tuple[int, int, int] = (0, 0, 0)) -> Image.Image:
    """The quadrilateral ``corners`` (pixels: top-left, top-right, bottom-right, bottom-left) as a CARD_SIZE card."""
    coefficients = _homography(_corner_box(*CARD_SIZE), list(corners))
    return image.transform(CARD_SIZE, Image.Transform.PERSPECTIVE, coefficients, Image.Resampling.BILINEAR,
                           fillcolor=fill)


def photo_card(frame: Image.Image, corners: Sequence[tuple[float, float]], jitter: float = 0.) -> Image.Image:
    """The card in a photo as the phone sees it: the photo shrunk to the VGA frame, then rectified."""
    frame = Image.fromarray(phone_frame(frame))
    width, height = frame.size
    points = [((x + random.uniform(-jitter, jitter)) * (width - 1), (y + random.uniform(-jitter, jitter)) * (height - 1))
              for x, y in corners]
    return _warp(frame, points)


def expo_card(image: Image.Image, corners: Sequence[tuple[float, float]]) -> Tensor:
    """Match rectifyCard in the app, including integer sample locations and black padding."""
    frame = phone_frame(image)
    height, width = frame.shape[:2]
    points = [(x * (width - 1), y * (height - 1)) for x, y in corners]
    a, b, c, d, e, f, g, h = _homography(_corner_box(*CARD_SIZE), points)
    y, x = np.ogrid[:CARD_SIZE[1], :CARD_SIZE[0]]
    denominator = g * x + (h * y + 1.)
    with np.errstate(divide="ignore", invalid="ignore"):
        u = (a * x + (b * y + c)) / denominator
        v = (d * x + (e * y + f)) / denominator
    valid = (u >= 0) & (u <= width - 1) & (v >= 0) & (v <= height - 1)
    u, v = np.where(valid, u, 0.), np.where(valid, v, 0.)
    x0, y0 = u.astype(np.intp), v.astype(np.intp)
    x1, y1 = np.minimum(x0 + 1, width - 1), np.minimum(y0 + 1, height - 1)
    fx, fy = (u - x0)[..., None], (v - y0)[..., None]
    rgb = (frame[y0, x0] * ((1 - fx) * (1 - fy)) + frame[y0, x1] * (fx * (1 - fy))
           + frame[y1, x0] * ((1 - fx) * fy) + frame[y1, x1] * (fx * fy))
    rgb[~valid] = 0.
    return torch.from_numpy((rgb * (1. / 255.)).astype(np.float32)).permute(2, 0, 1)


def _card_width(photo: SetPhoto, size: tuple[int, int]) -> int:
    width, height = phone_frame_size(*size)
    points = [(x * (width - 1), y * (height - 1)) for x, y in photo.corners]
    return round((math.dist(points[0], points[1]) + math.dist(points[2], points[3])) / 2)


def _reference(data_root: Path, face: PrintingFace) -> Image.Image:
    source_path = data_root / face.image_path
    cached = data_root / REFERENCE_CACHE / face.image_path
    with contextlib.suppress(OSError):
        if cached.stat().st_mtime >= source_path.stat().st_mtime:
            with Image.open(cached) as image:
                return image.convert("RGB")
    with Image.open(source_path) as source:
        image = source.convert("RGB").resize(REFERENCE_SIZE, Image.Resampling.LANCZOS)
    temporary = cached.with_name(f"{cached.name}.{os.getpid()}.tmp")
    # Only a cache: a full or read-only disk leaves training on the slow path.
    with contextlib.suppress(OSError):
        cached.parent.mkdir(parents=True, exist_ok=True)
        image.save(temporary, "JPEG", quality=95, subsampling=0)
        temporary.replace(cached)
        # Select checkpoints against the same JPEG pixels used on subsequent reads and during export.
        with Image.open(cached) as saved:
            return saved.convert("RGB")
    with contextlib.suppress(OSError):
        temporary.unlink(missing_ok=True)
    return image


def _scan_view(image: Image.Image, rng: random.Random) -> Image.Image:
    """A scan as a photo's rectified card: corners a little off (some background shows, or some border is lost)."""
    width, height = image.size
    points = [(x + rng.uniform(-CORNER_JITTER, CORNER_JITTER) * width, y + rng.uniform(-CORNER_JITTER, CORNER_JITTER) * height)
              for x, y in _corner_box(width, height)]
    background = tuple(rng.randrange(256) for _ in range(3))
    return _warp(image, points, background)


_COLOUR = transforms.RandomApply([transforms.ColorJitter(contrast=0.15, saturation=0.15, hue=0.03)], p=0.5)


_CARD_GRID_CACHE: dict[torch.device, tuple[Tensor, Tensor, Tensor, Tensor]] = {}


def _card_warp_constants(device: torch.device) -> tuple[Tensor, Tensor, Tensor, Tensor]:
    """Cached normalized [-1, 1] constants (dest_homog, dx_base, dy_base, base_corners) per device."""
    cached = _CARD_GRID_CACHE.get(device)
    if cached is None:
        w, h = CARD_SIZE
        xs = torch.linspace(-1.0, 1.0, w, device=device, dtype=torch.float32)
        ys = torch.linspace(-1.0, 1.0, h, device=device, dtype=torch.float32)
        gy, gx = torch.meshgrid(ys, xs, indexing="ij")
        dest_homog = torch.stack((gx, gy, torch.ones_like(gx)), dim=-1)
        dx_base = torch.tensor((-1.0, 1.0, 1.0, -1.0), device=device, dtype=torch.float32)
        dy_base = torch.tensor((-1.0, -1.0, 1.0, 1.0), device=device, dtype=torch.float32)
        base_corners = torch.stack((dx_base, dy_base), dim=-1)
        cached = (dest_homog, dx_base, dy_base, base_corners)
        _CARD_GRID_CACHE[device] = cached
    return cached


def _batched_homography_grids(src_norm_corners: Tensor, device: torch.device, *, scan: bool = False) -> Tensor:
    """Solve [B, 4, 2] normalized [-1, 1] source corners -> [B, H_card, W_card, 2] grid_sample sampling grids.

    Destination corners are [(-1, -1), (1, -1), (1, 1), (-1, 1)], keeping the 8x8 system well-conditioned in FP32.
    """
    dest, dx_base, dy_base, _ = _card_warp_constants(device)
    batch = src_norm_corners.shape[0]
    u = src_norm_corners[:, :, 0]  # [B, 4]
    v = src_norm_corners[:, :, 1]  # [B, 4]
    dx = dx_base.unsqueeze(0).expand(batch, 4)
    dy = dy_base.unsqueeze(0).expand(batch, 4)
    ones = torch.ones_like(dx)
    zeros = torch.zeros_like(dx)

    row_u = torch.stack((dx, dy, ones, zeros, zeros, zeros, -u * dx, -u * dy), dim=-1)  # [B, 4, 8]
    row_v = torch.stack((zeros, zeros, zeros, dx, dy, ones, -v * dx, -v * dy), dim=-1)  # [B, 4, 8]
    A = torch.cat((row_u, row_v), dim=1)  # [B, 8, 8]
    b = torch.cat((u, v), dim=1)  # [B, 8]
    # Scan jitter is bounded to 4% of the unit square, so the quad cannot collapse. Avoid the
    # CUDA error-check barrier here. Keep singularity checks for user-annotated corners.
    h_vec = torch.linalg.solve_ex(A, b).result if scan else torch.linalg.solve(A, b)
    H = torch.cat((h_vec, torch.ones((batch, 1), device=device, dtype=torch.float32)), dim=1).view(batch, 3, 3)

    proj = torch.einsum("hwc,boc->bhwo", dest, H)
    return proj[..., :2] / proj[..., 2:3]


def _gpu_scan_pair_views(scans_u8: Tensor) -> Tensor:
    """Generate 2 jittered perspective-warped + ColorJittered views per [N, 3, 492, 352] scan on GPU.

    Returns [2*N, 3, 448, 320] float32 in [0, 1], ready for CameraDegradation.
    """
    n = scans_u8.shape[0]
    device = scans_u8.device
    _, _, _, base = _card_warp_constants(device)
    src_f32 = scans_u8.to(dtype=torch.float32) * (1.0 / 255.0)
    total = 2 * n
    # Source corners in [-1, 1], jittered by +/- 2 * CORNER_JITTER (matches +/- CORNER_JITTER * size in pixel space).
    jitter = (torch.rand((total, 4, 2), device=device, dtype=torch.float32) * 2.0 - 1.0) * (2.0 * CORNER_JITTER)
    grids = _batched_homography_grids(base.unsqueeze(0) + jitter, device, scan=True)
    # Random RGB background fill via zero-padded centered grid_sample (exact match to PIL fillcolor=bg).
    bg = torch.randint(0, 256, (total, 3, 1, 1), device=device).to(dtype=torch.float32) * (1.0 / 255.0)
    # Broadcast both backgrounds over the same source instead of duplicating the float scan batch.
    centered = (src_f32.unsqueeze(0) - bg.view(2, n, 3, 1, 1)).flatten(0, 1)
    warped = F.grid_sample(centered, grids, mode="bilinear", padding_mode="zeros", align_corners=True)
    warped.add_(bg).clamp_(0.0, 1.0)
    return gpu_color_jitter(warped, contrast=0.15, saturation=0.15, hue=0.03, p=0.5)


def _light_real_augment(images: Tensor) -> Tensor:
    """Gentle camera-like perturbations for real phone photos without destroying tiny set symbols."""
    out = gpu_color_jitter(images, brightness=0.25, contrast=0.25, saturation=0.2, hue=0.03, p=0.8)
    count = out.shape[0]
    device = out.device
    # Mild Gaussian focus variation (never heavy downscaling, since phone frames are already 480x640).
    blur_idx = (torch.rand(count) < 0.25).nonzero().view(-1)
    if len(blur_idx):
        blur_idx = blur_idx.to(device)
        sigmas = 0.35 + 0.55 * torch.rand(len(blur_idx), 1, 1, 1, device=device)
        out[blur_idx] = _convolve_separable_gaussian(out[blur_idx], sigmas, kernel_size=7)
    # Light sleeve haze/glare.
    haze_idx = (torch.rand(count) < 0.25).nonzero().view(-1)
    if len(haze_idx):
        haze_idx = haze_idx.to(device)
        out[haze_idx] = 0.5 * out[haze_idx] + 0.5 * _haze(out[haze_idx])
    # Small random occlusions (fingers, sleeve edges).
    occ_idx = (torch.rand(count) < 0.10).nonzero().view(-1)
    if len(occ_idx):
        occ_idx = occ_idx.to(device)
        out[occ_idx] = _occlude(out[occ_idx])
    return out.clamp(0.0, 1.0)


def _stack_frames(frames: list[Tensor], device: torch.device) -> Tensor:
    """Stage only this batch in pinned memory, never the entire photo collection."""
    if device.type != "cuda":
        return torch.stack(frames).to(device)
    batch = torch.empty((len(frames), *frames[0].shape), dtype=torch.uint8, pin_memory=True)
    torch.stack(frames, out=batch)
    return batch.to(device, non_blocking=True)


def _gpu_real_photo_views(
    frames_u8: Sequence[Tensor],
    corners_list: Sequence[tuple[tuple[float, float], ...]],
    indices: Sequence[int],
    device: torch.device,
    scan_frames_u8: Sequence[Tensor | None] | None = None,
) -> Tensor:
    """Warp real photo views on GPU, pairing each single-face photo with its matching Scryfall scan when available.

    Pairing (real_photo, clean_scan) directly aligns real phone embeddings to the clean scan prototypes used at
    inference time via supervised contrastive loss. Multi-face photos (where ``scan_frames_u8[i] is None``) fall back
    to two independently jittered real-photo views.
    Returns [2*len(indices), 3, 448, 320] float32 in [0, 1] ordered [first_0..first_{k-1}, second_0..second_{k-1}].
    """
    k = len(indices)
    out = torch.empty((2 * k, 3, CARD_SIZE[1], CARD_SIZE[0]), device=device, dtype=torch.float32)
    by_shape: dict[tuple[int, int], list[tuple[int, bool]]] = defaultdict(list)
    scan_slots: list[tuple[int, Tensor]] = []
    for pos, p_idx in enumerate(indices):
        f = frames_u8[p_idx]
        matched_scan = scan_frames_u8[p_idx] if scan_frames_u8 is not None else None
        has_scan = matched_scan is not None
        by_shape[(int(f.shape[1]), int(f.shape[2]))].append((pos, has_scan))
        if has_scan:
            scan_slots.append((pos + k, matched_scan))
    for entries in by_shape.values():
        real_positions = [pos for pos, _ in entries]
        second_real_positions = [pos for pos, has_scan in entries if not has_scan]
        all_photo_indices = [indices[pos] for pos in real_positions] + [indices[pos] for pos in second_real_positions]
        dst_slots = real_positions + [pos + k for pos in second_real_positions]
        batch_u8 = _stack_frames([frames_u8[p_idx] for p_idx in all_photo_indices], device)
        src_f32 = batch_u8.to(dtype=torch.float32) * (1.0 / 255.0)
        c_arr = torch.tensor([corners_list[i] for i in all_photo_indices], dtype=torch.float32).to(device, non_blocking=True)
        c_norm = c_arr * 2.0 - 1.0
        jitter = (torch.rand((len(all_photo_indices), 4, 2), device=device, dtype=torch.float32) * 2.0 - 1.0) * (
            2.0 * REAL_CORNER_JITTER
        )
        grids = _batched_homography_grids(c_norm + jitter, device)
        warped = F.grid_sample(src_f32, grids, mode="bilinear", padding_mode="zeros", align_corners=True).clamp(0.0, 1.0)
        out[torch.tensor(dst_slots).to(device, non_blocking=True)] = _light_real_augment(warped)
    if scan_slots:
        _, _, _, base = _card_warp_constants(device)
        s_count = len(scan_slots)
        s_u8 = _stack_frames([t for _, t in scan_slots], device)
        s_f32 = s_u8.to(dtype=torch.float32) * (1.0 / 255.0)
        # Light corner jitter on the matching scan so the real photo aligns to clean/near-clean reference scans.
        s_jitter = (torch.rand((s_count, 4, 2), device=device, dtype=torch.float32) * 2.0 - 1.0) * CORNER_JITTER
        s_grids = _batched_homography_grids(base.unsqueeze(0) + s_jitter, device, scan=True)
        s_warped = F.grid_sample(s_f32, s_grids, mode="bilinear", padding_mode="border", align_corners=True).clamp(0.0, 1.0)
        s_warped = gpu_color_jitter(s_warped, contrast=0.1, saturation=0.1, hue=0.02, p=0.4)
        out[torch.tensor([slot for slot, _ in scan_slots]).to(device, non_blocking=True)] = s_warped
    return out


def _reference_u8_tensor(data_root: Path, face: PrintingFace, verified_cache: set[str] | None = None) -> Tensor:
    """Fast uint8 [3, 492, 352] cached reference scan via torchvision.io.decode_jpeg (Windows Unicode safe)."""
    cached = data_root / REFERENCE_CACHE / face.image_path
    use_cached = verified_cache is not None and face.image_path in verified_cache
    if not use_cached:
        source_path = data_root / face.image_path
        with contextlib.suppress(OSError):
            if cached.stat().st_mtime >= source_path.stat().st_mtime:
                use_cached = True
                if verified_cache is not None:
                    verified_cache.add(face.image_path)
    if use_cached:
        with contextlib.suppress(OSError, RuntimeError):
            raw = cached.read_bytes()
            buf = torch.frombuffer(bytearray(raw), dtype=torch.uint8)
            tensor = tv_io.decode_jpeg(buf, mode=tv_io.ImageReadMode.RGB)
            if tensor.shape[1] == REFERENCE_SIZE[1] and tensor.shape[2] == REFERENCE_SIZE[0]:
                return tensor
    image = _reference(data_root, face)
    if verified_cache is not None and cached.is_file():
        verified_cache.add(face.image_path)
    return TF.pil_to_tensor(image)


class _RawScanDataset(Dataset[tuple[Tensor, int]]):
    """Single uint8 [3, 492, 352] scan per face; perspective warps, ColorJitter, and CameraDegradation run on GPU."""

    def __init__(self, data_root: Path, faces: Sequence[PrintingFace]) -> None:
        self.data_root, self.faces = data_root, list(faces)
        self._verified_cache: set[str] = set()

    def __len__(self) -> int:
        return len(self.faces)

    def __getitem__(self, index: int) -> tuple[Tensor, int]:
        return _reference_u8_tensor(self.data_root, self.faces[index], self._verified_cache), index


def _preload_real_photo_frames(photos: Sequence[SetPhoto], workers: int) -> list[Tensor]:
    """Decode all training real photos once into compact [3, H, W] uint8 VGA phone_frames in RAM."""
    def decode_one(photo: SetPhoto) -> Tensor:
        with Image.open(photo.image_path) as source:
            frame = phone_frame(source)
        return torch.from_numpy(np.ascontiguousarray(frame.transpose(2, 0, 1)))

    if workers > 0 and len(photos) > 4:
        with ThreadPoolExecutor(max_workers=min(8, workers)) as pool:
            return list(pool.map(decode_one, photos))
    return [decode_one(photo) for photo in photos]


class _EndlessIndexBatches:
    """Shuffle & yield index batches of size ``batch_size`` indefinitely, optionally weighted by set frequency."""

    def __init__(self, count: int, batch_size: int, weights: Sequence[float] | None = None) -> None:
        self.count = count
        self.batch_size = batch_size
        self._weights = np.asarray(weights, dtype=np.float64) if weights is not None else None
        if self._weights is not None:
            total = float(self._weights.sum())
            self._weights = (self._weights / total) if total > 0 else None
        self._order: list[int] = []
        self._pos = 0

    def next_batch(self) -> list[int]:
        if self._weights is not None and self.count > self.batch_size:
            chosen = np.random.choice(self.count, size=self.batch_size, replace=False, p=self._weights)
            return [int(i) for i in chosen]
        if self._pos + self.batch_size > len(self._order):
            self._order = list(range(self.count))
            random.shuffle(self._order)
            self._pos = 0
        batch = self._order[self._pos : self._pos + self.batch_size]
        self._pos += self.batch_size
        return batch


def _set_balanced_weights(photos: Sequence[SetPhoto], faces: Sequence[PrintingFace]) -> list[float]:
    """Square-root inverse set-frequency weights (capped at 4x median) so 2 dominant sets don't drown out phone scans."""
    set_by_printing = {face.printing_id: face.set_code for face in faces}
    counts: dict[str, int] = defaultdict(int)
    for photo in photos:
        counts[set_by_printing.get(photo.printing_id, "")] += 1
    raw = [1.0 / math.sqrt(max(1, counts[set_by_printing.get(photo.printing_id, "")])) for photo in photos]
    if not raw:
        return []
    median_w = float(np.median(raw))
    cap = 4.0 * median_w if median_w > 0 else 1.0
    return [min(w, cap) for w in raw]


def _printing_balanced_weights(photos: Sequence[SetPhoto], faces: Sequence[PrintingFace]) -> list[float]:
    """Share each printing's mass across repeated captures, then temper sets with many distinct printings."""
    by_id = {face.printing_id: face.set_code for face in faces}
    shots: dict[str, int] = defaultdict(int)
    for photo in photos:
        shots[photo.printing_id] += 1
    diversity: dict[str, int] = defaultdict(int)
    for pid in shots:
        diversity[by_id[pid]] += 1
    raw = [1. / (shots[p.printing_id] * math.sqrt(diversity[by_id[p.printing_id]])) for p in photos]
    cap = 4. * float(np.median(raw)) if raw else 0.
    return [min(weight, cap) for weight in raw]


def _preload_matching_scans(
    data_root: Path, photos: Sequence[SetPhoto], faces: Sequence[PrintingFace], workers: int
) -> list[Tensor | None]:
    """For each single-face training photo, preload its Scryfall reference scan [3, 492, 352] uint8 in RAM."""
    by_printing: dict[str, list[int]] = defaultdict(list)
    for index, face in enumerate(faces):
        by_printing[face.printing_id].append(index)
    unique_face_indices = {
        by_printing[photo.printing_id][0]
        for photo in photos
        if len(by_printing.get(photo.printing_id, ())) == 1 and faces[by_printing[photo.printing_id][0]].image_path
    }
    if not unique_face_indices:
        return [None] * len(photos)

    def load_face(face_idx: int) -> tuple[int, Tensor]:
        return face_idx, _reference_u8_tensor(data_root, faces[face_idx])

    loaded: dict[int, Tensor] = {}
    if workers > 0 and len(unique_face_indices) > 4:
        with ThreadPoolExecutor(max_workers=min(8, workers)) as pool:
            for face_idx, tensor in pool.map(load_face, sorted(unique_face_indices)):
                loaded[face_idx] = tensor
    else:
        for face_idx in sorted(unique_face_indices):
            _, tensor = load_face(face_idx)
            loaded[face_idx] = tensor
    result: list[Tensor | None] = []
    for photo in photos:
        cands = by_printing.get(photo.printing_id, ())
        result.append(loaded.get(cands[0]) if len(cands) == 1 else None)
    return result


def _camera_candidates(photos, faces):
    by_printing, by_art = defaultdict(list), defaultdict(list)
    for i, face in enumerate(faces):
        if face.image_path:
            by_printing[face.printing_id].append(i)
            by_art[face.illustration_id].append(i)
    eligible = []
    for photo in photos:
        candidates = sorted({i for anchor in by_printing[photo.printing_id]
                             for i in by_art[faces[anchor].illustration_id]
                             if not faces[i].oracle_id or faces[i].oracle_id == photo.oracle_id})
        printings = {faces[i].printing_id for i in candidates}
        if photo.printing_id in printings and len(printings) >= 2:
            eligible.append((photo, candidates))
    return eligible


class _ValidationEvaluator:
    """Preload validation photos and only their candidate scans for per-epoch scoring."""

    def __init__(
        self,
        data_root: Path,
        photos: Sequence[SetPhoto],
        faces: Sequence[PrintingFace],
        workers: int,
    ) -> None:
        self.eligible = _camera_candidates(photos, faces)
        self.metrics = {}
        needed_faces = {i for _, candidates in self.eligible for i in candidates}
        self.faces = faces
        self.face_ids = sorted(needed_faces)
        self.face_to_local = {fid: i for i, fid in enumerate(self.face_ids)}
        self.photo_tensors: list[Tensor] = []
        self.scan_tensors: list[Tensor] = []
        if len(self.eligible) < MIN_VALIDATION_FOR_SELECTION:
            return

        def load_photo(item: tuple[SetPhoto, list[int]]) -> tuple[Tensor, int]:
            photo, _ = item
            with Image.open(photo.image_path) as source:
                return expo_card(source.convert("RGB"), photo.corners), _card_width(photo, source.size)

        def load_clean_scan(face_idx: int) -> Tensor:
            return TF.pil_to_tensor(_reference(data_root, faces[face_idx]).resize(CARD_SIZE, Image.Resampling.BICUBIC))

        if workers > 0:
            with ThreadPoolExecutor(max_workers=min(8, workers)) as pool:
                crops = list(pool.map(load_photo, self.eligible))
                self.scan_tensors = list(pool.map(load_clean_scan, self.face_ids))
        else:
            crops = [load_photo(item) for item in self.eligible]
            self.scan_tensors = [load_clean_scan(fid) for fid in self.face_ids]
        self.photo_tensors = [crop for crop, _ in crops]
        self.widths = [width for _, width in crops]

    @property
    def active(self) -> bool:
        return len(self.photo_tensors) >= MIN_VALIDATION_FOR_SELECTION

    @torch.inference_mode()
    def evaluate(self, model: EmbeddingNetwork, device: torch.device, norm_mean: Tensor, norm_std: Tensor) -> tuple[float, float]:
        """Return (val_top1, val_margin_mean) on the held-out real validation split."""
        was_training = model.training
        model.eval()
        try:
            ref_chunks: list[Tensor] = []
            for start in range(0, len(self.scan_tensors), 128):
                batch = torch.stack(self.scan_tensors[start : start + 128]).to(device, non_blocking=True)
                x = (batch.float() / 255.0 - norm_mean) / norm_std
                ref_chunks.append(model(x))
            # The shipped reference table stores half-precision rows. Queries stay in float32.
            refs = torch.cat(ref_chunks).half().cpu().float()

            q_chunks: list[Tensor] = []
            for start in range(0, len(self.photo_tensors), 128):
                batch = torch.stack(self.photo_tensors[start : start + 128]).to(device, non_blocking=True)
                q_chunks.append(model((batch - norm_mean) / norm_std))
            queries = torch.cat(q_chunks).cpu()
        finally:
            if was_training:
                model.train()

        correct = 0
        margins: list[float] = []
        multi, small, accepted = [], [], []
        for (photo, candidates), query, width in zip(self.eligible, queries, self.widths, strict=True):
            scores: dict[str, float] = {}
            for fid in candidates:
                score = float(refs[self.face_to_local[fid]] @ query)
                pid = self.faces[fid].printing_id
                scores[pid] = max(score, scores.get(pid, -1.0))
            best_pid = max(scores, key=scores.__getitem__)
            if best_pid == photo.printing_id:
                correct += 1
            sets = {self.faces[i].printing_id: self.faces[i].set_code for i in candidates}
            if len(set(sets.values())) > 1:
                hit = sets[best_pid] == sets[photo.printing_id]
                multi.append(hit)
                if width < 180:
                    small.append(hit)
                confidence = 1. / sum(math.exp(CONFIDENCE_SCALE * (s - scores[best_pid])) for s in scores.values())
                if confidence >= .90:
                    accepted.append(hit)
            wrong_scores = [v for pid, v in scores.items() if pid != photo.printing_id]
            if wrong_scores:
                margins.append(scores[photo.printing_id] - max(wrong_scores))
        val_top1 = correct / len(self.eligible)
        val_margin = float(np.mean(margins)) if margins else 0.0
        self.metrics = {
            "multi_set_photos": len(multi), "multi_set_top1": sum(multi) / len(multi) if multi else None,
            "small_photos": len(small), "small_top1": sum(small) / len(small) if small else None,
            "multi_set_precision": sum(accepted) / len(accepted) if accepted else None,
            "multi_set_coverage": len(accepted) / len(multi) if multi else None,
            "multi_set_wrong": len(accepted) - sum(accepted),
        }
        return val_top1, val_margin


class ScanPairDataset(Dataset[tuple[Tensor, Tensor, int]]):
    """Two uint8 views of each printing face's scan; CameraDegradation runs on the training device."""

    def __init__(self, data_root: Path, faces: Sequence[PrintingFace]) -> None:
        self.data_root, self.faces = data_root, list(faces)

    def __len__(self) -> int:
        return len(self.faces)

    def __getitem__(self, index: int) -> tuple[Tensor, Tensor, int]:
        image = _reference(self.data_root, self.faces[index])
        rng = random.Random()
        return (TF.pil_to_tensor(_COLOUR(_scan_view(image, rng))), TF.pil_to_tensor(_COLOUR(_scan_view(image, rng))),
                index)


class PhotoPairDataset(Dataset[tuple[Tensor, Tensor, int]]):
    """Two views of each labelled photo (the corners jittered differently), already normalized."""

    def __init__(self, photos: Sequence[SetPhoto]) -> None:
        self.photos = list(photos)
        self.transform = transforms.Compose([
            transforms.RandomApply([transforms.ColorJitter(brightness=0.2, contrast=0.2, saturation=0.15, hue=0.02)], p=0.7),
            transforms.ToTensor(), transforms.Normalize(NORMALIZE_MEAN, NORMALIZE_STD)])

    def __len__(self) -> int:
        return len(self.photos)

    def __getitem__(self, index: int) -> tuple[Tensor, Tensor, int]:
        photo = self.photos[index]
        with Image.open(photo.image_path) as source:
            frame = source.convert("RGB")
        return (self.transform(photo_card(frame, photo.corners, CORNER_JITTER / 2)),
                self.transform(photo_card(frame, photo.corners, CORNER_JITTER / 2)), index)


class GroupBatchSampler(Sampler[list[int]]):
    """Batches of whole artwork groups (at most GROUP_CAP printings each), so other printings are the negatives."""

    def __init__(self, faces: Sequence[PrintingFace], batch_size: int, seed: int = 20261129) -> None:
        groups: dict[str, list[int]] = defaultdict(list)
        for index, face in enumerate(faces):
            # A resumed run's class whose image is gone keeps its head row but has no scan to draw.
            if face.image_path:
                groups[face.illustration_id].append(index)
        self.groups, self.batch_size = list(groups.values()), batch_size
        self.batches: list[list[int]] = []
        self.plan_epoch(seed)

    def plan_epoch(self, seed: int) -> None:
        # Whole groups leave gaps. Plan their actual batches so progress cannot exceed 100%.
        rng = random.Random(seed)
        self.batches = []
        batch: list[int] = []
        for group in rng.sample(self.groups, len(self.groups)):
            # A small batch (after an out-of-memory retry) still takes a group, never an empty batch.
            members = rng.sample(group, min(GROUP_CAP, self.batch_size, len(group)))
            if batch and len(batch) + len(members) > self.batch_size:
                self.batches.append(batch)
                batch = []
            batch.extend(members)
        if len(batch) >= 2:
            self.batches.append(batch)

    def __iter__(self) -> Iterator[list[int]]:
        return iter(self.batches)

    def __len__(self) -> int:
        return len(self.batches)


def _normalize(views: Tensor) -> Tensor:
    return TF.normalize(views, NORMALIZE_MEAN, NORMALIZE_STD)


def _classes(output: Path, faces: list[PrintingFace], resuming: bool) -> list[PrintingFace]:
    """The run's classes: fixed when it started, so a resumed run keeps its head even if more images arrived."""
    path = output / "printings.json"
    if resuming and path.is_file():
        known = {face.key: face for face in faces}
        saved = json.loads(path.read_text(encoding="utf-8"))["printings"]
        # A class whose image went away since the run started keeps its place (the head's row) without scans.
        missing = [item for item in saved if item["key"] not in known]
        if missing:
            emit("set_classes_missing_images", count=len(missing), example=missing[0]["key"])
        return [known.get(item["key"]) or PrintingFace(item["printing_id"], int(item["face_index"]),
                                                       item["illustration_id"], "", item["set_code"],
                                                       item["collector_number"], item["name"]) for item in saved]
    _write_json(path, {"set_schema_version": SET_SCHEMA_VERSION, "printings": [
        {"key": face.key, "printing_id": face.printing_id, "face_index": face.face_index,
         "illustration_id": face.illustration_id, "set_code": face.set_code,
         "collector_number": face.collector_number, "name": face.name} for face in faces]})
    return faces


def _photo_candidates(photos: Sequence[SetPhoto], faces: Sequence[PrintingFace]) -> tuple[list[SetPhoto], Tensor | None]:
    """The photos whose printing is a class, and each one's classes (that printing's faces), padded by repeats."""
    by_printing: dict[str, list[int]] = defaultdict(list)
    for index, face in enumerate(faces):
        by_printing[face.printing_id].append(index)
    kept = [photo for photo in photos if photo.printing_id in by_printing]
    if not kept:
        return [], None
    rows = [by_printing[photo.printing_id] for photo in kept]
    width = max(len(row) for row in rows)
    return kept, torch.tensor([row + row[:1] * (width - len(row)) for row in rows])


def _gpu_utilization(index: int) -> int | None:
    """Optional NVIDIA sample. A missing utility or unsupported counter must never stop a run."""
    try:
        result = subprocess.run(
            ["nvidia-smi", "-i", str(index), "--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"],
            capture_output=True, text=True, timeout=3, check=True,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        return int(result.stdout.strip())
    except (OSError, subprocess.SubprocessError, ValueError):
        return None


def train_set(data_root: Path, artifacts_root: Path, model_version: str, epochs: int, batch_size: int,
              learning_rate: float, workers: int, device_name: str, cuda_device_index: int | None, seed: int,
              resume: Path | None, recipe: str | None = None, early_stop: bool = False) -> dict[str, Any]:
    if epochs < 1 or batch_size < 8:
        raise ValueError("epochs must be positive and the batch at least 8 printings")
    torch.manual_seed(seed)
    random.seed(seed)
    np.random.seed(seed)
    data_root = data_root.resolve()
    output = artifacts_root / model_version
    output.mkdir(parents=True, exist_ok=True)
    found, excluded = load_printing_faces(data_root)
    faces = _classes(output, found, resume is not None)
    if len(faces) < 2:
        raise ValueError("Fewer than two printings share an artwork: download the printing images first")
    split, _, labelled = _camera_split(data_root, faces)
    photos, photo_candidates = _photo_candidates(split.training, faces)
    checkpoint = torch.load(resume, map_location="cpu", weights_only=False) if resume is not None else None
    previous = checkpoint["config"] if checkpoint is not None else {}
    if checkpoint is not None and recipe is not None and recipe != previous.get("recipe", "baseline"):
        raise ValueError("Cannot change the set recipe while resuming. Start a new run.")
    recipe = recipe or previous.get("recipe", "baseline")
    if checkpoint is not None:
        early_stop = previous.get("early_stop", False)
    hard_pairs = recipe in ("hard", "combined")
    combined = recipe == "combined"
    if combined and checkpoint is not None and previous.get("combined_revision") != 2:
        raise ValueError("The Combined recipe has changed. Choose Start Fresh to train Combined v2.")
    independent = (previous.get("independent_calibration", False) if checkpoint is not None else
                   min(len(split.validation), len(split.calibration)) >= MIN_VALIDATION_FOR_SELECTION)
    if combined:
        independent = True
    selection = split.validation if independent else split.validation + split.calibration
    val_evaluator = _ValidationEvaluator(data_root, selection, faces, workers)
    # At least two scans (one group) per batch, and the total still the batch asked for.
    real_pairs = min(REAL_PAIRS_PER_BATCH, len(photos), batch_size // 2 - 2)
    if combined:
        real_pairs = min(real_pairs, (batch_size // 2 - 2) // 2)
    early_stop = early_stop and val_evaluator.active
    emit("set_dataset", early_stop=early_stop, printings=len({face.printing_id for face in faces}), faces=len(faces),
         artworks=len({face.illustration_id for face in faces}), labelled_photos=len(labelled), benchmark_excluded=split.excluded,
         training_photos=len(photos), validation_photos=len(val_evaluator.eligible), recipe=recipe,
         calibration_photos=len(split.calibration) if independent else 0, **excluded)

    device = _device(device_name, cuda_device_index)
    enable_cuda_tf32(device)
    model = _network(recipe, EMBEDDING_DIM, pretrained=resume is None).to(device)
    head = ArcMarginProduct(EMBEDDING_DIM, len(faces)).to(device)
    groups = {art: index for index, art in enumerate(sorted({face.illustration_id for face in faces}))}
    face_groups_cpu = [groups[face.illustration_id] for face in faces]
    class_groups = torch.tensor(face_groups_cpu, device=device)
    printing_ids = {pid: index for index, pid in enumerate(sorted({face.printing_id for face in faces}))}
    class_printings = torch.tensor([printing_ids[face.printing_id] for face in faces], device=device)
    # Precompute compact artwork-member table so within-artwork cross-entropy runs on [B, ~12] instead of [B, 79,901].
    art_members: list[list[int]] = [[] for _ in range(len(groups))]
    face_pos_cpu = [0] * len(faces)
    for face_idx, art_idx in enumerate(face_groups_cpu):
        face_pos_cpu[face_idx] = len(art_members[art_idx])
        art_members[art_idx].append(face_idx)
    art_lengths_cpu = [len(members) for members in art_members]
    max_art_size = max(art_lengths_cpu)
    art_member_table = torch.zeros((len(groups), max_art_size), dtype=torch.long)
    for art_idx, members in enumerate(art_members):
        art_member_table[art_idx, :len(members)] = torch.tensor(members, dtype=torch.long)
    art_member_table = art_member_table.to(device)
    art_lengths = torch.tensor(art_lengths_cpu, dtype=torch.long, device=device)
    face_pos_in_art = torch.tensor(face_pos_cpu, dtype=torch.long, device=device)
    face_art_len_cpu = [art_lengths_cpu[art_idx] for art_idx in face_groups_cpu]
    photo_max_art_len_cpu = (
        [max(face_art_len_cpu[int(c)] for c in row) for row in photo_candidates.tolist()]
        if photo_candidates is not None else []
    )
    if photo_candidates is not None:
        photo_candidates = photo_candidates.to(device)
    optimizer = torch.optim.AdamW(list(model.parameters()) + list(head.parameters()), lr=learning_rate,
                                  weight_decay=1e-4, fused=(device.type == "cuda"))
    scheduler = torch.optim.lr_scheduler.CosineAnnealingLR(optimizer, T_max=epochs)
    config = {"set_schema_version": SET_SCHEMA_VERSION, "model_version": model_version, "card_size": list(CARD_SIZE),
              "embedding_dim": EMBEDDING_DIM, "classes": len(faces), "batch_size": batch_size, "epochs": epochs,
              "learning_rate": learning_rate, "seed": seed, "real_photos": len(photos),
              "camera_split": "oracle-v1", "split_fingerprint": split.fingerprint, "dataset_snapshot": SNAPSHOT,
              "benchmark_excluded": split.excluded,
              "real_photo_pairs_per_batch": real_pairs, "group_cap": GROUP_CAP,
              "validation_photos": len(val_evaluator.eligible), "recipe": recipe,
              "independent_calibration": independent, "calibration_photos": len(split.calibration) if independent else 0,
              "early_stop": early_stop, "selection_metric": "real_validation" if val_evaluator.active else "train_loss"}
    if combined:
        config.update(combined_revision=2, competitor_slots=real_pairs,
                      selection_metric="multi_set_goals" if val_evaluator.active else "train_loss")
    best_key = ()
    start_epoch, best_loss, best_val_score = 0, math.inf, -math.inf
    best_epoch = 0
    if checkpoint is not None:
        if checkpoint.get("config", {}).get("split_fingerprint") != split.fingerprint:
            raise ValueError("Camera split changed or checkpoint predates grouped validation. Start a new set run.")
        if checkpoint.get("config", {}).get("classes") != len(faces):
            raise ValueError("The checkpoint's printing classes don't match this run")
        model.load_state_dict(checkpoint["model_state"])
        head.load_state_dict(checkpoint["head_state"])
        optimizer.load_state_dict(checkpoint["optimizer_state"])
        for opt_state in optimizer.state.values():
            for opt_key, opt_val in opt_state.items():
                if isinstance(opt_val, Tensor):
                    opt_state[opt_key] = opt_val.to(device)
        scheduler.load_state_dict(checkpoint["scheduler_state"])
        start_epoch, best_loss = int(checkpoint["completed_epoch"]), float(checkpoint["best_loss"])
        best_val_score = float(checkpoint.get("best_val_score", -math.inf))
        best_key = tuple(checkpoint.get("best_selection_key", ()))
        best_epoch = int(checkpoint.get("best_epoch", start_epoch))
        # Fresh randomness for the remaining epochs, not a replay of epoch 1's batches and augmentations.
        torch.manual_seed(seed + start_epoch)
        random.seed(seed + start_epoch)
        np.random.seed(seed + start_epoch)
        emit("set_checkpoint_resumed", completed_epoch=start_epoch)
    save_snapshot(output, data_root, config, split, labelled, faces, resuming=checkpoint is not None)
    _write_json(output / "configuration.json", config)

    scan_budget = batch_size // 2 - real_pairs - (real_pairs if combined else 0)
    sampler = GroupBatchSampler(faces, scan_budget, seed + start_epoch)
    loader = DataLoader(_RawScanDataset(data_root, faces), batch_sampler=sampler,
                        num_workers=workers, pin_memory=device.type == "cuda",
                        prefetch_factor=4 if workers else None, persistent_workers=workers > 0)
    real_frames_ram: list[Tensor] | None = None
    real_scan_frames_ram: list[Tensor | None] | None = None
    real_corners: list[tuple[tuple[float, float], ...]] = []
    real_sampler: _EndlessIndexBatches | None = None
    competition = None
    if photos and real_pairs > 0:
        real_frames_ram = _preload_real_photo_frames(photos, workers)
        real_scan_frames_ram = _preload_matching_scans(data_root, photos, faces, workers)
        real_corners = [photo.corners for photo in photos]
        weighting = _printing_balanced_weights if recipe in ("balanced", "combined") else _set_balanced_weights
        weights = weighting(photos, faces)
        if combined:
            competition = SetCompetition(photos, faces, weights, device)
            weights = competition.weights
            if checkpoint is not None and checkpoint.get("mined_competitors") is not None:
                competition.hardest.copy_(checkpoint["mined_competitors"])
        real_sampler = _EndlessIndexBatches(len(photos), real_pairs, weights=weights)
    degrade = CameraDegradation()
    scaler = torch.amp.GradScaler("cuda", enabled=device.type == "cuda")
    norm_mean = torch.tensor(NORMALIZE_MEAN, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    norm_std = torch.tensor(NORMALIZE_STD, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    col_arange = torch.arange(max_art_size, device=device).unsqueeze(0)

    def save(path: Path, epoch: int) -> None:
        temporary = path.with_suffix(".tmp")
        torch.save({"set_schema_version": SET_SCHEMA_VERSION, "config": config, "completed_epoch": epoch,
                    "best_epoch": best_epoch, "best_loss": best_loss, "best_val_score": best_val_score,
                    "best_selection_key": best_key,
                    "mined_competitors": competition.hardest if competition is not None else None,
                    "model_state": model.state_dict(),
                    "head_state": head.state_dict(), "optimizer_state": optimizer.state_dict(),
                    "scheduler_state": scheduler.state_dict()}, temporary)
        temporary.replace(path)

    def plateau(epoch: int) -> bool:
        return early_stop and 12 <= epoch < epochs and epoch - best_epoch >= 5

    timer = TrainingTimer(epochs)
    for epoch in range(start_epoch + 1, epochs + 1):
        if plateau(epoch - 1):
            # A restart between saving the plateau checkpoint and advancing the Toolbox stage.
            emit("set_early_stopped", completed_epoch=epoch - 1, best_epoch=best_epoch)
            break
        if epoch > start_epoch + 1:
            sampler.plan_epoch(seed + epoch - 1)
        plan = competition.plan(sampler.batches, real_sampler) if competition is not None else None
        if plan is not None:
            emit("set_competitors", epoch=epoch, draws=sum(len(indices) for indices, _ in plan),
                 ranked=sum(len(pairs) for _, pairs in plan))
        timer.begin(epoch)
        started, batches = time.monotonic(), 0
        running_loss = torch.zeros((), device=device)
        reported = started
        model.train()
        head.train()
        waiting = time.monotonic()
        loader_seconds = 0.0
        for scans_u8_cpu, labels_cpu in loader:
            loader_seconds += time.monotonic() - waiting
            max_k = max(face_art_len_cpu[idx] for idx in labels_cpu.tolist())
            scans_u8 = scans_u8_cpu.to(device, non_blocking=True)
            scans = degrade(_gpu_scan_pair_views(scans_u8))
            pairs = plan[batches][1] if plan is not None else []
            if pairs:
                # One clean competitor view for ranking, plus its normal camera-degraded view.
                slots = sorted({slot for _, slot in pairs})
                scans[slots] = F.interpolate(scans_u8[slots].float() / 255., size=scans.shape[-2:],
                                             mode="bicubic", align_corners=False, antialias=True).clamp_(0., 1.)
            if hard_pairs and random.random() < 0.5:
                # Simulate a small card in a distant phone frame. Preserve one full-resolution view per pair.
                first, second = scans.chunk(2)
                width = random.choice((120, 160, 200))
                small = F.interpolate(second, size=(width * 7 // 5, width), mode="area")
                scans = torch.cat((first, F.interpolate(small, size=second.shape[-2:], mode="bilinear",
                                                        align_corners=False)))
            images = [(scans - norm_mean) / norm_std]
            labels = labels_cpu.to(device, non_blocking=True)
            labels = torch.cat((labels, labels))
            photo_indices_list: list[int] | None = None
            if real_sampler is not None and real_frames_ram is not None:
                photo_indices_list = plan[batches][0] if plan is not None else real_sampler.next_batch()
                for p_idx in photo_indices_list:
                    p_len = photo_max_art_len_cpu[p_idx]
                    if p_len > max_k:
                        max_k = p_len
                real_f32 = _gpu_real_photo_views(
                    real_frames_ram, real_corners, photo_indices_list, device, scan_frames_u8=real_scan_frames_ram
                )
                images.append((real_f32 - norm_mean) / norm_std)
            batch_images = torch.cat(images) if len(images) > 1 else images[0]
            optimizer.zero_grad(set_to_none=True)
            with torch.autocast(device_type=device.type, dtype=torch.float16, enabled=device.type == "cuda"):
                embeddings = model(batch_images)
            embeddings_f32 = embeddings.float()
            if photo_indices_list is not None:
                photo_indices_gpu = torch.tensor(photo_indices_list, dtype=torch.long).to(device, non_blocking=True)
                labels = torch.cat((labels, _real_targets(embeddings_f32[labels.shape[0]:].detach(),
                                                          photo_candidates[photo_indices_gpu],
                                                          head.weight.detach())))
            # Run F.linear in FP16 under autocast (never BF16!) while ArcMarginProduct keeps norm & target phi in FP32.
            with torch.autocast(device_type=device.type, dtype=torch.float16, enabled=device.type == "cuda"):
                logits = head(embeddings_f32, labels)
                global_loss = nn.functional.cross_entropy(logits, labels)
            # The task itself: pick the right printing among the artwork's printings only (gathered [B, max_k] vs [B, 79,901]).
            batch_arts = class_groups[labels]
            cand_idx = art_member_table[batch_arts, :max_k]
            valid = col_arange[:, :max_k] < art_lengths[batch_arts].unsqueeze(1)
            group_logits = logits.gather(1, cand_idx).float()
            artwork_loss = _artwork_loss(group_logits, valid, face_pos_in_art[labels])
            loss = (GLOBAL_LOSS_WEIGHT * global_loss.float()
                    + ARTWORK_LOSS_WEIGHT * artwork_loss
                    + CONTRASTIVE_WEIGHT * _supervised_contrastive_loss(embeddings_f32, labels, 0.07))
            if hard_pairs:
                loss = loss + _hard_pair_loss(embeddings_f32, labels, batch_arts, class_printings[labels])
            if pairs:
                start = 2 * len(labels_cpu)
                competition.observe(logits[start:start + real_pairs], photo_indices_gpu)
                loss = loss + reference_ranking_loss(embeddings_f32, len(labels_cpu), real_pairs, pairs)
            scaler.scale(loss).backward()
            scaler.step(optimizer)
            scaler.update()
            running_loss = running_loss + loss.detach()
            batches += 1
            # An epoch is thousands of batches (the first also caches every reference image): say it's moving.
            if batches == 1 or time.monotonic() - reported >= 10:
                reported = time.monotonic()
                emit("set_training_progress", epoch=epoch, epochs=epochs, batch=batches, batches=len(loader),
                     loss=float(running_loss.item()) / batches, **timer.progress(batches, len(loader)))
            if batches == 100 and device.type == "cuda":
                # Sample once per epoch, after warmup. No dependency on a Python NVML package.
                emit("set_gpu_sample", epoch=epoch, utilization_percent=_gpu_utilization(device.index),
                     peak_allocated_mib=round(torch.cuda.max_memory_allocated(device) / 2**20))
            waiting = time.monotonic()
        scheduler.step()
        epoch_loss = float(running_loss.item()) / max(1, batches)
        if not math.isfinite(epoch_loss):
            raise ValueError(f"Training diverged in epoch {epoch} (loss {epoch_loss}): resume from the last checkpoint "
                             "or start a new run with a lower learning rate")
        loss_improved = epoch_loss < best_loss - 1e-5
        if loss_improved:
            best_loss = epoch_loss
        val_fields: dict[str, Any] = {}
        if val_evaluator.active:
            val_top1, val_margin = val_evaluator.evaluate(model, device, norm_mean, norm_std)
            val_score = val_top1 + 0.25 * val_margin
            val_fields = {"val_top1": round(val_top1, 4), "val_margin": round(val_margin, 4)}
            if combined:
                key = selection_key(val_evaluator.metrics, val_top1, val_margin)
                improved = key > best_key
                if improved:
                    best_key = key
                val_fields.update(val_evaluator.metrics, selected=improved)
            else:
                improved = val_score > best_val_score + 1e-6
            if improved:
                best_val_score = val_score
        else:
            improved = loss_improved
        if improved:
            best_epoch = epoch
        last_path = output / "last.pt"
        save(last_path, epoch)
        if improved:
            hardlink_or_copy(last_path, output / "best.pt")
        emit("set_epoch_completed", epoch=epoch, epochs=epochs, loss=epoch_loss,
             elapsed_seconds=round(time.monotonic() - started, 1), loader_wait_seconds=round(loader_seconds, 2),
             **val_fields, **timer.finish())
        if plateau(epoch):
            emit("set_early_stopped", completed_epoch=epoch, best_epoch=best_epoch)
            break
    return {"model_version": model_version, "best_loss": best_loss}


def _load_model(checkpoint_path: Path, device: torch.device,
                split_fingerprint: str | None = None) -> tuple[dict[str, Any], EmbeddingNetwork]:
    checkpoint = torch.load(checkpoint_path, map_location="cpu", weights_only=False)
    if split_fingerprint is not None and checkpoint["config"].get("split_fingerprint") != split_fingerprint:
        raise ValueError("Cannot recalibrate on a different camera split. Start a new run or score the exported model.")
    config = checkpoint["config"]
    model = _network(config.get("recipe", "baseline"), int(config["embedding_dim"]), pretrained=False)
    model.load_state_dict(checkpoint["model_state"])
    return config, model.to(device).eval()


class _CleanScans(Dataset[Tensor]):
    def __init__(self, data_root: Path, faces: Sequence[PrintingFace]) -> None:
        self.data_root, self.faces = data_root, list(faces)

    def __len__(self) -> int:
        return len(self.faces)

    def __getitem__(self, index: int) -> Tensor:
        image = _reference(self.data_root, self.faces[index]).resize(CARD_SIZE, Image.Resampling.BICUBIC)
        return TF.pil_to_tensor(image)


class _SeededScanViews(Dataset[Tensor]):
    def __init__(self, data_root: Path, faces: Sequence[PrintingFace]) -> None:
        self.data_root, self.faces = data_root, list(faces)

    def __len__(self) -> int:
        return len(self.faces)

    def __getitem__(self, index: int) -> Tensor:
        face = self.faces[index]
        rng = random.Random(_hash(f"test:{face.key}"))
        return TF.pil_to_tensor(_scan_view(_reference(self.data_root, face), rng))


class _EvalScanPairDataset(Dataset[tuple[Tensor, Tensor]]):
    """Single-pass evaluation dataset: opens each cached reference scan once to emit both clean and seeded views."""

    def __init__(self, data_root: Path, faces: Sequence[PrintingFace]) -> None:
        self.data_root, self.faces = data_root, list(faces)

    def __len__(self) -> int:
        return len(self.faces)

    def __getitem__(self, index: int) -> tuple[Tensor, Tensor]:
        face = self.faces[index]
        ref = _reference(self.data_root, face)
        clean = TF.pil_to_tensor(ref.resize(CARD_SIZE, Image.Resampling.BICUBIC))
        rng = random.Random(_hash(f"test:{face.key}"))
        seeded = TF.pil_to_tensor(_scan_view(ref, rng))
        return clean, seeded


@torch.inference_mode()
def _embed(model: EmbeddingNetwork, dataset: Dataset, device: torch.device, batch_size: int, workers: int,
           degrade: CameraDegradation | None = None) -> Tensor:
    norm_mean = torch.tensor(NORMALIZE_MEAN, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    norm_std = torch.tensor(NORMALIZE_STD, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    eval_batch = max(batch_size, 256)
    vectors = []
    for views in DataLoader(dataset, batch_size=eval_batch, num_workers=workers,
                            pin_memory=device.type == "cuda", prefetch_factor=2 if workers else None):
        views = views.to(device, non_blocking=True)
        views = degrade(views) if degrade is not None else views.float() / 255
        with torch.autocast(device_type=device.type, dtype=torch.float16, enabled=device.type == "cuda" and degrade is not None):
            vectors.append(model((views - norm_mean) / norm_std).float())
    return torch.cat(vectors).cpu() if vectors else torch.empty((0, EMBEDDING_DIM))


@torch.inference_mode()
def _embed_eval_pairs(model: EmbeddingNetwork, data_root: Path, faces: Sequence[PrintingFace],
                      device: torch.device, batch_size: int, workers: int,
                      degrade: CameraDegradation) -> tuple[Tensor, Tensor]:
    """Embed both clean references (FP32 for ONNX parity) and degraded synthetic queries in one DataLoader pass."""
    norm_mean = torch.tensor(NORMALIZE_MEAN, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    norm_std = torch.tensor(NORMALIZE_STD, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    eval_batch = max(batch_size, 256)
    ref_chunks: list[Tensor] = []
    query_chunks: list[Tensor] = []
    loader = DataLoader(_EvalScanPairDataset(data_root, faces), batch_size=eval_batch, num_workers=workers,
                        pin_memory=device.type == "cuda", prefetch_factor=2 if workers else None)
    for clean_u8, seeded_u8 in loader:
        clean = (clean_u8.to(device, non_blocking=True).float() / 255 - norm_mean) / norm_std
        ref_chunks.append(model(clean).float())
        degraded = (degrade(seeded_u8.to(device, non_blocking=True)) - norm_mean) / norm_std
        with torch.autocast(device_type=device.type, dtype=torch.float16, enabled=device.type == "cuda"):
            query_chunks.append(model(degraded).float())
    references = torch.cat(ref_chunks).cpu() if ref_chunks else torch.empty((0, EMBEDDING_DIM))
    queries = torch.cat(query_chunks).cpu() if query_chunks else torch.empty((0, EMBEDDING_DIM))
    return references, queries


def _rank(query: Tensor, references: Tensor, candidates: Sequence[int], faces: Sequence[PrintingFace],
          scale: float = CONFIDENCE_SCALE) -> list[dict[str, Any]]:
    """Candidate printings best first; a printing scores its best face. Confidence is a softmax over printings."""
    scores: dict[str, float] = {}
    for index in candidates:
        score = float(references[index] @ query)
        printing = faces[index].printing_id
        scores[printing] = max(score, scores.get(printing, -1.))
    ranked = sorted(scores.items(), key=lambda item: -item[1])
    weights = np.exp(scale * (np.array([score for _, score in ranked]) - ranked[0][1]))
    # Apply the acceptance threshold before any display rounding.
    return [{"printing_id": printing, "score": round(score, 4), "confidence": float(weight / weights.sum())}
            for (printing, score), weight in zip(ranked, weights)]


def _fit_confidence_scale(raw_rows: Sequence[tuple[SetPhoto, list[tuple[str, float]]]]) -> float:
    """Calibrate softmax temperature (scale) by minimizing NLL on held-out real validation photos."""
    if len(raw_rows) < MIN_VALIDATION_FOR_SELECTION:
        return CONFIDENCE_SCALE
    samples: list[tuple[np.ndarray, int]] = []
    for photo, ranked in raw_rows:
        pids = [pid for pid, _ in ranked]
        if photo.printing_id not in pids:
            continue
        vals = np.array([score for _, score in ranked], dtype=np.float64)
        samples.append((vals, pids.index(photo.printing_id)))
    if len(samples) < MIN_VALIDATION_FOR_SELECTION:
        return CONFIDENCE_SCALE
    low, high = CALIBRATION_SCALE_RANGE
    grid = np.linspace(low, high, int(round((high - low) * 10)) + 1)
    best_scale, best_nll = CONFIDENCE_SCALE, math.inf
    for candidate in grid:
        scale = float(candidate)
        nll = 0.0
        for vals, true_idx in samples:
            logits = scale * (vals - vals.max())
            nll -= float(logits[true_idx] - np.log(np.exp(logits).sum()))
        if nll < best_nll:
            best_nll, best_scale = nll, scale
    return round(best_scale, 2)


def _real_raw_scores(model: EmbeddingNetwork, photos: Sequence[SetPhoto], references: Tensor, faces: Sequence[PrintingFace],
                     device: torch.device) -> list[tuple[SetPhoto, list[tuple[str, float]]]]:
    eligible = _camera_candidates(photos, faces)
    raw_rows: list[tuple[SetPhoto, list[tuple[str, float]]]] = []
    norm_mean = torch.tensor(NORMALIZE_MEAN, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    norm_std = torch.tensor(NORMALIZE_STD, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    for start in range(0, len(eligible), 64):
        chunk = eligible[start : start + 64]
        tensors = []
        for photo, _ in chunk:
            with Image.open(photo.image_path) as source:
                tensors.append(expo_card(source.convert("RGB"), photo.corners))
        batch = torch.stack(tensors).to(device, non_blocking=True)
        with torch.inference_mode():
            queries = model((batch - norm_mean) / norm_std).float().cpu()
        for (photo, candidates), query in zip(chunk, queries):
            scores: dict[str, float] = {}
            for index in candidates:
                score = float(references[index] @ query)
                printing = faces[index].printing_id
                scores[printing] = max(score, scores.get(printing, -1.0))
            raw_rows.append((photo, sorted(scores.items(), key=lambda item: -item[1])))
    return raw_rows


def _summarize_raw_scores(raw_rows: Sequence[tuple[SetPhoto, list[tuple[str, float]]]],
                          scale: float = CONFIDENCE_SCALE) -> dict[str, Any]:
    results = []
    for photo, ranked in raw_rows:
        scores_arr = np.array([score for _, score in ranked], dtype=np.float64)
        weights = np.exp(scale * (scores_arr - scores_arr[0]))
        confidence = float(weights[0] / weights.sum())
        predicted = ranked[0][0]
        results.append({"image": photo.image_path.name, "printing_id": photo.printing_id,
                        "predicted": predicted, "confidence": confidence,
                        "candidates": len(ranked), "correct": predicted == photo.printing_id})
    return _summary(results)


def _real_scores(model: EmbeddingNetwork, photos: Sequence[SetPhoto], references: Tensor, faces: Sequence[PrintingFace],
                 device: torch.device, scale: float = CONFIDENCE_SCALE) -> dict[str, Any]:
    return _summarize_raw_scores(_real_raw_scores(model, photos, references, faces, device), scale=scale)


def _summary(results: list[dict[str, Any]]) -> dict[str, Any]:
    confident = [item for item in results if item["confidence"] >= 0.9]
    return {"count": len(results), "accepted": len(confident), "abstained": len(results) - len(confident),
            "top1": round(sum(item["correct"] for item in results) / len(results), 4) if results else None,
            "confident_share": round(len(confident) / len(results), 4) if results else None,
            "confident_precision": round(sum(item["correct"] for item in confident) / len(confident), 4)
            if confident else None,
            "wrong": [item for item in results if not item["correct"]][:200]}


def evaluate_set(data_root: Path, checkpoint: Path, output: Path, device_name: str, cuda_device_index: int | None,
                 batch_size: int, workers: int) -> dict[str, Any]:
    """Top-1 among each artwork's printings: synthetic camera views of every scan, held-out labelled photos and the
    benchmark's photos. Also writes the reference embeddings the suggestions and the app score against."""
    data_root = data_root.resolve()
    torch.manual_seed(20261129)
    random.seed(20261129)
    device = _device(device_name, cuda_device_index)
    enable_cuda_tf32(device)
    artifact_root = checkpoint.parent
    saved = json.loads((artifact_root / "printings.json").read_text(encoding="utf-8"))["printings"]
    known = {face.key: face for face in load_printing_faces(data_root)[0]}
    faces = [known[item["key"]] for item in saved if item["key"] in known]
    if not faces:
        raise ValueError("None of this run's printings are in the catalogue's downloaded images: run Scryfall Sync "
                         "again")
    split, benchmark, _ = _camera_split(data_root, faces)
    config, model = _load_model(checkpoint, device, split.fingerprint)
    references, queries = _embed_eval_pairs(model, data_root, faces, device, batch_size, workers, CameraDegradation())
    references = references.half().float()
    references_np = references.numpy()
    independent = config.get("independent_calibration", False)
    selection = split.validation if independent else split.validation + split.calibration
    val_raw = _real_raw_scores(model, selection, references, faces, device)
    calibration = _real_raw_scores(model, split.calibration, references, faces, device) if independent else []
    confidence_scale = _fit_confidence_scale(calibration)
    np.save(artifact_root / "printing-embeddings.npy", references_np.astype(np.float16))
    _write_json(artifact_root / "printing-embeddings.json", {
        "set_schema_version": SET_SCHEMA_VERSION, "dtype": "float16", "dimension": int(references.shape[1]),
        "recipe": config.get("recipe", "baseline"),
        "confidence_scale": confidence_scale,
        "keys": [face.key for face in faces]})
    emit("set_references_embedded", faces=len(faces), confidence_scale=confidence_scale)

    # Synthetic: one seeded camera view per scan, ranked among its artwork's printings via per-artwork BLAS matmul.
    queries_np = queries.numpy()
    by_art: dict[str, list[int]] = defaultdict(list)
    for index, face in enumerate(faces):
        by_art[face.illustration_id].append(index)
    synthetic = []
    for members in by_art.values():
        unique_printings = list(dict.fromkeys(faces[idx].printing_id for idx in members))
        # A group cut to one printing (the others' images gone) has nothing to tell apart.
        if len(unique_printings) < 2:
            continue
        p_to_col = {printing: col for col, printing in enumerate(unique_printings)}
        member_cols = [p_to_col[faces[idx].printing_id] for idx in members]
        sim = queries_np[members] @ references_np[members].T  # [K, K] float32
        n_printings = len(unique_printings)
        # Collapse multi-face printings to their max face score.
        if n_printings == len(members):
            printing_scores = sim
        else:
            printing_scores = np.full((len(members), n_printings), -np.inf, dtype=np.float32)
            for j, col in enumerate(member_cols):
                np.maximum(printing_scores[:, col], sim[:, j], out=printing_scores[:, col])
        best_cols = printing_scores.argmax(axis=1)
        max_scores = printing_scores[np.arange(len(members)), best_cols]
        weights = np.exp(confidence_scale * (printing_scores - max_scores[:, None]))
        confidences = weights[np.arange(len(members)), best_cols] / weights.sum(axis=1)
        for row_i, face_idx in enumerate(members):
            face = faces[face_idx]
            predicted = unique_printings[int(best_cols[row_i])]
            synthetic.append({"image": face.key, "printing_id": face.printing_id, "predicted": predicted,
                              "confidence": float(confidences[row_i]), "candidates": n_printings,
                              "correct": predicted == face.printing_id})
    report = {"set_schema_version": SET_SCHEMA_VERSION, "model_version": artifact_root.name,
              "camera_split": "oracle-v1", "split_fingerprint": split.fingerprint,
              "printings": len({face.printing_id for face in faces}), "artworks": len(by_art),
              "confidence_scale": confidence_scale,
              "recipe": config.get("recipe", "baseline"), "calibration_photos": len(calibration),
              "synthetic": _summary(synthetic),
              "real_validation": _summarize_raw_scores(val_raw, scale=confidence_scale),
              "benchmark": _real_scores(model, benchmark, references, faces, device, scale=confidence_scale)}
    _write_json(output, report)
    emit("set_evaluated", synthetic_top1=report["synthetic"]["top1"],
         real_validation_top1=report["real_validation"]["top1"], real_validation=report["real_validation"]["count"],
         benchmark_top1=report["benchmark"]["top1"], benchmark=report["benchmark"]["count"])
    return report


class _NormalizedNetwork(nn.Module):
    """[0, 1] RGB in, the L2-normalized printing embedding out."""

    def __init__(self, model: nn.Module) -> None:
        super().__init__()
        self.model = model
        self.register_buffer("mean", torch.tensor(NORMALIZE_MEAN).view(1, 3, 1, 1))
        self.register_buffer("std", torch.tensor(NORMALIZE_STD).view(1, 3, 1, 1))

    def forward(self, card: Tensor) -> Tensor:
        return self.model((card - self.mean) / self.std)


def export_set(checkpoint: Path) -> Path:
    """printing.onnx beside the checkpoint: input ``card`` [1, 3, 448, 320] float RGB in [0, 1], output ``embedding``."""
    _, network = _load_model(checkpoint, torch.device("cpu"))
    model = _NormalizedNetwork(network).eval()
    path = checkpoint.parent / "printing.onnx"
    dummy = torch.rand(1, 3, CARD_SIZE[1], CARD_SIZE[0])
    options = dict(input_names=["card"], output_names=["embedding"], opset_version=17)
    try:
        torch.onnx.export(model, dummy, str(path), dynamo=False, do_constant_folding=True, **options)
    except TypeError:  # torch before 2.5 has no dynamo switch and exports TorchScript anyway.
        torch.onnx.export(model, dummy, str(path), do_constant_folding=True, **options)
    import onnxruntime as ort
    session = ort.InferenceSession(str(path), providers=["CPUExecutionProvider"])
    with torch.inference_mode():
        expected = model(dummy).numpy()
    error = float(np.abs(session.run(["embedding"], {"card": dummy.numpy()})[0] - expected).max())
    if error > 1e-3:
        raise ValueError(f"printing.onnx disagrees with the checkpoint by {error}")
    emit("set_exported", onnx=path.name, bytes=path.stat().st_size, max_abs_error=error)
    return path


def resolve_set_version(training_root: Path, model_version: str | None) -> str:
    if model_version:
        return model_version
    pointer = training_root / "current-set.json"
    if pointer.is_file():
        version = json.loads(pointer.read_text(encoding="utf-8-sig")).get("model_version")
        if version:
            return str(version)
    raise ValueError("No set model on this PC yet: train one on the Set Identifier page or pull one on Model Sync")


class ShippedSetModel:
    """A set run as the app gets it: printing.onnx and the reference embeddings beside it."""

    def __init__(self, training_root: Path, version: str) -> None:
        import onnxruntime as ort
        root = training_root / "artifacts" / version
        for name in ("printing.onnx", "printing-embeddings.npy", "printing-embeddings.json"):
            if not (root / name).is_file():
                raise ValueError(f"{version} is missing {name}")
        meta = json.loads((root / "printing-embeddings.json").read_text(encoding="utf-8"))
        keys = meta["keys"]
        self.recipe = meta.get("recipe")
        self.confidence_scale = float(meta.get("confidence_scale", CONFIDENCE_SCALE))
        if not 0 < self.confidence_scale <= CONFIDENCE_SCALE:
            raise ValueError("Invalid confidence scale in printing-embeddings.json")
        self.references = torch.from_numpy(np.load(root / "printing-embeddings.npy").astype(np.float32))
        self.faces = [PrintingFace(key.rsplit(":", 1)[0], int(key.rsplit(":", 1)[1]), "", "", "", "", "")
                      for key in keys]
        self.by_printing: dict[str, list[int]] = defaultdict(list)
        for index, face in enumerate(self.faces):
            self.by_printing[face.printing_id].append(index)
        self.session = ort.InferenceSession(str(root / "printing.onnx"), providers=["CPUExecutionProvider"])

    def rank(self, image_path: Path | str, corners: Sequence[tuple[float, float]],
             printing_ids: Sequence[str]) -> list[dict[str, Any]]:
        """The printings best first (those this run has references for), on the photo's card as the phone sees it."""
        with Image.open(image_path) as source:
            card = expo_card(source.convert("RGB"), corners)
        return self.rank_card(card, printing_ids)

    def rank_card(self, card: Image.Image | Tensor, printing_ids: Sequence[str]) -> list[dict[str, Any]]:
        inputs = card if isinstance(card, Tensor) else TF.to_tensor(card)
        embedding = self.session.run(["embedding"], {"card": inputs.unsqueeze(0).contiguous().numpy()})[0][0]
        candidates = [index for printing in printing_ids for index in self.by_printing.get(printing.lower(), [])]
        return (_rank(torch.from_numpy(embedding), self.references, candidates, self.faces, scale=self.confidence_scale)
                if candidates else [])


def _benchmark_card(photo: SetPhoto) -> tuple[Tensor, dict[str, Any]]:
    """Card sampling density and edge contrast after the phone resize, independent of predictions."""
    with Image.open(photo.image_path) as source:
        card_width = _card_width(photo, source.size)
        card = expo_card(source.convert("RGB"), photo.corners)
    gray = np.asarray(TF.to_pil_image(card).convert("L"), dtype=np.float32)
    # Interior only, so the card outline and the warp's padding cannot dominate the focus proxy.
    gray = gray[16:-16, 16:-16]
    laplace = (4 * gray[1:-1, 1:-1] - gray[:-2, 1:-1] - gray[2:, 1:-1]
               - gray[1:-1, :-2] - gray[1:-1, 2:])
    return card, {"card_width_px": card_width, "edge_rms": round(float(np.sqrt(np.mean(laplace ** 2))), 3),
                  "width_band": "under_180" if card_width < 180 else "180_249" if card_width < 250 else "250_plus"}


def _benchmark_rates(rows: list[dict[str, Any]]) -> dict[str, Any]:
    confident = [r for r in rows if r["confidence"] is not None and r["confidence"] >= 0.9]

    def rate(subset: list[dict[str, Any]], key: str) -> float | None:
        return round(sum(row[key] for row in subset) / len(subset), 4) if subset else None

    multi = [row for row in rows if row["distinct_sets"] > 1]
    accepted = [row for row in confident if row["distinct_sets"] > 1]
    return {"photos": len(rows), "top1": rate(rows, "correct"), "set_top1": rate(rows, "set_correct"),
            "multi_set_photos": len(multi), "multi_set_top1": rate(multi, "set_correct"),
            "multi_set_accepted": len(accepted), "multi_set_precision": rate(accepted, "set_correct"),
            "multi_set_wrong": sum(not row["set_correct"] for row in accepted),
            "no_answer": sum(r["predicted"] is None for r in rows),
            "confident_share": round(len(confident) / len(rows), 4) if rows else None,
            "confident_precision": rate(confident, "correct"), "confident_set_precision": rate(confident, "set_correct"),
            "confident_wrong": sum(not r["correct"] for r in confident)}


def _breakdown(rows: list[dict[str, Any]], field: str) -> dict[str, Any]:
    groups = defaultdict(list)
    for row in rows:
        groups[row[field]].append(row)
    return {key: _benchmark_rates(group) for key, group in sorted(groups.items())}


def score_set_benchmark(training_root: Path, version: str, output: Path,
                        benchmark_root: Path | None = None, *, final: bool = False) -> dict[str, Any]:
    """One set model on the benchmark's photos whose printing was checked on Set Annotation, on their drawn corners:
    the set model alone, whatever the extractor or the artwork model would do. Each photo ranks the printings that
    share its card's artwork, as the app will once the artwork model has locked the card."""
    benchmark_root = benchmark_root or training_root / "camera" / "benchmark"
    if not benchmark_root.is_dir():
        raise ValueError(f"No benchmark folder at {benchmark_root}")
    arts_of: dict[str, set[str]] = defaultdict(set)
    printings_of: dict[str, set[str]] = defaultdict(set)
    described: dict[str, PrintingFace] = {}
    for face in load_printing_faces(training_root.parent, check_files=False)[0]:
        arts_of[face.printing_id].add(face.illustration_id)
        printings_of[face.illustration_id].add(face.printing_id)
        described.setdefault(face.printing_id, face)

    def candidates(printing_id: str) -> list[str]:
        return sorted({printing for art in arts_of.get(printing_id, ()) for printing in printings_of[art]
                       if described[printing].oracle_id == described[printing_id].oracle_id})

    def describe(printing_id: str | None) -> str | None:
        face = described.get(printing_id or "")
        return f"{face.set_code.upper()} #{face.collector_number}" if face else None

    checked = [p for p in load_set_photos(benchmark_root) if len(candidates(p.printing_id)) > 1]
    photos = benchmark_cohort(checked, final=final)
    model = ShippedSetModel(training_root, version)
    # Catalogue updates can change the choices without changing any camera sidecar.
    comparisons = []
    rows = []
    for done, photo in enumerate(photos, 1):
        printing_ids = candidates(photo.printing_id)
        missing = sum(printing not in model.by_printing for printing in printing_ids)
        # A run without some of the printings would be sure of the rest: like the worker, it gives no answer.
        card, quality = _benchmark_card(photo)
        ranked = [] if missing else model.rank_card(card, printing_ids)
        best = ranked[0] if ranked else None
        scores = {item["printing_id"]: item["score"] for item in ranked}
        wrong = [item["score"] for item in ranked if item["printing_id"] != photo.printing_id]
        relative = photo.image_path.relative_to(benchmark_root)
        comparisons.append((relative.as_posix(), photo.printing_id,
                            [(pid, described[pid].set_code.upper()) for pid in printing_ids]))
        actual_set = described[photo.printing_id].set_code.upper()
        predicted_set = described[best["printing_id"]].set_code.upper() if best else None
        set_count = len({described[pid].set_code.upper() for pid in printing_ids})
        rows.append({
            "photo": relative.as_posix(), "session": "/".join(relative.parent.parts),
            "card_name": described[photo.printing_id].name if photo.printing_id in described else None,
            "printing_id": photo.printing_id, "printing": describe(photo.printing_id),
            "candidates": len(printing_ids), "missing_references": missing,
            "candidate_band": "2" if len(printing_ids) == 2 else "3_4" if len(printing_ids) <= 4 else "5_plus",
            "set_code": actual_set, "predicted_set": predicted_set, "set_correct": predicted_set == actual_set,
            "distinct_sets": set_count, "task": "multi_set" if set_count > 1 else "same_set",
            **quality,
            "predicted": best["printing_id"] if best else None,
            "predicted_printing": describe(best["printing_id"]) if best else None,
            "confidence": best["confidence"] if best else None,
            "correct": best is not None and best["printing_id"] == photo.printing_id,
            # The right printing's score minus the best wrong one's: positive when it ranks first, bigger is surer.
            "margin": round(scores[photo.printing_id] - max(wrong), 4) if ranked and wrong else None})
        emit("benchmark_progress", done=done, total=len(photos))

    to_check = _photos_to_check(benchmark_root, arts_of, printings_of)
    margins = [row["margin"] for row in rows if row["margin"] is not None]
    summary = _benchmark_rates(rows)
    summary["margin_mean"] = round(sum(margins) / len(margins), 4) if margins else None
    # Relative edge contrast within this cohort. Keep ties together.
    if rows:
        low, high = np.quantile([r["edge_rms"] for r in rows], [1/3, 2/3])
        for row in rows:
            row["edge_band"] = "low" if row["edge_rms"] < low else "high" if row["edge_rms"] > high else "middle"
    breakdowns = {field: _breakdown(rows, field) for field in
                  ("task", "set_code", "candidate_band", "width_band", "edge_band")}
    report = {"set_version": version, "scored_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
              "recipe": model.recipe, "confidence_scale": model.confidence_scale,
              "cohort": "final-v1" if final else "development",
              "comparison_id": hashlib.sha256(json.dumps(sorted(comparisons)).encode()).hexdigest(),
              "counts": {"photos": len(rows), "to_check": to_check,
                         "reserved": len(photos) if final else len(checked) - len(photos)},
              "summary": summary, "breakdowns": breakdowns, "rows": rows}
    _write_json(output, report)
    emit("set_benchmark_scored", output=str(output), photos=len(rows), to_check=to_check)
    return report


def _photos_to_check(root: Path, arts_of: dict[str, set[str]], printings_of: dict[str, set[str]]) -> int:
    """Benchmark photos of a card with several printings that nobody has checked, marked "Can't tell" or "Proxy" yet:
    what Set Annotation's Benchmark queue still holds."""
    count = 0
    for identity_path in root.rglob("*._identity.json"):
        try:
            identity = json.loads(identity_path.read_text(encoding="utf-8-sig"))
        except (OSError, ValueError):
            continue
        printing = str(identity.get("PrintingId") or "").lower()
        if identity.get("Status") not in LABEL_STATUSES or not printing or identity.get("PrintingReviewedUtc") \
                or identity.get("PrintingUnreadableUtc") or identity.get("PrintingProxyUtc"):
            continue
        if len({other for art in arts_of.get(printing, ()) for other in printings_of[art]}) > 1:
            count += 1
    return count


def run_set_worker(training_root: Path, model_version: str | None = None) -> int:
    """Keep the current set model loaded and rank one photo's candidate printings per request, over JSON lines:
    ``{"request_id", "image_path", "corners": [{"x", "y"} x4], "printing_ids": [...]}`` in, ``set_suggestion``
    (or ``set_suggestion_error``) out. Guesses for review only: never train on them."""
    try:
        version = resolve_set_version(training_root, model_version)
        model = ShippedSetModel(training_root, version)
    except ValueError as error:
        emit("set_worker_error", message=str(error))
        return 1
    emit("set_worker_ready", model_version=version)
    for line in sys.stdin:
        if not line.strip():
            continue
        request_id = None
        try:
            request = json.loads(line)
            request_id = str(request["request_id"])
            corners = [(point["x"], point["y"]) for point in request["corners"]]
            # A ranking without some of the printings would be sure of the rest: no answer beats a false 100%.
            unknown = [printing for printing in request["printing_ids"] if printing.lower() not in model.by_printing]
            if unknown:
                raise ValueError(f"{version} has no reference for {len(unknown)} of this photo's "
                                 f"{len(request['printing_ids'])} printings: train a run after Scryfall Sync")
            ranked = model.rank(request["image_path"], corners, request["printing_ids"])
            emit("set_suggestion", request_id=request_id, model_version=version, candidates=[
                {"PrintingId": item["printing_id"], "Score": item["score"], "Confidence": item["confidence"]}
                for item in ranked])
        except Exception as error:  # A bad photo must not stop the warm worker.
            emit("set_suggestion_error", request_id=request_id, message=str(error))
    return 0
