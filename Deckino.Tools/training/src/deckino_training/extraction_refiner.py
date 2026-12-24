"""Full-resolution second-stage corner refinement.

The 320px extractor places each corner to within roughly one 4px heatmap cell,
which is 15-25px on an imported 2048px photograph. The refiner re-examines every
coarse corner in a crop taken from the photograph itself. Each crop is warped
into a canonical frame: the coarse corner sits at the crop centre, the edge
towards the next corner points right and the edge towards the previous corner
points down, so every corner of every card looks like the top-left corner of an
upright card. A small MobileNetV3 network then predicts the exact corner with a
sub-pixel soft-argmax, plus a Laplace uncertainty. A corner whose predicted
uncertainty exceeds MAXIMUM_CORNER_UNCERTAINTY keeps its coarse position.

Classical edge-line fitting was evaluated first and rejected: on black-bordered
cards over dark surfaces the printed frame is the strongest straight line near
the prediction, so it made corners worse. A learned refiner uses the same cues
as the annotator, including card context when the physical edge is faint.
"""
from __future__ import annotations

import gc
import math
import random
import shutil
import tempfile
import zlib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any, Sequence

import numpy as np
import torch
from PIL import Image
from torch import Tensor, nn
from torch.nn import functional as F
from torch.utils.data import DataLoader, Dataset
from torchvision.models import MobileNet_V3_Small_Weights, mobilenet_v3_small
from torchvision.transforms import functional as TF

from .events import TrainingTimer, emit
from .extraction import (NORMALIZE_MEAN, NORMALIZE_STD, ExtractionRecord, _atomic_torch_save, _cpu, _device,
                         _sha256, _validate_quad, _write_json, read_manifest)
from .extraction_augmentation import _apply_camera_artifacts, apply_camera_artifacts_gpu
from .extraction_network import SpatialRefinement
from .model import enable_cuda_tf32

REFINER_ARCHITECTURE = "mobilenetv3-small-corner-refiner-v1"
REFINER_SCHEMA_VERSION = 1
CROP_SIZE = 128
# Half the crop side as a fraction of the card diagonal. Coarse p95 error is
# about 3.3% of the diagonal, so 7.5% keeps the true corner well inside.
CROP_HALF_EXTENT = .075
OUTPUT_STRIDE = 2
REFINER_CHANNELS = 32
HEATMAP_SIGMA_CELLS = 1.
FILL_RGB = (114, 114, 114)
DEFAULT_PASSES = 2
# Per-corner fallback: the Laplace scale estimates the expected |dx|+|dy| error.
# Above 1.5% of the card diagonal the refiner is no better than the coarse stage
# (recipe-8 mean error was ~1.6%), so the coarse corner is kept. Provisional:
# tune it against the refined-vs-coarse evaluation of a real training run.
MAXIMUM_CORNER_UNCERTAINTY = .015
# Simulated coarse error, as fractions of the card diagonal. The recipe-8 model
# measured 1.6% mean, 3.3% p95 on held-out photos; training slightly wider keeps
# the refiner robust to a worse coarse stage.
NOISE_CORNER_SIGMA = .014
NOISE_CORNER_LIMIT = .055
NOISE_SHIFT_SIGMA = .008
NOISE_SCALE_SIGMA = .012
NOISE_ROTATION_DEGREES = 1.2
REFINER_SELECTION_POLICY = "phone-actual-coarse-guarded-v3"
MAXIMUM_PHOTO_REGRESSION = .01  # A one-percent-of-diagonal worst-corner regression needs review.
# Shares of the validation card photos a candidate may hurt. Zero let one hard photo (a thumb over a corner, a card
# behind the card) veto a refiner that fixed ~27 others; a share keeps the guard as strict as the set is large.
MAXIMUM_REGRESSION_SHARE = .02  # photos whose worst corner moves more than MAXIMUM_PHOTO_REGRESSION further off
MAXIMUM_NEW_FAILURE_SHARE = .01  # photos pushed past 4%; it must also fix more photos than it pushes past


_REFINER_AXIS_CACHE: dict[tuple[torch.device, int, int], tuple[Tensor, Tensor]] = {}
_REFINER_GRID_CACHE: dict[tuple[torch.device, int, int], tuple[Tensor, Tensor]] = {}


def _refiner_axes(device: torch.device, height: int, width: int) -> tuple[Tensor, Tensor]:
    if torch.jit.is_tracing():
        return (torch.arange(width, device=device, dtype=torch.float32) * OUTPUT_STRIDE,
                torch.arange(height, device=device, dtype=torch.float32) * OUTPUT_STRIDE)
    key = (device, height, width)
    cached = _REFINER_AXIS_CACHE.get(key)
    if cached is None:
        cached = (torch.arange(width, device=device, dtype=torch.float32) * OUTPUT_STRIDE,
                  torch.arange(height, device=device, dtype=torch.float32) * OUTPUT_STRIDE)
        _REFINER_AXIS_CACHE[key] = cached
    return cached


def _refiner_grid(device: torch.device, height: int, width: int) -> tuple[Tensor, Tensor]:
    key = (device, height, width)
    cached = _REFINER_GRID_CACHE.get(key)
    if cached is None:
        cached = torch.meshgrid(torch.arange(height, device=device), torch.arange(width, device=device), indexing="ij")
        _REFINER_GRID_CACHE[key] = cached
    return cached


class CornerRefiner(nn.Module):
    def __init__(self, pretrained: bool = False) -> None:
        super().__init__()
        network = mobilenet_v3_small(weights=MobileNet_V3_Small_Weights.DEFAULT if pretrained else None)
        # Strides 2/4/8/16 are enough context for a 128px corner crop.
        self.features = network.features[:9]
        self.taps = (0, 1, 3, 8)
        self.lateral = nn.ModuleList(nn.Conv2d(channels, REFINER_CHANNELS, 1) for channels in (16, 16, 24, 48))
        self.refine = nn.ModuleList(SpatialRefinement(REFINER_CHANNELS) for _ in range(3))
        self.heatmap_head = nn.Conv2d(REFINER_CHANNELS, 1, 1)
        self.uncertainty_head = nn.Sequential(nn.Linear(48 + REFINER_CHANNELS, 64), nn.Hardswish(), nn.Linear(64, 1))
        self.train(self.training)

    def train(self, mode: bool = True) -> CornerRefiner:
        super().train(mode)
        # Pretrained BatchNorm statistics stay frozen, as in the coarse extractor.
        for layer in self.features.modules():
            if isinstance(layer, nn.BatchNorm2d):
                layer.eval()
        return self

    def forward(self, crops: Tensor) -> dict[str, Tensor]:
        maps, values = [], crops
        for index, layer in enumerate(self.features):
            values = layer(values)
            if index in self.taps:
                maps.append(values)
        spatial = self.lateral[3](maps[3])
        for block, index in zip(self.refine, (2, 1, 0)):
            spatial = block(F.interpolate(spatial, size=maps[index].shape[-2:], mode="bilinear", align_corners=False)
                            + self.lateral[index](maps[index]))
        logits = self.heatmap_head(spatial).float()[:, 0]
        height, width = logits.shape[-2:]
        distribution = logits.flatten(1).softmax(-1).reshape_as(logits)
        # A stride-2 cell j is centred on crop pixel 2j.
        xs, ys = _refiner_axes(logits.device, height, width)
        points = torch.stack(((distribution.sum(1) * xs).sum(-1), (distribution.sum(2) * ys).sum(-1)), dim=-1)
        pooled = torch.cat((F.adaptive_avg_pool2d(maps[3], 1).flatten(1), F.adaptive_avg_pool2d(spatial, 1).flatten(1)), 1)
        log_scale = self.uncertainty_head(pooled).float()[:, 0].clamp(-4., 4.)
        return {"points": points, "logits": logits, "log_scale": log_scale}


def refiner_loss(outputs: dict[str, Tensor], targets: Tensor, valid: Tensor) -> tuple[Tensor, dict[str, Tensor]]:
    """L1 on the soft-argmax point, heatmap KL, and a detached Laplace NLL for the uncertainty head."""
    weight = valid.float()
    count = weight.sum().clamp_min(1)
    error = (outputs["points"] - targets).abs().sum(-1)
    l1 = (error * weight).sum() / count
    logits = outputs["logits"]
    height, width = logits.shape[-2:]
    ys, xs = _refiner_grid(logits.device, height, width)
    cells = targets / OUTPUT_STRIDE
    gaussian = torch.exp(-((xs[None] - cells[:, 0, None, None]) ** 2 + (ys[None] - cells[:, 1, None, None]) ** 2)
                         / (2 * HEATMAP_SIGMA_CELLS ** 2))
    gaussian = gaussian / gaussian.flatten(1).sum(-1).clamp_min(1e-8)[:, None, None]
    heatmap = (-(gaussian * logits.flatten(1).log_softmax(-1).reshape_as(logits)).sum((1, 2)) * weight).sum() / count
    # The uncertainty head learns to predict its own error without changing localization.
    nll = ((error.detach() / outputs["log_scale"].exp() + 2 * outputs["log_scale"]) * weight).sum() / count
    total = l1 + heatmap + .5 * nll
    return total, {"point_l1": l1, "heatmap_kl": heatmap, "uncertainty_nll": nll}


def _pixels(corners: Sequence[dict[str, float]], width: int, height: int) -> np.ndarray:
    return np.array([[float(point["x"]) * (width - 1), float(point["y"]) * (height - 1)] for point in corners],
                    dtype=np.float64)


def _normalized(points: np.ndarray, width: int, height: int) -> list[dict[str, float]]:
    return [{"x": float(x / max(1, width - 1)), "y": float(y / max(1, height - 1))} for x, y in points]


def _diagonal(points: np.ndarray) -> float:
    return max(float(np.linalg.norm(points[0] - points[2])), float(np.linalg.norm(points[1] - points[3])))


class WorkingImage:
    """Photograph box-reduced so a crop pixel spans at most ~2 source pixels (no aliasing)."""

    def __init__(self, image: Image.Image, diagonal: float) -> None:
        if image.mode != "RGB":
            image = image.convert("RGB")
        step = 2 * CROP_HALF_EXTENT * diagonal / CROP_SIZE
        self.factor = max(1, int(step))
        self.source_size = image.size
        self.image = image.reduce(self.factor) if self.factor > 1 else image
        # Working pixel i averages source pixels [i*factor, (i+1)*factor). reduce()
        # rounds the output size up, so the reduced/original size ratio is not the
        # pixel mapping for odd sizes and would bias corners near the far edge.
        self.scale = np.full(2, 1 / self.factor)

    def to_working(self, points: np.ndarray) -> np.ndarray:
        return (points + .5) * self.scale - .5

    def to_source(self, points: np.ndarray) -> np.ndarray:
        return (points + .5) / self.scale - .5


_CROP_CORNER_GRID = np.array([[0.0, 0.0], [CROP_SIZE - 1.0, 0.0],
                              [CROP_SIZE - 1.0, CROP_SIZE - 1.0], [0.0, CROP_SIZE - 1.0]], dtype=np.float64)


def _crop_source_box(origin: np.ndarray, matrix: np.ndarray, factor: int,
                     orig_w: int, orig_h: int) -> tuple[int, int, int, int, int, int]:
    """Return exact factor-aligned source box (sx0, sy0, sx1, sy1) and working origin (wx0, wy0).

    Because PIL's image.reduce(k) averages exact k x k source blocks starting at (0, 0), cropping to
    multiples of k before reduce(k) is 100% bit-identical to reducing the full image first.
    """
    sampled = origin[None, :] + _CROP_CORNER_GRID @ matrix.T
    max_w = math.ceil(orig_w / factor)
    max_h = math.ceil(orig_h / factor)
    # 4 working pixels of padding exceeds bicubic's +/-2 halo so interior edges never hit the ROI border.
    wx0 = max(0, int(math.floor(float(sampled[:, 0].min()))) - 4)
    wy0 = max(0, int(math.floor(float(sampled[:, 1].min()))) - 4)
    wx1 = min(max_w, int(math.ceil(float(sampled[:, 0].max()))) + 5)
    wy1 = min(max_h, int(math.ceil(float(sampled[:, 1].max()))) + 5)
    sx0 = wx0 * factor
    sy0 = wy0 * factor
    sx1 = min(orig_w, wx1 * factor)
    sy1 = min(orig_h, wy1 * factor)
    return sx0, sy0, sx1, sy1, wx0, wy0


def corner_crops_from_roi_exact(
    source_image: Image.Image,
    coarse: np.ndarray,
    diagonal: float,
    roi_origin: tuple[int, int] = (0, 0),
    orig_size: tuple[int, int] | None = None,
) -> tuple[list[Image.Image], list[tuple[np.ndarray, np.ndarray]], int]:
    """Bit-exact factor-aligned ROI equivalent of WorkingImage(image, diagonal) + corner_crops().

    ``source_image`` may be either the full source image (roi_origin=(0, 0)) or a pre-cropped RGB ROI
    whose top-left sits at ``roi_origin`` in the full ``orig_size`` photograph.
    """
    if source_image.mode != "RGB":
        source_image = source_image.convert("RGB")
    orig_w, orig_h = orig_size if orig_size is not None else source_image.size
    rx0, ry0 = roi_origin
    step = 2 * CROP_HALF_EXTENT * diagonal / CROP_SIZE
    factor = max(1, int(step))
    scale = 1.0 / factor
    working = (coarse + .5) * scale - .5
    working_diagonal = diagonal * scale
    crops: list[Image.Image] = []
    frames: list[tuple[np.ndarray, np.ndarray]] = []
    for index in range(4):
        origin, matrix = crop_frame(working, index, working_diagonal)
        sx0, sy0, sx1, sy1, wx0, wy0 = _crop_source_box(origin, matrix, factor, orig_w, orig_h)
        if sx1 <= sx0 or sy1 <= sy0:
            crops.append(Image.new("RGB", (CROP_SIZE, CROP_SIZE), FILL_RGB))
        else:
            patch = source_image.crop((sx0 - rx0, sy0 - ry0, sx1 - rx0, sy1 - ry0))
            reduced = patch.reduce(factor) if factor > 1 else patch
            local_origin = origin - np.array([wx0, wy0], dtype=np.float64)
            crops.append(_crop(reduced, local_origin, matrix))
        frames.append((origin, matrix))
    return crops, frames, factor


def crop_frame(points: np.ndarray, index: int, diagonal: float) -> tuple[np.ndarray, np.ndarray]:
    """Affine frame mapping canonical crop pixels q to image pixels p = origin + matrix @ q."""
    corner = points[index]
    following = points[(index + 1) % 4] - corner
    previous = points[(index - 1) % 4] - corner
    step = 2 * CROP_HALF_EXTENT * diagonal / CROP_SIZE
    matrix = np.column_stack((following / np.linalg.norm(following), previous / np.linalg.norm(previous))) * step
    center = np.full(2, (CROP_SIZE - 1) / 2)
    return corner - matrix @ center, matrix


def _crop(image: Image.Image, origin: np.ndarray, matrix: np.ndarray) -> Image.Image:
    # PIL samples output pixel centres at (q + .5) and input pixel centres sit
    # at (p + .5), so shift both sides of the pixel-centre affine map.
    offset = origin + .5 - matrix @ np.full(2, .5)
    data = (matrix[0, 0], matrix[0, 1], offset[0], matrix[1, 0], matrix[1, 1], offset[1])
    return image.transform((CROP_SIZE, CROP_SIZE), Image.Transform.AFFINE, data, Image.Resampling.BICUBIC,
                           fillcolor=FILL_RGB)


def corner_crops(image: WorkingImage, coarse: np.ndarray, diagonal: float
                 ) -> tuple[list[Image.Image], list[tuple[np.ndarray, np.ndarray]]]:
    """Canonical crops for all four corners; frames map crop pixels to *working* image pixels."""
    working = image.to_working(coarse)
    working_diagonal = diagonal * float(np.mean(image.scale))
    crops, frames = [], []
    for index in range(4):
        origin, matrix = crop_frame(working, index, working_diagonal)
        crops.append(_crop(image.image, origin, matrix))
        frames.append((origin, matrix))
    return crops, frames


def _to_tensor(crop: Image.Image) -> Tensor:
    return TF.normalize(TF.to_tensor(crop), NORMALIZE_MEAN, NORMALIZE_STD)


def simulate_coarse(points: np.ndarray, rng: random.Random) -> np.ndarray:
    """Perturb ground-truth corners with a coarse-stage-like error: a shared similarity jitter plus per-corner noise."""
    diagonal = _diagonal(points)
    center = points.mean(0)
    angle = math.radians(rng.gauss(0, NOISE_ROTATION_DEGREES))
    scale = 1 + rng.gauss(0, NOISE_SCALE_SIGMA)
    rotation = scale * np.array([[math.cos(angle), -math.sin(angle)], [math.sin(angle), math.cos(angle)]])
    shift = np.array([rng.gauss(0, NOISE_SHIFT_SIGMA), rng.gauss(0, NOISE_SHIFT_SIGMA)]) * diagonal
    moved = (points - center) @ rotation.T + center + shift
    for index in range(4):
        noise = np.array([rng.gauss(0, NOISE_CORNER_SIGMA), rng.gauss(0, NOISE_CORNER_SIGMA)])
        magnitude = float(np.linalg.norm(noise))
        if magnitude > NOISE_CORNER_LIMIT:
            noise *= NOISE_CORNER_LIMIT / magnitude
        moved[index] += noise * diagonal
    # Keep the total displacement inside the crop.
    displacement = moved - points
    limit = .9 * CROP_HALF_EXTENT * diagonal
    lengths = np.linalg.norm(displacement, axis=1, keepdims=True)
    return points + displacement * np.minimum(1, limit / np.maximum(lengths, 1e-9))


_MAX_REFINER_ROI_BYTES = 3_000_000


def _build_refiner_memmap_cache(
    root: Path,
    records: Sequence[ExtractionRecord],
    workers: int,
    cache_dir: Path,
) -> dict[str, Any]:
    """Decode each positive training photo once and pack bounded card ROIs into a shared read-only memmap."""
    roi_path = cache_dir / "refiner_rois.bin"

    def extract_one(item: tuple[int, ExtractionRecord]):
        idx, rec = item
        with Image.open(root / rec.image_path) as source:
            rgb = source if source.mode == "RGB" else source.convert("RGB")
            orig_w, orig_h = rgb.size
            truth = _pixels(rec.corners, orig_w, orig_h)
            pad = int(math.ceil(0.65 * _diagonal(truth))) + 32
            rx0 = max(0, int(math.floor(float(truth[:, 0].min()))) - pad)
            ry0 = max(0, int(math.floor(float(truth[:, 1].min()))) - pad)
            rx1 = min(orig_w, int(math.ceil(float(truth[:, 0].max()))) + pad)
            ry1 = min(orig_h, int(math.ceil(float(truth[:, 1].max()))) + pad)
            rw, rh = rx1 - rx0, ry1 - ry0
            if rw <= 0 or rh <= 0 or rw * rh * 3 > _MAX_REFINER_ROI_BYTES:
                return idx, orig_w, orig_h, None
            roi_img = rgb.crop((rx0, ry0, rx1, ry1)) if (rx0 > 0 or ry0 > 0 or rx1 < orig_w or ry1 < orig_h) else rgb
            return idx, orig_w, orig_h, (rx0, ry0, rw, rh, roi_img.tobytes())

    meta: list[tuple[int, int, int, int, int, int, int] | None] = [None] * len(records)
    offset = 0
    items = list(enumerate(records))
    with roi_path.open("wb") as handle:
        if workers > 0 and len(items) > 4:
            with ThreadPoolExecutor(max_workers=min(8, workers)) as pool:
                for idx, ow, oh, payload in pool.map(extract_one, items):
                    if payload is not None:
                        rx0, ry0, rw, rh, raw = payload
                        handle.write(raw)
                        meta[idx] = (offset, rx0, ry0, rw, rh, ow, oh)
                        offset += len(raw)
        else:
            for item in items:
                idx, ow, oh, payload = extract_one(item)
                if payload is not None:
                    rx0, ry0, rw, rh, raw = payload
                    handle.write(raw)
                    meta[idx] = (offset, rx0, ry0, rw, rh, ow, oh)
                    offset += len(raw)
    return {"roi_path": str(roi_path), "roi_bytes": offset, "meta": meta}


class RefinerDataset(Dataset[tuple[Tensor, Tensor, Tensor, Tensor]]):
    """Four canonical corner crops per annotated positive photograph."""

    def __init__(self, image_root: Path, records: Sequence[ExtractionRecord], training: bool, seed: int,
                 repeats: int = 1, memmap_spec: dict[str, Any] | None = None,
                 gpu_augment: bool = False) -> None:
        self.image_root = image_root
        self.records = [record for record in records if record.card_present and record.corners]
        self.training, self.seed, self.repeats = training, seed, repeats
        self.memmap_spec = memmap_spec
        self.gpu_augment = gpu_augment
        self._roi_mm: np.memmap | None = None
        # In shared memory, so persistent DataLoader workers see each new epoch's noise key.
        self._epoch = torch.zeros((), dtype=torch.long).share_memory_()

    def _ensure_memmap(self) -> None:
        if self.memmap_spec is None or self._roi_mm is not None:
            return
        total = int(self.memmap_spec["roi_bytes"])
        if total > 0:
            self._roi_mm = np.memmap(self.memmap_spec["roi_path"], mode="r", dtype=np.uint8, shape=(total,))

    def close(self) -> None:
        if self._roi_mm is not None:
            try:
                self._roi_mm._mmap.close()
            except Exception:
                pass
            self._roi_mm = None

    @property
    def epoch(self) -> int:
        return int(self._epoch)

    @epoch.setter
    def epoch(self, value: int) -> None:
        self._epoch.fill_(value)

    def __len__(self) -> int:
        return len(self.records) * self.repeats

    def __getitem__(self, index: int) -> tuple[Tensor, Tensor, Tensor, Tensor]:
        rec_idx = index % len(self.records)
        record = self.records[rec_idx]
        # Validation noise is fixed per photograph; training noise changes every epoch.
        key = f"{self.seed}:{index}:{self.epoch}" if self.training else f"{self.seed}:{record.sample_id}"
        rng = random.Random(zlib.crc32(key.encode()))

        cached_meta = self.memmap_spec["meta"][rec_idx] if self.memmap_spec is not None else None
        crops: list[Image.Image] | None = None
        frames: list[tuple[np.ndarray, np.ndarray]] | None = None
        factor = 1
        truth: np.ndarray | None = None

        if cached_meta is not None:
            self._ensure_memmap()
            offset, rx0, ry0, rw, rh, orig_w, orig_h = cached_meta
            truth = _pixels(record.corners, orig_w, orig_h)
            coarse = simulate_coarse(truth, rng)
            diagonal = _diagonal(coarse)
            if self.training:
                diagonal *= 1 + rng.uniform(-.15, .15)  # crop-scale jitter
            step = 2 * CROP_HALF_EXTENT * diagonal / CROP_SIZE
            factor = max(1, int(step))
            scale = 1.0 / factor
            working = (coarse + .5) * scale - .5
            working_diagonal = diagonal * scale
            boxes = []
            covers = True
            for corner_idx in range(4):
                origin, matrix = crop_frame(working, corner_idx, working_diagonal)
                sx0, sy0, sx1, sy1, wx0, wy0 = _crop_source_box(origin, matrix, factor, orig_w, orig_h)
                if sx1 > sx0 and sy1 > sy0 and (sx0 < rx0 or sy0 < ry0 or sx1 > rx0 + rw or sy1 > ry0 + rh):
                    covers = False
                    break
                boxes.append((origin, matrix, sx0, sy0, sx1, sy1, wx0, wy0))
            if covers and self._roi_mm is not None:
                raw = self._roi_mm[offset : offset + rw * rh * 3]
                roi_img = Image.frombuffer("RGB", (rw, rh), raw, "raw", "RGB", 0, 1)
                crops, frames = [], []
                for origin, matrix, sx0, sy0, sx1, sy1, wx0, wy0 in boxes:
                    if sx1 <= sx0 or sy1 <= sy0:
                        crops.append(Image.new("RGB", (CROP_SIZE, CROP_SIZE), FILL_RGB))
                    else:
                        patch = roi_img.crop((sx0 - rx0, sy0 - ry0, sx1 - rx0, sy1 - ry0))
                        reduced = patch.reduce(factor) if factor > 1 else patch
                        crops.append(_crop(reduced, origin - np.array([wx0, wy0], dtype=np.float64), matrix))
                    frames.append((origin, matrix))
            else:
                with Image.open(self.image_root / record.image_path) as source:
                    crops, frames, factor = corner_crops_from_roi_exact(source, coarse, diagonal)
        else:
            with Image.open(self.image_root / record.image_path) as source:
                image = source if source.mode == "RGB" else source.convert("RGB")
                truth = _pixels(record.corners, image.width, image.height)
                coarse = simulate_coarse(truth, rng)
                diagonal = _diagonal(coarse)
                if self.training:
                    diagonal *= 1 + rng.uniform(-.15, .15)  # crop-scale jitter
                crops, frames, factor = corner_crops_from_roi_exact(image, coarse, diagonal)

        scale_val = 1.0 / factor
        truth_working = (truth + .5) * scale_val - .5
        tensors, targets, valid = [], [], []
        for crop, (origin, matrix), target_point in zip(crops, frames, truth_working):
            target = np.linalg.solve(matrix, target_point - origin)
            inside = bool(np.all(target >= 2) and np.all(target <= CROP_SIZE - 3))
            if self.training:
                if not self.gpu_augment:
                    crop = _apply_camera_artifacts(crop, rng)
                if rng.random() < .5:
                    # Swapping the two edge axes is a mirrored corner: still a valid card corner.
                    crop = crop.transpose(Image.Transpose.TRANSPOSE)
                    target = target[::-1].copy()
            tensors.append(TF.pil_to_tensor(crop) if (self.training and self.gpu_augment) else _to_tensor(crop))
            targets.append(torch.tensor(target, dtype=torch.float32))
            valid.append(inside)
        # Converts a crop-pixel error to a fraction of the true card diagonal.
        step = float(np.linalg.norm(frames[0][1][:, 0]))
        fraction = step / (scale_val * _diagonal(truth))
        return torch.stack(tensors), torch.stack(targets), torch.tensor(valid), torch.full((4,), fraction)


def _collate(batch):
    crops, targets, valid, scale = zip(*batch)
    return torch.cat(crops), torch.cat(targets), torch.cat(valid), torch.cat(scale)


def _configuration(records: Sequence[ExtractionRecord], manifest: Path, model_version: str, seed: int,
                   pretrained: bool, epochs: int, batch_size: int) -> dict[str, Any]:
    return {"refiner_schema_version": REFINER_SCHEMA_VERSION, "architecture": REFINER_ARCHITECTURE,
            "model_version": model_version, "dataset_version": records[0].dataset_version,
            "manifest_sha256": _sha256(manifest), "crop_size": CROP_SIZE, "crop_half_extent": CROP_HALF_EXTENT,
            "output_stride": OUTPUT_STRIDE, "crop_frame": "corner-centre-next-edge-right-previous-edge-down",
            "crop_fill_rgb": list(FILL_RGB), "working_image": "box-reduce-to-at-most-2-source-pixels-per-crop-pixel-exact-mapping-v2",
            "maximum_corner_uncertainty": MAXIMUM_CORNER_UNCERTAINTY,
            "normalization_mean": NORMALIZE_MEAN, "normalization_std": NORMALIZE_STD,
            "passes": DEFAULT_PASSES, "seed": seed, "pretrained": pretrained, "epochs": epochs,
            "batch_images": batch_size, "corner_convention": "edge-intersection-v1",
            "noise": {"corner_sigma": NOISE_CORNER_SIGMA, "corner_limit": NOISE_CORNER_LIMIT,
                      "shift_sigma": NOISE_SHIFT_SIGMA, "scale_sigma": NOISE_SCALE_SIGMA,
                      "rotation_degrees": NOISE_ROTATION_DEGREES},
            "objective": "soft-argmax-l1-plus-heatmap-kl-plus-0.5x-detached-laplace-nll",
            "training_image_hashes": sorted({item.image_sha256 for item in records if item.split == "train"})}


@torch.inference_mode()
def _validate(model: CornerRefiner, loader: DataLoader, device: torch.device) -> dict[str, float | None]:
    model.eval()
    before, after = [], []
    for crops, targets, valid, scale in loader:
        outputs = model(crops.to(device))
        center = torch.full_like(targets, (CROP_SIZE - 1) / 2)
        keep = valid.bool()
        after.extend(((outputs["points"].cpu() - targets).norm(dim=-1) * scale)[keep].tolist())
        before.extend(((center - targets).norm(dim=-1) * scale)[keep].tolist())
    if not after:
        return {"mean_corner_error": None, "p95_corner_error": None, "input_mean_corner_error": None}
    return {"mean_corner_error": float(np.mean(after)), "p95_corner_error": float(np.percentile(after, 95)),
            "within_1_percent": float(np.mean(np.array(after) <= .01)),
            "input_mean_corner_error": float(np.mean(before)), "corners": len(after)}


def refiner_selection(predictions, reference=None) -> dict[str, Any]:
    """Rank complete phone crops; veto worse tails, more broken than fixed crops, and more than a small share of
    newly failed crops or large per-photo regressions. The hurt photos stay listed for review."""
    def errors(rows):
        return {row["sample_id"]: min(max(row["corner_errors"]), .1)
                if row["quad_valid"] and row["corner_errors"] else .1
                for row in rows if row["actual_present"]}
    measured = errors(predictions)
    if not measured:
        raise ValueError("Refiner selection requires independent real validation card photographs")
    worst = np.array(list(measured.values()))
    robust, tail = float(worst.mean()), float(np.percentile(worst, 95))
    means = [min(float(np.mean(row["corner_errors"])), .1)
             if row["quad_valid"] and row["corner_errors"] else .1
             for row in predictions if row["actual_present"]]
    mean = float(np.mean(means))
    regressions, newly_failed, newly_fixed, tail_regression = [], [], [], False
    eligible = True
    if reference is not None:
        previous = errors(reference)
        if set(previous) != set(measured):
            raise ValueError("Refiner candidates must use exactly the same validation photos")
        regressions = [key for key, error in measured.items()
                       if error - previous[key] > MAXIMUM_PHOTO_REGRESSION]
        newly_failed = [key for key, error in measured.items() if error > .04 and previous[key] <= .04]
        newly_fixed = [key for key, error in measured.items() if error <= .04 and previous[key] > .04]
        tail_regression = bool(tail > np.percentile(list(previous.values()), 95) + 1e-6)
        eligible = (len(regressions) <= MAXIMUM_REGRESSION_SHARE * len(measured)
                    and len(newly_failed) <= MAXIMUM_NEW_FAILURE_SHARE * len(measured)
                    and (not newly_failed or len(newly_fixed) > len(newly_failed)) and not tail_regression)
    return {"key": [-robust, -tail, -mean], "eligible": bool(eligible),
            "robust_geometry_error": robust, "p95_worst_corner_error": tail,
            "capped_mean_corner_error": mean, "large_regression_sample_ids": regressions,
            "new_failed_crop_sample_ids": newly_failed, "newly_fixed_crops": len(newly_fixed),
            "tail_regression": tail_regression}


def train_refiner(manifest: Path, artifacts_root: Path, model_version: str, epochs: int, batch_size: int,
                  learning_rate: float, workers: int, pretrained: bool, resume: Path | None, device_name: str,
                  seed: int, cuda_index: int | None, max_batches: int | None = None,
                  coarse_checkpoint: Path | None = None) -> dict[str, Any]:
    if epochs < 1 or batch_size < 1:
        raise ValueError("Epochs and batch size must be positive")
    torch.manual_seed(seed)
    records, root, _ = read_manifest(manifest)
    training = [item for item in records if item.split == "train" and item.card_present]
    validation = [item for item in records if item.split == "validation" and item.source_kind == "real"]
    if not training:
        raise ValueError("Refiner training requires annotated positive photographs")
    device = _device(device_name, cuda_index)
    enable_cuda_tf32(device)
    output = artifacts_root.resolve() / model_version
    output.mkdir(parents=True, exist_ok=True)
    from .extraction import _load_model, _write_jsonl
    from .extraction_evaluation import predict, refine_predictions, summarize
    from .extraction_phone import PHONE_PIPELINE_POLICY, phone_frame
    coarse_checkpoint = coarse_checkpoint or output / "best.pt"
    if not coarse_checkpoint.is_file():
        raise ValueError("Train the coarse extractor before selecting its corner refiner")
    coarse_config, coarse_model = _load_model(coarse_checkpoint, device)
    if coarse_config.get("manifest_sha256") != _sha256(manifest):
        raise ValueError("Refiner selection extractor was trained on a different manifest snapshot")
    if not any(item.card_present for item in validation):
        raise ValueError("Refiner selection requires independent real validation card photographs")
    coarse_validation = predict(coarse_model, validation, root, device, max(batch_size, 128), workers, coarse_config,
                                "Phone coarse validation for refiner selection")
    del coarse_model
    _write_jsonl(output / "refiner-validation-coarse.jsonl", coarse_validation)
    # Pre-decode static validation phone_frames once (~690 MB for 750 photos) so 60 epochs of refine_predictions
    # never re-open 45,000 JPEGs from disk.
    valid_ids = {item["sample_id"] for item in coarse_validation if item["quad_valid"]}
    valid_records = [item for item in validation if item.sample_id in valid_ids]
    def _decode_val_frame(record: ExtractionRecord) -> tuple[str, np.ndarray]:
        with Image.open(root / record.image_path) as image:
            return record.sample_id, phone_frame(image)
    if workers > 0 and len(valid_records) > 1:
        with ThreadPoolExecutor(max_workers=min(8, workers)) as pool:
            val_frame_cache = dict(pool.map(_decode_val_frame, valid_records))
    else:
        val_frame_cache = dict(_decode_val_frame(record) for record in valid_records)
    config = _configuration(records, manifest, model_version, seed, pretrained, epochs, batch_size)
    config.update(learning_rate=learning_rate, selection_policy=REFINER_SELECTION_POLICY,
                  evaluation_pipeline=PHONE_PIPELINE_POLICY, coarse_checkpoint_sha256=_sha256(coarse_checkpoint),
                  maximum_photo_regression=MAXIMUM_PHOTO_REGRESSION, maximum_regression_share=MAXIMUM_REGRESSION_SHARE,
                  maximum_new_failure_share=MAXIMUM_NEW_FAILURE_SHARE)
    checkpoint = torch.load(resume, map_location="cpu", weights_only=False) if resume else None
    if checkpoint:
        for key in ("architecture", "manifest_sha256", "crop_size", "crop_half_extent", "seed", "epochs",
                    "batch_images", "learning_rate", "noise", "selection_policy", "evaluation_pipeline",
                    "coarse_checkpoint_sha256", "maximum_photo_regression"):
            if checkpoint.get(key) != config.get(key):
                raise ValueError(f"Resume refiner checkpoint {key} does not match this run; start a fresh run")
    model = CornerRefiner(pretrained=pretrained and checkpoint is None).to(device)
    optimizer = torch.optim.AdamW(model.parameters(), lr=learning_rate, weight_decay=1e-4,
                                  fused=(device.type == "cuda"))
    total_steps = epochs
    scheduler = torch.optim.lr_scheduler.LambdaLR(optimizer, lambda index: min(1., (index + 1) / 3)
                                                  * (.02 + .98 * (1 + math.cos(math.pi * index / total_steps)) / 2))
    scaler = torch.amp.GradScaler("cuda", enabled=device.type == "cuda")
    start, best, history, best_predictions, best_key = 1, None, [], None, None
    if checkpoint:
        model.load_state_dict(checkpoint["model_state"])
        optimizer.load_state_dict(checkpoint["optimizer_state"])
        for opt_state in optimizer.state.values():
            for opt_key, opt_val in opt_state.items():
                if isinstance(opt_val, Tensor):
                    opt_state[opt_key] = opt_val.to(device)
        scheduler.load_state_dict(checkpoint["scheduler_state"])
        scaler.load_state_dict(checkpoint["scaler_state"])
        start, best, history = checkpoint["epoch"] + 1, checkpoint["best_mean_corner_error"], checkpoint["history"]
        best_predictions, best_key = checkpoint["best_validation_predictions"], checkpoint["best_selection_key"]
        if best_predictions is not None and not (output / "refiner.pt").is_file():
            raise ValueError("The selected corner refiner is missing; restore refiner.pt before resuming")
    # Real photos are few; several noisy views per photo per epoch give the refiner many corner examples.
    # Pre-pack bounded card ROIs into a temp memmap (cuts 960k JPEG decodes -> 4k) and run camera artifacts on GPU.
    cache_dir = Path(tempfile.mkdtemp(prefix="deckino-refiner-cache-"))
    dataset: RefinerDataset | None = None
    loader: DataLoader | None = None
    norm_mean = torch.tensor(NORMALIZE_MEAN, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    norm_std = torch.tensor(NORMALIZE_STD, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    try:
        memmap_spec = _build_refiner_memmap_cache(root, training, workers, cache_dir)
        dataset = RefinerDataset(root, training, True, seed, repeats=4, memmap_spec=memmap_spec, gpu_augment=True)
        loader = DataLoader(dataset, batch_size=batch_size, shuffle=True, num_workers=workers, collate_fn=_collate,
                            pin_memory=device.type == "cuda", persistent_workers=workers > 0,
                            prefetch_factor=4 if workers else None,
                            drop_last=len(dataset) > batch_size,
                            generator=torch.Generator().manual_seed(seed))
        _write_json(output / "refiner-config.json", config)
        refiner_loss_keys = ("loss", "point_l1", "heatmap_kl", "uncertainty_nll")
        timer = TrainingTimer(epochs)
        for epoch in range(start, epochs + 1):
            timer.begin(epoch)
            dataset.epoch = epoch
            model.train()
            gpu_totals = {key: torch.zeros((), device=device) for key in refiner_loss_keys}
            steps = len(loader) if max_batches is None else min(len(loader), max_batches)
            for batch, (crops_u8, targets, valid, _) in enumerate(loader, 1):
                if batch > steps:
                    break
                crops_u8 = crops_u8.to(device, non_blocking=True)
                crops = (apply_camera_artifacts_gpu(crops_u8) - norm_mean) / norm_std
                targets = targets.to(device, non_blocking=True)
                valid = valid.to(device, non_blocking=True)
                optimizer.zero_grad(set_to_none=True)
                with torch.autocast(device_type=device.type, dtype=torch.float16, enabled=device.type == "cuda"):
                    outputs = model(crops)
                loss, parts = refiner_loss(outputs, targets, valid)
                scaler.scale(loss).backward()
                scaler.unscale_(optimizer)
                torch.nn.utils.clip_grad_norm_(model.parameters(), 5.)
                scaler.step(optimizer)
                scaler.update()
                gpu_totals["loss"] = gpu_totals["loss"] + loss.detach()
                for key, value in parts.items():
                    gpu_totals[key] = gpu_totals[key] + value.detach()
                if batch == 1 or batch == steps or batch % 10 == 0:
                    host_vals = torch.stack([gpu_totals[key] for key in refiner_loss_keys]).cpu().tolist()
                    if not math.isfinite(host_vals[0]):
                        raise RuntimeError(f"Refiner training produced a non-finite loss at epoch {epoch}, batch {batch}")
                    emit("extraction_refiner_progress", epoch=epoch, epochs=epochs, batch=batch, total_batches=steps,
                         **timer.progress(batch, steps),
                         **{key: value / batch for key, value in zip(refiner_loss_keys, host_vals)})
            totals = dict(zip(refiner_loss_keys, torch.stack([gpu_totals[key] for key in refiner_loss_keys]).cpu().tolist()))
            if not math.isfinite(totals["loss"]):
                raise RuntimeError(f"Refiner training produced a non-finite loss at epoch {epoch}")
            scheduler.step()
            predictions = refine_predictions(model, coarse_validation, validation, root, device, frame_cache=val_frame_cache)
            metrics = summarize(predictions, 0., 0.)
            decision = refiner_selection(predictions, best_predictions if best_predictions is not None else coarse_validation)
            improved = decision["eligible"] and (best_key is None or tuple(decision["key"]) > tuple(best_key))
            if improved:
                best, best_key, best_predictions = metrics["mean_corner_error"], decision["key"], predictions
            row = {"epoch": epoch, **{key: value / max(1, steps) for key, value in totals.items()},
                   "validation": metrics, "selection": decision, "selected": improved}
            history.append(row)
            model_state_cpu = _cpu(model.state_dict())
            saved = {**config, "epoch": epoch, "model_state": model_state_cpu, "history": history,
                     "best_mean_corner_error": best, "validation_metrics": metrics,
                     "best_selection_key": best_key, "best_validation_predictions": best_predictions}
            _atomic_torch_save({**saved, "optimizer_state": _cpu(optimizer.state_dict()),
                                "scheduler_state": scheduler.state_dict(), "scaler_state": scaler.state_dict()},
                               output / "refiner-last.pt")
            if improved:
                _atomic_torch_save(saved, output / "refiner.pt")
            emit("extraction_refiner_epoch_completed", **row, **timer.finish())
    finally:
        if dataset is not None:
            dataset.close()
        if loader is not None:
            del loader
            gc.collect()
        shutil.rmtree(cache_dir, ignore_errors=True)
    _write_json(output / "refiner-history.json", history)
    if best_predictions is None:
        raise RuntimeError("No corner refiner passed phone validation regression guards; keep the previous model")
    _write_json(output / "refiner-selection.json", {"policy": REFINER_SELECTION_POLICY,
        "inference_pipeline": PHONE_PIPELINE_POLICY, "coarse_checkpoint_sha256": config["coarse_checkpoint_sha256"],
        "validation_sample_ids": [item.sample_id for item in validation],
        "selected_key": best_key, "selected_vs_coarse": refiner_selection(best_predictions, coarse_validation),
        "maximum_photo_regression": MAXIMUM_PHOTO_REGRESSION, "maximum_regression_share": MAXIMUM_REGRESSION_SHARE,
        "maximum_new_failure_share": MAXIMUM_NEW_FAILURE_SHARE})
    result = {"model_version": model_version, "completed_epoch": epochs, "best_mean_corner_error": best}
    emit("extraction_refiner_completed", **result)
    return result


def load_refiner(path: Path, device: torch.device) -> tuple[dict[str, Any], CornerRefiner]:
    checkpoint = torch.load(path, map_location="cpu", weights_only=False)
    if checkpoint.get("architecture") != REFINER_ARCHITECTURE or checkpoint.get("crop_size") != CROP_SIZE:
        raise ValueError("Unsupported corner refiner architecture or crop size")
    model = CornerRefiner().to(device)
    model.load_state_dict(checkpoint["model_state"])
    model.eval()
    return checkpoint, model


@torch.inference_mode()
def refine_corners(model: CornerRefiner, image: Image.Image, corners: Sequence[dict[str, float]],
                   device: torch.device, passes: int = DEFAULT_PASSES,
                   maximum_uncertainty: float = MAXIMUM_CORNER_UNCERTAINTY) -> dict[str, Any]:
    """Refine normalized [TopLeft, TopRight, BottomRight, BottomLeft] corners on the full photograph.

    `refined` is true when at least one corner was moved; `corner_refined` says which.
    """
    image = image.convert("RGB")
    coarse = _pixels(corners, image.width, image.height)
    diagonal = _diagonal(coarse)
    points = coarse.copy()
    uncertainty = [None] * 4
    working = WorkingImage(image, diagonal)
    for _ in range(max(1, passes)):
        crops, frames = corner_crops(working, points, diagonal)
        outputs = model(torch.stack([_to_tensor(crop) for crop in crops]).to(device))
        predicted = outputs["points"].cpu().double().numpy()
        scales = outputs["log_scale"].exp().cpu().double().numpy()
        refined = []
        for index, ((origin, matrix), point) in enumerate(zip(frames, predicted)):
            refined.append(origin + matrix @ point)
            # Laplace scale in crop pixels -> fraction of the card diagonal.
            uncertainty[index] = float(scales[index] * np.linalg.norm(matrix @ np.array([1., 0.]))
                                       / (float(np.mean(working.scale)) * diagonal))
        points = working.to_source(np.array(refined))
    return serve_refinement(points, coarse, diagonal, uncertainty, corners, image.width, image.height,
                            maximum_uncertainty)


def serve_refinement(points: np.ndarray, coarse: np.ndarray, diagonal: float, uncertainty: list[float | None],
                     corners: Sequence[dict[str, float]], width: int, height: int,
                     maximum_uncertainty: float = MAXIMUM_CORNER_UNCERTAINTY) -> dict[str, Any]:
    """Pick, per corner, the refined or the coarse point. Shared with the phone's in-graph refiner reference."""
    shifts = np.linalg.norm(points - coarse, axis=1) / diagonal
    # Keep the coarse corner wherever the refiner is unsure or left its crop.
    corner_refined = [bool(shift <= CROP_HALF_EXTENT and value <= maximum_uncertainty)
                      for shift, value in zip(shifts, uncertainty)]
    # Unrefined corners are returned exactly as given, without a pixel round trip.
    result = [refined_point if refined else {"x": float(point["x"]), "y": float(point["y"])}
              for refined_point, refined, point in zip(_normalized(points, width, height),
                                                        corner_refined, corners)]
    try:
        _validate_quad(result)
    except ValueError:
        corner_refined = [False] * 4
        result = [dict(point) for point in corners]
    served_shifts = [float(shift) if refined else 0. for shift, refined in zip(shifts, corner_refined)]
    return {"corners": result, "refined": any(corner_refined), "corner_refined": corner_refined,
            "corner_uncertainty": uncertainty, "corner_shift": served_shifts,
            "coarse_corners": [dict(point) for point in corners]}
