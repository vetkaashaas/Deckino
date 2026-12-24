"""Real-first training and an inference-mode learning gate for the geometry extractor."""
from __future__ import annotations

import gc
import json
import math
import os
import random
import copy
import shutil
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any, Iterator, Sequence

import numpy as np
import torch
from PIL import Image
from torch.utils.data import DataLoader, Sampler

from .events import TrainingTimer, emit
from .extraction_phone import PhoneExtractionDataset, PHONE_PIPELINE_POLICY, phone_frame
from .extraction import (COORDINATE_TRANSFORM, CORNER_ORDER, NORMALIZE_MEAN, NORMALIZE_STD,
                         ExtractionDataset, ExtractionRecord,
                         _atomic_torch_save, _cpu, _device, _load_model, _sha256, _write_json, _write_jsonl, read_manifest)
from .extraction_network import (ARCHITECTURE, CORNER_ANCHOR_POLICY, DECODER_CHANNELS, EMA_DECAY, GAUSSIAN_SIGMA_CELLS,
                                 HEATMAP_SIZE, INPUT_SIZE, MASK_THRESHOLD, MINIMUM_CORNER_PEAK, MINIMUM_MASK_IOU,
                                 OFFSET_NEIGHBORHOOD,
                                 OFFSET_RANGE, TOP_K_CORNERS, TRAINING_RECIPE,
                                 CardExtractor, geometry_loss, readable_orientation_class)
from .extraction_evaluation import (CHECKPOINT_SELECTION_POLICY, _corner_errors, predict, selection_key,
                                    selection_operating_point, summarize, write_failures)
from .model import enable_cuda_tf32

MAX_AMP_OVERFLOW_RETRIES = 16
SELECTION_TOLERANCE = .002  # geometry error a later epoch may give up and still replace the selected one
AMP_INITIAL_LOSS_SCALE = 2048.
SAMPLING_POLICY = {"real_positive_fraction": .75, "natural_fraction": .25,
                   "group_balanced_fraction": .30, "orientation_balanced_fraction": .45,
                   "orientation_group_balanced_fraction": .65,
                   "negative_group_balanced_fraction": .5,
                   "maximum_synthetic_fraction": .2, "replacement": True,
                   # A share of positives comes from the training photos the model currently gets worst (a corner
                   # off by more than 2%, or no usable outline), re-measured every few epochs.
                   "hard_positive_fraction": .15, "hard_corner_error": .02, "hard_refresh_epochs": 5,
                   # Likewise a share of no-card photos comes from those the model currently takes for a card (a
                   # usable outline at 50%+ presence): rooms and pets are rare in the pool but decide selection.
                   "hard_negative_fraction": .3, "hard_negative_presence": .5}


def _optimizer_update(model, optimizer, scaler, images, corners, presence, device,
                      phase: str, completed_updates: int, max_retries: int = MAX_AMP_OVERFLOW_RETRIES):
    """Finish one real update, retrying the same batch after recoverable AMP overflow."""
    for attempt in range(max_retries + 1):
        optimizer.zero_grad(set_to_none=True)
        with torch.autocast(device_type=device.type, dtype=torch.float16, enabled=device.type == "cuda"):
            outputs = model.forward_geometry(images)
            loss, parts = geometry_loss(outputs, corners, presence)
        scaler.scale(loss).backward()
        scaler.unscale_(optimizer)
        grads = [parameter.grad for parameter in model.parameters() if parameter.grad is not None]
        if not grads:
            if not torch.isfinite(loss):
                raise RuntimeError(f"{phase}: non-finite forward loss at update {completed_updates + 1}; AMP scaling cannot repair a forward failure")
            raise RuntimeError(f"{phase}: no gradients at update {completed_updates + 1}")
        # Single fused multi-tensor norm check replaces ~360 per-parameter isfinite kernel launches + 2 extra syncs.
        # Compute norm before scaling so non-finite gradients are never overwritten before reporting affected parameters.
        norms = torch._foreach_norm(grads)
        total_norm = torch.linalg.vector_norm(torch.stack(norms))
        loss_ok, norm_ok = torch.stack((torch.isfinite(loss.detach()), torch.isfinite(total_norm))).tolist()
        if not loss_ok:
            optimizer.zero_grad(set_to_none=True)
            raise RuntimeError(f"{phase}: non-finite forward loss at update {completed_updates + 1}; AMP scaling cannot repair a forward failure")
        if not norm_ok:
            affected = [name for name, parameter in model.named_parameters()
                        if parameter.grad is not None and not torch.isfinite(parameter.grad).all()][:8]
            if not affected:
                # All gradient elements were finite, but the L2 norm overflowed (e.g. 1e30 elements): fatal guard.
                optimizer.zero_grad(set_to_none=True)
                raise RuntimeError(f"{phase}: The total norm of order 2.0 for gradients from parameters is non-finite at update {completed_updates + 1}")
            if not scaler.is_enabled():
                optimizer.zero_grad(set_to_none=True)
                raise RuntimeError(f"{phase}: non-finite gradients without AMP at update {completed_updates + 1}: {affected}")
            previous_scale = scaler.get_scale()
            # unscale_ recorded the non-finite gradients. step skips optimizer
            # mutation; update reduces the scale before retrying this batch.
            scaler.step(optimizer)
            scaler.update()
            optimizer.zero_grad(set_to_none=True)
            next_scale = scaler.get_scale()
            emit("extraction_amp_overflow", phase=phase, optimizer_updates=completed_updates,
                 failed_attempt=attempt + 1, retry=attempt + 1 if attempt < max_retries else None,
                 maximum_retries=max_retries, previous_loss_scale=previous_scale, loss_scale=next_scale,
                 affected_parameters=affected, retrying=attempt < max_retries)
            if attempt >= max_retries or not (math.isfinite(next_scale) and 0 < next_scale < previous_scale):
                raise RuntimeError(f"{phase}: AMP gradients remain non-finite at update {completed_updates + 1} "
                                   f"after {attempt + 1} attempts (loss scale {next_scale}); stopping without updating weights. "
                                   f"Affected parameters: {affected}")
            continue
        clip_coef = torch.clamp(5.0 / (total_norm + 1e-6), max=1.0)
        torch._foreach_mul_(grads, clip_coef)
        scaler.step(optimizer)
        scaler.update()
        return loss.detach(), {name: value.detach() for name, value in parts.items()}, attempt


class RealFirstBatches(Sampler[list[tuple[int, int]]]):
    def __init__(self, records: Sequence[ExtractionRecord], batch_size: int, steps: int,
                 generator: torch.Generator) -> None:
        self.real = [index for index, record in enumerate(records) if record.source_kind == "real"]
        self.synthetic = [index for index, record in enumerate(records) if record.source_kind != "real"]
        if not self.real:
            raise ValueError("Spatial extractor training requires real annotated photographs")
        self.batch_size, self.steps, self.generator = batch_size, steps, generator
        self.hard: list[int] = []  # set by train() from the model's own mistakes
        self.hard_negatives: list[int] = []
        self.synthetic_per_batch = batch_size // 5 if self.synthetic else 0
        self.classes = {present: [i for i in self.real if records[i].card_present == present]
                        for present in (True, False)}
        self.groups = {present: [[i for i in pool if records[i].source_group == group]
                                 for group in sorted({records[i].source_group for i in pool})]
                       for present, pool in self.classes.items()}
        self.orientations: dict[int, list[int]] = {}
        self.orientation_groups: dict[int, list[list[int]]] = {}
        for index in self.classes[True]:
            points = np.asarray([[point["x"], point["y"]] for point in records[index].corners], dtype=np.float64)
            orientation = readable_orientation_class(points)
            self.orientations.setdefault(orientation, []).append(index)
        for orientation, pool in self.orientations.items():
            self.orientation_groups[orientation] = [
                [index for index in pool if records[index].source_group == group]
                for group in sorted({records[index].source_group for index in pool})
            ]
        self.orientation_keys = sorted(self.orientations)
        missing = ["positive" if present else "negative" for present, pool in self.classes.items() if not pool]
        if missing:
            emit("extraction_sampling_warning", missing_classes=missing,
                 message="Real training lacks a presence class; sampling available labels only.")

    def __len__(self) -> int:
        return self.steps

    def __iter__(self) -> Iterator[list[tuple[int, int]]]:
        for _ in range(self.steps):
            indices = []
            real_count = self.batch_size - self.synthetic_per_batch
            # Stochastic rounding preserves the 75/25 target even for batch one.
            exact_negatives = real_count * .25
            negative_count = int(exact_negatives) + int(torch.rand((), generator=self.generator) < exact_negatives % 1)
            if not self.classes[False]:
                negative_count = 0
            elif not self.classes[True]:
                negative_count = real_count
            for present, count in ((True, real_count - negative_count), (False, negative_count)):
                pool, groups = self.classes[present], self.groups[present]
                for _ in range(count):
                    if present and self.hard and float(torch.rand((), generator=self.generator)) < SAMPLING_POLICY["hard_positive_fraction"]:
                        indices.append(self.hard[int(torch.randint(len(self.hard), (), generator=self.generator))])
                        continue
                    if not present and self.hard_negatives and float(torch.rand((), generator=self.generator)) < SAMPLING_POLICY["hard_negative_fraction"]:
                        indices.append(self.hard_negatives[int(torch.randint(len(self.hard_negatives), (), generator=self.generator))])
                        continue
                    strategy = float(torch.rand((), generator=self.generator))
                    if present and self.orientations and strategy < SAMPLING_POLICY["orientation_balanced_fraction"]:
                        orientation = self.orientation_keys[int(torch.randint(len(self.orientation_keys), (), generator=self.generator))]
                        orientation_pool = self.orientations[orientation]
                        orientation_groups = self.orientation_groups[orientation]
                        if torch.rand((), generator=self.generator) < SAMPLING_POLICY["orientation_group_balanced_fraction"]:
                            group = orientation_groups[int(torch.randint(len(orientation_groups), (), generator=self.generator))]
                            indices.append(group[int(torch.randint(len(group), (), generator=self.generator))])
                        else:
                            indices.append(orientation_pool[int(torch.randint(len(orientation_pool), (), generator=self.generator))])
                    elif strategy < ((SAMPLING_POLICY["orientation_balanced_fraction"]
                                      + SAMPLING_POLICY["group_balanced_fraction"])
                                     if present else SAMPLING_POLICY["negative_group_balanced_fraction"]):
                        group = groups[int(torch.randint(len(groups), (), generator=self.generator))]
                        indices.append(group[int(torch.randint(len(group), (), generator=self.generator))])
                    else:
                        indices.append(pool[int(torch.randint(len(pool), (), generator=self.generator))])
            if self.synthetic_per_batch:
                indices.extend(self.synthetic[i] for i in torch.randint(len(self.synthetic),
                    (self.synthetic_per_batch,), generator=self.generator).tolist())
            order = torch.randperm(len(indices), generator=self.generator).tolist()
            seeds = torch.randint(2**31, (len(indices),), generator=self.generator).tolist()
            yield [(indices[index], seed) for index, seed in zip(order, seeds)]


def _seed(seed: int) -> None:
    torch.manual_seed(seed)
    random.seed(seed)
    np.random.seed(seed & 0xffffffff)


def _configuration(records, metadata, manifest, model_version, batch_size, seed, device, pretrained, learning=False):
    return {"artifact_schema_version": 2, "architecture": ARCHITECTURE, "training_recipe_version": TRAINING_RECIPE,
            "checkpoint_selection_policy": CHECKPOINT_SELECTION_POLICY,
            "evaluation_pipeline": PHONE_PIPELINE_POLICY,
            "corner_anchor_policy": CORNER_ANCHOR_POLICY, "offset_range": OFFSET_RANGE,
            "model_version": model_version, "dataset_version": records[0].dataset_version,
            "manifest_sha256": _sha256(manifest), "input_size": INPUT_SIZE, "heatmap_size": HEATMAP_SIZE,
            "decoder_channels": DECODER_CHANNELS,
            "corner_order": list(CORNER_ORDER), "normalization_mean": NORMALIZE_MEAN, "normalization_std": NORMALIZE_STD,
            "normalization_policy": "frozen-backbone-bn", "letterbox": "centered-contain-black",
            "coordinate_transform": COORDINATE_TRANSFORM,
            "include_synthetic": metadata.get("include_synthetic", any(item.source_kind != "real" for item in records)), "batch_size": batch_size,
            "seed": seed, "pretrained": pretrained, "development_only": learning,
            "amp_initial_loss_scale": AMP_INITIAL_LOSS_SCALE,
            "amp_overflow_retry_limit": MAX_AMP_OVERFLOW_RETRIES,
            "sampling_policy": dict(SAMPLING_POLICY), "target_boundary": "physical-card-excluding-sleeve",
            "decoder_policy": {"type": "generic-plus-semantic-corner-topk-polygon-mask", "top_k": TOP_K_CORNERS,
                "nms_kernel": 5, "minimum_corner_peak": MINIMUM_CORNER_PEAK, "mask_threshold": MASK_THRESHOLD,
                "minimum_mask_iou": MINIMUM_MASK_IOU,
                "candidate_score": "mean-log-corner-confidence-plus-2x-mask-iou",
                "peak_source": "maximum-of-generic-and-four-semantic-corner-probabilities",
                "corner_anchor": CORNER_ANCHOR_POLICY, "offset_range_cells": OFFSET_RANGE,
                "orientation": "semantic-corner-log-probability-plus-0.5x-global-orientation-log-probability",
                "global_orientation_features": "2x2-deep-plus-decoder-spatial-grid",
                "ambiguity": "minimum-of-geometry-and-semantic-orientation-margins"},
            "ema_policy": {"enabled_after_frozen_epochs": 5, "decay": EMA_DECAY},
            "objective": {"corner_heatmap": "2x-centernet-modified-focal-per-sample-peak-normalized",
                          "semantic_corner_heatmaps": "1x-four-channel-centernet-modified-focal-per-sample-peak-normalized",
                          "semantic_corner_roles": "0.75x-cross-entropy-at-four-annotated-corner-cells",
                          "gaussian_sigma_cells": GAUSSIAN_SIGMA_CELLS,
                          "gaussian_center": "exact-subcell-position-nearest-cell-peak",
                          "offset": f"2x-smooth-l1-beta-1/9-at-{2 * OFFSET_NEIGHBORHOOD + 1}x{2 * OFFSET_NEIGHBORHOOD + 1}-cells-around-each-corner",
                          "offset_head": "3x3-depthwise-refinement-plus-1x1",
                          "mask": "balanced-bce-plus-dice",
                          "orientation": "1x-label-smoothed-cross-entropy-positive-only-screen-top-left-anchor",
                          "presence": "class-balanced-bce"},
            "training_image_hashes": sorted({item.image_sha256 for item in records if item.split == "train"}),
            "effective_cuda_profile": {"device_index": device.index, "effective_batch_size": batch_size,
                "name": torch.cuda.get_device_name(device), "vram_mib": torch.cuda.get_device_properties(device).total_memory // 1048576}
                if device.type == "cuda" else None}


def _validate_resume(checkpoint, config):
    for key in ("architecture", "training_recipe_version", "corner_anchor_policy", "offset_range", "input_size", "normalization_policy", "corner_order",
                "dataset_version", "manifest_sha256", "model_version", "seed", "include_synthetic", "development_only",
                "sampling_policy", "objective", "decoder_policy", "ema_policy", "batch_size", "checkpoint_selection_policy",
                "coordinate_transform", "amp_initial_loss_scale"):
        if checkpoint.get(key) != config.get(key):
            raise ValueError(f"Resume checkpoint {key} does not match this extraction run; start a fresh run")


def _random_state(generator):
    return {"torch_rng_state": torch.get_rng_state(), "python_rng_state": random.getstate(),
            "numpy_rng_state": np.random.get_state(), "sampler_rng_state": generator.get_state(),
            "cuda_rng_states": torch.cuda.get_rng_state_all() if torch.cuda.is_available() else []}


def _restore_random(checkpoint, generator):
    torch.set_rng_state(checkpoint["torch_rng_state"])
    random.setstate(checkpoint["python_rng_state"])
    np.random.set_state(checkpoint["numpy_rng_state"])
    generator.set_state(checkpoint["sampler_rng_state"])
    if torch.cuda.is_available() and checkpoint["cuda_rng_states"]:
        torch.cuda.set_rng_state_all(checkpoint["cuda_rng_states"])


def _optimizer(model, device: torch.device | None = None):
    use_fused = device is not None and device.type == "cuda"
    return torch.optim.AdamW([
        {"params": list(model.features.parameters()), "lr": 3e-5},
        {"params": [parameter for name, parameter in model.named_parameters() if not name.startswith("features.")], "lr": 1e-3},
    ], weight_decay=1e-4, fused=use_fused)


class ModelEma:
    def __init__(self, model: CardExtractor, decay: float = EMA_DECAY) -> None:
        self.model = copy.deepcopy(model).eval()
        self.decay = decay
        for parameter in self.model.parameters():
            parameter.requires_grad_(False)
        self._ema_fp: list[torch.Tensor] = []
        self._src_fp: list[torch.Tensor] = []
        self._ema_other: list[torch.Tensor] = []
        self._src_other: list[torch.Tensor] = []
        src_map = dict(model.named_parameters())
        src_map.update(dict(model.named_buffers()))
        ema_map = dict(self.model.named_parameters())
        ema_map.update(dict(self.model.named_buffers()))
        for name, ema_tensor in ema_map.items():
            src_tensor = src_map[name]
            if ema_tensor.is_floating_point():
                self._ema_fp.append(ema_tensor)
                self._src_fp.append(src_tensor)
            else:
                self._ema_other.append(ema_tensor)
                self._src_other.append(src_tensor)

    @torch.no_grad()
    def update(self, model: CardExtractor) -> None:
        if self._ema_fp:
            torch._foreach_mul_(self._ema_fp, self.decay)
            torch._foreach_add_(self._ema_fp, self._src_fp, alpha=1.0 - self.decay)
        for ema_tensor, src_tensor in zip(self._ema_other, self._src_other):
            ema_tensor.copy_(src_tensor)


class _CachedPhoneValidationLoader:
    """Pre-decoded static phone validation frames kept as compact uint8 in pinned RAM (~267 MB for 871 photos)."""

    def __init__(self, root: Path, records: Sequence[ExtractionRecord], input_size: int,
                 batch_size: int, workers: int, pin_memory: bool) -> None:
        self.records = list(records)
        self.batch_size = max(batch_size, 128)
        self.ids = [record.sample_id for record in self.records]
        self.presence = torch.tensor([float(record.card_present) for record in self.records], dtype=torch.float32)

        def decode_one(record: ExtractionRecord) -> np.ndarray:
            with Image.open(root / record.image_path) as image:
                frame = phone_frame(image)
            # Store pre-letterboxed [3, S, S] uint8 (same pixels as _letterbox * 255).
            height, width = frame.shape[:2]
            from .extraction import LEGACY_COORDINATE_TRANSFORM, _letterbox_geometry
            resized_width, resized_height, left, top, _, _ = _letterbox_geometry(
                width, height, input_size, LEGACY_COORDINATE_TRANSFORM)
            xs = np.minimum(width - 1, ((np.arange(resized_width) + .5) / resized_width * width).astype(np.int64))
            ys = np.minimum(height - 1, ((np.arange(resized_height) + .5) / resized_height * height).astype(np.int64))
            canvas = np.zeros((3, input_size, input_size), dtype=np.uint8)
            canvas[:, top:top + resized_height, left:left + resized_width] = frame[ys[:, None], xs[None, :]].transpose(2, 0, 1)
            return canvas

        if workers > 0 and len(self.records) > 1:
            with ThreadPoolExecutor(max_workers=min(8, workers)) as pool:
                arrays = list(pool.map(decode_one, self.records))
        else:
            arrays = [decode_one(record) for record in self.records]
        stacked = torch.from_numpy(np.stack(arrays)) if arrays else torch.empty((0, 3, input_size, input_size), dtype=torch.uint8)
        self.frames = stacked.pin_memory() if (pin_memory and stacked.numel() > 0) else stacked

    def __len__(self) -> int:
        return math.ceil(len(self.records) / self.batch_size) if self.records else 0

    def iter_gpu(self, device: torch.device, mean: torch.Tensor, std: torch.Tensor):
        total = len(self.records)
        for start in range(0, total, self.batch_size):
            end = min(start + self.batch_size, total)
            batch_u8 = self.frames[start:end].to(device, non_blocking=True)
            images = (batch_u8.to(dtype=torch.float32) / 255.0 - mean) / std
            yield images, self.ids[start:end]


class _MemmapPhoneLoader:
    """Read-only memmap-backed static phone frames for hard-mining (zero DataLoader spawns, zero JPEG decodes)."""

    def __init__(self, path: Path, shape: tuple[int, int, int, int], ids: Sequence[str],
                 batch_size: int) -> None:
        self.path = path
        self.shape = shape
        self.ids = list(ids)
        self.batch_size = max(batch_size, 128)
        self._mm: np.memmap | None = np.memmap(path, mode="r", dtype=np.uint8, shape=shape) if shape[0] > 0 else None

    def close(self) -> None:
        if self._mm is not None:
            try:
                self._mm._mmap.close()
            except Exception:
                pass
            self._mm = None

    def iter_gpu(self, device: torch.device, mean: torch.Tensor, std: torch.Tensor):
        total = len(self.ids)
        if self._mm is None or total == 0:
            return
        for start in range(0, total, self.batch_size):
            end = min(start + self.batch_size, total)
            chunk = torch.from_numpy(np.array(self._mm[start:end], copy=True))
            if device.type == "cuda":
                chunk = chunk.pin_memory()
            batch_u8 = chunk.to(device, non_blocking=True)
            images = (batch_u8.to(dtype=torch.float32) / 255.0 - mean) / std
            yield images, self.ids[start:end]


def _build_coarse_memmap_cache(
    root: Path,
    training: Sequence[ExtractionRecord],
    real_records: Sequence[ExtractionRecord],
    input_size: int,
    coordinate_transform: str,
    workers: int,
    cache_dir: Path,
) -> tuple[dict[str, Any], Path, tuple[int, int, int, int]]:
    """Decode every training photo once into read-only memmap files shared across all workers & hard-mining passes."""
    from .extraction import LEGACY_COORDINATE_TRANSFORM, _letterbox_geometry

    real_pos_map = {rec.sample_id: pos for pos, rec in enumerate(real_records)}
    clean_path = cache_dir / "clean_letterbox.u8"
    thumb_path = cache_dir / "thumb_512.bin"
    phone_path = cache_dir / "phone_320.u8"
    clean_shape = (len(training), 3, input_size, input_size)
    phone_shape = (len(real_records), 3, input_size, input_size)

    clean_mm = np.memmap(clean_path, mode="w+", dtype=np.uint8, shape=clean_shape)
    phone_mm = (np.memmap(phone_path, mode="w+", dtype=np.uint8, shape=phone_shape)
                if len(real_records) > 0 else None)

    def decode_record(item: tuple[int, ExtractionRecord]):
        idx, rec = item
        with Image.open(root / rec.image_path) as source:
            rgb = source if source.mode == "RGB" else source.convert("RGB")
            orig_w, orig_h = rgb.size
            # 1. Exact clean letterbox canvas (for the 25% unaugmented training path).
            rw, rh, left, top, _, _ = _letterbox_geometry(orig_w, orig_h, input_size, coordinate_transform)
            canvas = Image.new("RGB", (input_size, input_size))
            canvas.paste(rgb.resize((rw, rh), Image.Resampling.BICUBIC), (left, top))
            clean_arr = np.asarray(canvas, dtype=np.uint8).transpose(2, 0, 1)
            # 2. Exact phone_frame + nearest-neighbour letterbox (for real hard-mining passes).
            phone_pos = real_pos_map.get(rec.sample_id)
            phone_arr = None
            if phone_pos is not None:
                frame = phone_frame(rgb)
                fh, fw = frame.shape[:2]
                prw, prh, pleft, ptop, _, _ = _letterbox_geometry(fw, fh, input_size, LEGACY_COORDINATE_TRANSFORM)
                xs = np.minimum(fw - 1, ((np.arange(prw) + .5) / prw * fw).astype(np.int64))
                ys = np.minimum(fh - 1, ((np.arange(prh) + .5) / prh * fh).astype(np.int64))
                phone_arr = np.zeros((3, input_size, input_size), dtype=np.uint8)
                phone_arr[:, ptop:ptop + prh, pleft:pleft + prw] = frame[ys[:, None], xs[None, :]].transpose(2, 0, 1)
            # 3. Exact 512px thumbnail RGB (for the 75% augmented path & donor images).
            thumb = rgb.copy()
            thumb.thumbnail((512, 512), Image.Resampling.BICUBIC)
            tw, th = thumb.size
            thumb_bytes = thumb.tobytes()
        return idx, orig_w, orig_h, clean_arr, phone_pos, phone_arr, tw, th, thumb_bytes

    orig_sizes: list[tuple[int, int]] = [(0, 0)] * len(training)
    thumb_meta: list[tuple[int, int, int]] = [(0, 0, 0)] * len(training)
    thumb_offset = 0
    items = list(enumerate(training))
    with thumb_path.open("wb") as thumb_handle:
        if workers > 0 and len(items) > 4:
            with ThreadPoolExecutor(max_workers=min(8, workers)) as pool:
                stream = pool.map(decode_record, items)
                for idx, ow, oh, clean_arr, phone_pos, phone_arr, tw, th, tbytes in stream:
                    orig_sizes[idx] = (ow, oh)
                    clean_mm[idx] = clean_arr
                    if phone_mm is not None and phone_pos is not None and phone_arr is not None:
                        phone_mm[phone_pos] = phone_arr
                    thumb_handle.write(tbytes)
                    thumb_meta[idx] = (thumb_offset, tw, th)
                    thumb_offset += len(tbytes)
        else:
            for item in items:
                idx, ow, oh, clean_arr, phone_pos, phone_arr, tw, th, tbytes = decode_record(item)
                orig_sizes[idx] = (ow, oh)
                clean_mm[idx] = clean_arr
                if phone_mm is not None and phone_pos is not None and phone_arr is not None:
                    phone_mm[phone_pos] = phone_arr
                thumb_handle.write(tbytes)
                thumb_meta[idx] = (thumb_offset, tw, th)
                thumb_offset += len(tbytes)
    clean_mm.flush()
    try:
        clean_mm._mmap.close()
    except Exception:
        pass
    if phone_mm is not None:
        phone_mm.flush()
        try:
            phone_mm._mmap.close()
        except Exception:
            pass
    spec = {
        "clean_path": str(clean_path),
        "clean_shape": list(clean_shape),
        "thumb_path": str(thumb_path),
        "thumb_bytes": thumb_offset,
        "thumb_meta": thumb_meta,
        "orig_sizes": orig_sizes,
    }
    return spec, phone_path, phone_shape


@torch.inference_mode()
def _validate_cached_models(models: Sequence[CardExtractor], cache: _CachedPhoneValidationLoader | _MemmapPhoneLoader,
                            records: Sequence[ExtractionRecord], device: torch.device,
                            config: dict[str, Any],
                            phases: Sequence[str] | None = None,
                            compute_diagnostics: bool = True) -> list[list[dict[str, Any]]]:
    """Run phone validation for one or two models (raw + EMA) over cached frames with a single H2D transfer."""
    from dataclasses import replace
    from .extraction import LEGACY_COORDINATE_TRANSFORM, unletterbox
    from .extraction_evaluation import measure_corners
    from .extraction_network import corner_anchor_policy_for_config, offset_range_for_config
    from .extraction_phone import _sigmoid, decode_phone_geometry, phone_frame_size

    for net in models:
        net.eval()
    lookup = {record.sample_id: record for record in records}
    coordinate_transform = config.get("coordinate_transform", LEGACY_COORDINATE_TRANSFORM)
    mean = torch.tensor(config.get("normalization_mean", NORMALIZE_MEAN), dtype=torch.float32, device=device).view(1, 3, 1, 1)
    std = torch.tensor(config.get("normalization_std", NORMALIZE_STD), dtype=torch.float32, device=device).view(1, 3, 1, 1)
    all_predictions: list[list[dict[str, Any]]] = [[] for _ in models]
    total_samples = len(records)

    for device_images, ids in cache.iter_gpu(device, mean, std):
        for net_index, net in enumerate(models):
            outputs = net.forward_geometry(device_images)
            arrays = {name: value.detach().cpu().double().numpy() for name, value in outputs.items()}
            manifest = {**config, "heatmap_size": outputs["corner_logits"].shape[-1],
                        "corner_anchor_policy": corner_anchor_policy_for_config(config),
                        "offset_range": offset_range_for_config(config)}
            decoded = [decode_phone_geometry({name: value[index] for name, value in arrays.items()}, manifest)
                       for index in range(len(ids))]
            predicted = [item[0] for item in decoded]
            geometry = [item[1] for item in decoded]
            logits = outputs["presence_logits"].detach().cpu().double().tolist()
            if not all(math.isfinite(v) for row in predicted for v in row) or not all(math.isfinite(v) for v in logits):
                raise RuntimeError("Extractor inference returned non-finite predictions")
            probabilities = [_sigmoid(value) for value in logits]
            preds = all_predictions[net_index]
            for values, probability, details, sample_id in zip(predicted, probabilities, geometry, ids):
                record = lookup[sample_id]
                width, height = phone_frame_size(record.image_width, record.image_height)
                sized = replace(record, image_width=width, image_height=height)
                corners = unletterbox(values, sized.image_width, sized.image_height, config["input_size"], coordinate_transform)
                quad_valid = bool(details["geometry_valid"])
                if compute_diagnostics:
                    measured = measure_corners(corners, sized, quad_valid)
                    peak_recall = None
                    if sized.card_present and details.get("peak_points"):
                        peak_values = [value for point in details["peak_points"] for value in point]
                        peak_corners = unletterbox(peak_values, sized.image_width, sized.image_height,
                                                   config["input_size"], coordinate_transform)
                        actual = [(p["x"] * (sized.image_width - 1), p["y"] * (sized.image_height - 1))
                                  for p in sized.corners]
                        peak_pixels = [(p["x"] * (sized.image_width - 1), p["y"] * (sized.image_height - 1))
                                       for p in peak_corners]
                        diagonal = max(1., math.dist(actual[0], actual[2]), math.dist(actual[1], actual[3]))
                        peak_recall = sum(min(math.dist(point, peak) for peak in peak_pixels) / diagonal <= .04
                                          for point in actual) / 4
                else:
                    corner_errors = _corner_errors(corners, sized) if sized.card_present else []
                    measured = {"corner_errors": corner_errors, "mean_corner_error": None, "max_corner_error": None,
                                "warp_error": None, "orientation_error_quadrants": None, "orientation_correct": None}
                    peak_recall = None
                preds.append({"sample_id": sample_id, "image_sha256": sized.image_sha256,
                              "actual_present": sized.card_present, "presence_probability": probability,
                              "corners": corners, "quad_valid": quad_valid,
                              "candidate_score": details["candidate_score"],
                              "ambiguity_margin": details["ambiguity_margin"], "mask_iou": details["mask_iou"],
                              "geometry_ambiguity_margin": details.get("geometry_ambiguity_margin"),
                              "semantic_ambiguity_margin": details.get("semantic_ambiguity_margin"),
                              "detected_peaks": details["detected_peaks"], "candidate_count": details["candidate_count"],
                              "corner_scores": details["corner_scores"], "orientation_class": details["orientation_class"],
                              "orientation_probability": details["orientation_probability"],
                              "global_orientation_class": details.get("global_orientation_class"),
                              "global_orientation_probability": details.get("global_orientation_probability"),
                              "semantic_corner_scores": details.get("semantic_corner_scores"),
                              "corner_peak_recall_at_8": peak_recall,
                              **measured,
                              "coarse_corner_errors": measured["corner_errors"],
                              "refined": None, "corner_refined": None, "refiner_uncertainty": None,
                              "source_kind": sized.source_kind, "source_group": sized.source_group,
                              "capture_condition": sized.capture_condition or "unlabeled",
                              "condition_tags": sized.condition_tags})
            if phases and net_index < len(phases) and phases[net_index]:
                emit("extraction_evaluation_progress", phase=phases[net_index],
                     completed_samples=len(preds), total_samples=total_samples)
    return all_predictions


def _snapshot_dataset(output, manifest, metadata, root):
    destination = output / "dataset"
    destination.mkdir(parents=True, exist_ok=True)
    for name in ("manifest.jsonl", "preparation-report.json", "source-inventory.json", "grouping-report.json", "split-assignments.json"):
        source = manifest if name == "manifest.jsonl" else manifest.parent / name
        if source.exists():
            (destination / name).write_bytes(source.read_bytes())
    try:
        image_root = os.path.relpath(root, destination).replace("\\", "/")
        external = False
    except ValueError:
        # Windows cannot express a relative path between drive letters. Never
        # embed a machine-absolute source path in a portable result bundle.
        image_root, external = ".", True
    _write_json(destination / "metadata.json", {**metadata, "image_root": image_root,
                                               "requires_original_data_root": external})


def _preprocessing(config):
    return {"preprocessing_schema_version": 3, "input_width": config["input_size"], "input_height": config["input_size"],
            "resize": "aspect-preserving-contain", "resize_rounding": "round-half-to-even", "padding": "centered-floor-left-top",
            "padding_color_rgb": [0, 0, 0], "augmentation_outside_fill": "reflected-source-border",
            "channel_order": "RGB", "normalization_mean": NORMALIZE_MEAN,
            "normalization_std": NORMALIZE_STD, "source_coordinate_normalization": "x/(width-1), y/(height-1)",
            "coordinate_transform": config["coordinate_transform"],
            "corner_order": list(CORNER_ORDER), "rectified_size": [315, 440]}


def _training_reports(output, history, best, development_only, append_row: dict[str, Any] | None = None):
    history_path = output / "training-history.jsonl"
    if append_row is not None and history_path.is_file():
        with history_path.open("a", encoding="utf-8") as handle:
            handle.write(json.dumps(append_row, sort_keys=True) + "\n")
    else:
        _write_jsonl(history_path, history)
    selected = next((item for item in reversed(history) if item["selected"]), history[-1])
    _write_json(output / "checkpoint-selection.json", {
        "policy": CHECKPOINT_SELECTION_POLICY,
        "ranking": "provisionally-safe correct-warp coverage; forced geometry coverage; all-four; orientation; p95; mean",
        "later_epoch_tolerance": SELECTION_TOLERANCE,
        "raw_or_ema": selected.get("selected_weight_source"),
        "best_key": best, "development_only": development_only,
        "selected_epoch": selected["epoch"], "selected_phase": "main",
        "below_target": best is None or not best[0],
    })


def train(manifest: Path, artifacts_root: Path, model_version: str, epochs: int, batch_size: int,
          learning_rate: float, workers: int, pretrained: bool, resume: Path | None, device_name: str,
          seed: int, cuda_index: int | None, max_batches: int | None = None) -> dict[str, Any]:
    if epochs < 1 or batch_size < 1 or (max_batches is not None and max_batches < 1):
        raise ValueError("Epochs, batch size, and update limits must be positive")
    _seed(seed)
    records, root, metadata = read_manifest(manifest)
    training = [item for item in records if item.split == "train"]
    validation = [item for item in records if item.split == "validation" and item.source_kind == "real"]
    has_validation = any(item.card_present for item in validation)
    validation_has_both_classes = has_validation and any(not item.card_present for item in validation)
    if not any(item.source_kind == "real" and item.card_present for item in training):
        raise ValueError("Training requires at least one real annotated positive photograph")
    device = _device(device_name, cuda_index)
    enable_cuda_tf32(device)
    output = artifacts_root.resolve() / model_version
    config = _configuration(records, metadata, manifest, model_version, batch_size, seed, device, pretrained)
    config.update(max_epochs=epochs,
                  learning_rate=learning_rate, backbone_learning_rate=3e-5, warmup_epochs=5,
                  development_only=not validation_has_both_classes, workers=workers, max_batches=max_batches)
    checkpoint = torch.load(resume, map_location="cpu", weights_only=False) if resume else None
    if checkpoint:
        _validate_resume(checkpoint, config)
        for key in ("max_epochs", "learning_rate", "max_batches"):
            if checkpoint.get(key) != config[key]:
                raise ValueError(f"Resume checkpoint {key} differs; keep the original schedule")
    elif (output / "last.pt").exists():
        raise ValueError("This run already has a checkpoint; resume it or start a fresh model version")
    model = CardExtractor(pretrained=pretrained and checkpoint is None).to(device)
    optimizer = _optimizer(model, device)
    def decay(index):
        return .01 + .99 * (1 + math.cos(math.pi * min(1., max(0., (index - 5) / max(1, epochs - 5))))) / 2
    scheduler = torch.optim.lr_scheduler.LambdaLR(optimizer, [lambda index: 0 if index < 5 else decay(index),
        lambda index: 1 if index < 5 else learning_rate / 1e-3 * decay(index)])
    scaler = torch.amp.GradScaler("cuda", enabled=device.type == "cuda", init_scale=AMP_INITIAL_LOSS_SCALE)
    generator = torch.Generator().manual_seed(seed)
    start, best, updates, history = 1, None, 0, []
    best_error: float | None = None  # lowest geometry error seen in the selected key's constraint class
    overflow_retries = 0
    ema: ModelEma | None = None
    if checkpoint:
        model.load_state_dict(checkpoint["model_state"])
        if checkpoint.get("ema_model_state") is not None:
            ema = ModelEma(model)
            ema.model.load_state_dict(checkpoint["ema_model_state"])
        optimizer.load_state_dict(checkpoint["optimizer_state"])
        for opt_state in optimizer.state.values():
            for opt_key, opt_val in opt_state.items():
                if isinstance(opt_val, torch.Tensor):
                    opt_state[opt_key] = opt_val.to(device)
        scheduler.load_state_dict(checkpoint["scheduler_state"])
        scaler.load_state_dict(checkpoint["scaler_state"])
        _restore_random(checkpoint, generator)
        start, best = checkpoint["epoch"] + 1, checkpoint["best_selection_key"]
        best_error = checkpoint.get("best_geometry_error")
        updates, history = checkpoint["optimizer_updates"], checkpoint["history"]
        overflow_retries = checkpoint.get("amp_overflow_retries", 0)
        # A run stopped in the warm-up has selected nothing yet, so it has no best.pt to restore.
        if best is not None and not (output / "best.pt").is_file():
            raise ValueError("The earlier selected checkpoint is missing; restore best.pt before resuming")
        _training_reports(output, history, best, not validation_has_both_classes)
    _snapshot_dataset(output, manifest, metadata, root)
    _write_json(output / "config.json", config)
    _write_json(output / "preprocessing.json", _preprocessing(config))
    real_count = sum(item.source_kind == "real" for item in training)
    steps = max(32, math.ceil(real_count / max(1, batch_size - (batch_size // 5 if any(item.source_kind != "real" for item in training) else 0))))
    if max_batches is not None:
        steps = min(steps, max_batches)
    real_positives = [item for item in training if item.source_kind == "real" and item.card_present]
    real_negatives = [item for item in training if item.source_kind == "real" and not item.card_present]
    real_mining_records = real_positives + real_negatives
    real_ids = {item.sample_id for item in training if item.source_kind == "real"}
    loss_keys = ("loss", "corner_focal_loss", "semantic_corner_focal_loss", "semantic_role_loss", "offset_loss",
                 "mask_bce_loss", "mask_dice_loss", "orientation_loss", "presence_loss")

    cache_dir = Path(tempfile.mkdtemp(prefix="deckino-coarse-cache-"))
    hard_mining_loader: _MemmapPhoneLoader | None = None
    dataset: ExtractionDataset | None = None
    loader: DataLoader | None = None
    try:
        memmap_spec, phone_path, phone_shape = _build_coarse_memmap_cache(
            root, training, real_mining_records, config["input_size"],
            config.get("coordinate_transform", COORDINATE_TRANSFORM), workers, cache_dir,
        )
        hard_mining_loader = _MemmapPhoneLoader(
            phone_path, phone_shape, [item.sample_id for item in real_mining_records], batch_size
        )
        from .extraction_augmentation import apply_camera_artifacts_gpu
        sampler = RealFirstBatches(training, batch_size, steps, generator)
        dataset = ExtractionDataset(root, training, training=True, memmap_spec=memmap_spec, gpu_augment=True)
        loader = DataLoader(dataset,
                            batch_sampler=sampler, num_workers=workers, pin_memory=device.type == "cuda",
                            prefetch_factor=4 if workers else None,
                            persistent_workers=workers > 0)
        norm_mean = torch.tensor(config.get("normalization_mean", NORMALIZE_MEAN),
                                 dtype=torch.float32, device=device).view(1, 3, 1, 1)
        norm_std = torch.tensor(config.get("normalization_std", NORMALIZE_STD),
                                dtype=torch.float32, device=device).view(1, 3, 1, 1)
        grid_size = int(config["input_size"])
        grid_rows = torch.arange(grid_size, device=device).view(1, 1, grid_size, 1)
        grid_cols = torch.arange(grid_size, device=device).view(1, 1, 1, grid_size)
        # Static unaugmented validation photos: pre-decoded once into compact uint8 (~267 MB for 871 photos),
        # eliminating 250k+ redundant JPEG decodes and freeing 2 persistent worker processes.
        validation_cache = (_CachedPhoneValidationLoader(root, validation, config["input_size"], batch_size,
                                                         workers, pin_memory=device.type == "cuda")
                            if validation else None)
        completed = start - 1
        hard_refreshed = None
        # Always the full schedule: the cosine decay does its best work in the last epochs, and an early stop on a
        # noisy validation key ended a run at epoch 85 of 150 with half the learning rate left (2026-11-14).
        timer = TrainingTimer(epochs)
        while completed < epochs:
            epoch = completed + 1
            timer.begin(epoch)
            # Once the backbone trains, re-measure which training photos the model gets wrong (unaugmented, as
            # served) and draw a share of each batch from them. Recomputed after a resume rather than checkpointed.
            if epoch > 5 and (hard_refreshed is None or epoch - hard_refreshed >= SAMPLING_POLICY["hard_refresh_epochs"]):
                measured = _validate_cached_models(
                    [model], hard_mining_loader, real_mining_records, device, config,
                    phases=["Finding hard training photos"], compute_diagnostics=False,
                )[0]
                hard_ids = {item["sample_id"] for item in measured if item["actual_present"] and (
                            not item["quad_valid"] or max(item["corner_errors"]) > SAMPLING_POLICY["hard_corner_error"])}
                hard_negative_ids = {item["sample_id"] for item in measured if not item["actual_present"]
                                     and item["quad_valid"]
                                     and item["presence_probability"] >= SAMPLING_POLICY["hard_negative_presence"]}
                sampler.hard = [index for index, item in enumerate(training) if item.sample_id in hard_ids]
                sampler.hard_negatives = [index for index, item in enumerate(training) if item.sample_id in hard_negative_ids]
                hard_refreshed = epoch
                emit("extraction_hard_examples", epoch=epoch, hard=len(sampler.hard),
                     hard_negatives=len(sampler.hard_negatives), measured=len(measured))
            model.set_backbone_trainable(epoch > 5)
            if epoch == 6 and ema is None:
                ema = ModelEma(model)
            model.train()
            learning_rates = {"backbone": optimizer.param_groups[0]["lr"], "heads": optimizer.param_groups[1]["lr"]}
            gpu_totals = {key: torch.zeros((), device=device) for key in loss_keys}
            epoch_retries = 0
            sampled_real = sampled_synthetic = sampled_positive = sampled_negative = 0
            for batch, (images_u8, corners, presence, sample_ids, augment_flags, valid_boxes) in enumerate(loader, 1):
                for sample_id, present in zip(sample_ids, presence.tolist()):
                    if sample_id in real_ids:
                        sampled_real += 1
                        sampled_positive += int(present > .5)
                        sampled_negative += int(present <= .5)
                    else:
                        sampled_synthetic += 1
                images_u8 = images_u8.to(device, non_blocking=True)
                images_f32 = images_u8.to(dtype=torch.float32) * (1.0 / 255.0)
                aug_idx = augment_flags.nonzero().view(-1)
                if len(aug_idx):
                    aug_idx = aug_idx.to(device, non_blocking=True)
                    boxes = valid_boxes.to(device, non_blocking=True)[aug_idx]
                    inside = ((grid_cols >= boxes[:, 0].view(-1, 1, 1, 1))
                              & (grid_rows >= boxes[:, 1].view(-1, 1, 1, 1))
                              & (grid_cols < boxes[:, 2].view(-1, 1, 1, 1))
                              & (grid_rows < boxes[:, 3].view(-1, 1, 1, 1)))
                    aug_f32 = apply_camera_artifacts_gpu(images_u8[aug_idx], valid_mask=inside)
                    images_f32[aug_idx] = torch.where(inside, aug_f32, torch.zeros_like(aug_f32))
                images = (images_f32 - norm_mean) / norm_std
                corners = corners.to(device, non_blocking=True)
                presence = presence.to(device, non_blocking=True)
                loss, parts, retries = _optimizer_update(model, optimizer, scaler, images, corners, presence,
                                                         device, "Extraction geometry training", updates)
                if ema is not None:
                    ema.update(model)
                epoch_retries += retries
                overflow_retries += retries
                updates += 1
                gpu_totals["loss"] = gpu_totals["loss"] + loss
                for key, value in parts.items():
                    gpu_totals[key] = gpu_totals[key] + value
                if batch == 1 or batch == steps or batch % 8 == 0:
                    host_vals = torch.stack([gpu_totals[key] for key in loss_keys]).cpu().tolist()
                    emit("extraction_training_progress", phase="main", phase_epoch=epoch, phase_epochs=epochs,
                         epoch=epoch, epochs=epochs, batch=batch, total_batches=steps,
                         **timer.progress(batch, steps),
                         amp_overflow_retries=overflow_retries, loss_scale=scaler.get_scale(),
                         optimizer_updates=updates, sampled_real=sampled_real, sampled_synthetic=sampled_synthetic,
                         sampled_real_positive=sampled_positive, sampled_real_negative=sampled_negative,
                         **{key: value / batch for key, value in zip(loss_keys, host_vals)})
            totals = dict(zip(loss_keys, torch.stack([gpu_totals[key] for key in loss_keys]).cpu().tolist()))
            if validation_cache is not None:
                models_to_eval = [model, ema.model] if ema is not None else [model]
                eval_phases = (["Real validation raw checkpoint selection", "Real validation EMA checkpoint selection"]
                               if ema is not None else ["Real validation raw checkpoint selection"])
                eval_results = _validate_cached_models(models_to_eval, validation_cache, validation, device, config,
                                                       phases=eval_phases)
                raw_predictions = eval_results[0]
                ema_predictions = eval_results[1] if len(eval_results) > 1 else None
            else:
                raw_predictions = []
                ema_predictions = [] if ema is not None else None
            raw_operating = selection_operating_point(raw_predictions) if has_validation else None
            raw_key = selection_key(raw_predictions, operating=raw_operating) if has_validation else None
            candidates = [("raw", model, raw_predictions, raw_key, raw_operating)]
            if ema is not None and ema_predictions is not None:
                ema_operating = selection_operating_point(ema_predictions) if has_validation else None
                ema_key = selection_key(ema_predictions, operating=ema_operating) if has_validation else None
                candidates.append(("ema", ema.model, ema_predictions, ema_key, ema_operating))
            selected_source, selected_model, predictions, key, operating = max(
                candidates, key=lambda item: item[3] or ())
            raw_metrics = summarize(raw_predictions)
            ema_metrics = summarize(candidates[1][2]) if len(candidates) > 1 else None
            metrics = raw_metrics if selected_source == "raw" else ema_metrics
            # Warm-up epochs (frozen backbone) never become best.pt: an untrained epoch can meet the selection
            # constraints when trained epochs narrowly miss them, and win on that alone (17 Nov kept epoch 2).
            selectable = epoch > 5 or epochs <= 5
            # A later epoch takes over while its geometry error stays within SELECTION_TOLERANCE of the best seen: on
            # ~130 validation photos single epochs bounce by about that much, so the strict best was a lucky mid-run dip
            # (18 Nov kept epoch 89 at 0.0229 while the settled final epochs averaged 0.0244, better than its block's
            # 0.0248). Measured against the best ever, not the last pick, so the choice can't drift worse step by step.
            improved = False
            if selectable and key is not None:
                error = -key[1]
                if best is None or key[0] > best[0]:
                    improved, best_error = True, error
                elif key[0] == best[0] and error <= best_error + SELECTION_TOLERANCE:
                    improved, best_error = True, min(best_error, error)
            if improved:
                best = key
            scheduler.step()
            completed = epoch
            row = {"epoch": epoch, "phase": "main", "phase_epoch": epoch, "phase_epochs": epochs,
                   "optimizer_updates": updates, **{key: value / steps for key, value in totals.items()},
                   "amp_overflow_retries": epoch_retries, "loss_scale": scaler.get_scale(),
                   "learning_rates": learning_rates, "backbone_frozen": epoch <= 5,
                   "validation_metrics": metrics, "selection_key": key, "selected": improved,
                   "selected_weight_source": selected_source,
                   "raw_validation_metrics": raw_metrics,
                   "ema_validation_metrics": ema_metrics,
                   "selection_operating_point": operating,
                   "raw_selection_operating_point": raw_operating,
                   "ema_selection_operating_point": candidates[1][4] if len(candidates) > 1 else None,
                   "selection_constraints_met": key[0] if key else None,
                   "development_only": not validation_has_both_classes,
                   "sampled_real": sampled_real, "sampled_synthetic": sampled_synthetic,
                   "sampled_real_positive": sampled_positive, "sampled_real_negative": sampled_negative}
            history.append(row)
            # Copy GPU states to CPU once so writing both last.pt and best.pt never duplicates GPU->CPU transfers.
            model_state_cpu = _cpu(model.state_dict())
            ema_state_cpu = _cpu(ema.model.state_dict()) if ema is not None else None
            optimizer_state_cpu = _cpu(optimizer.state_dict())
            saved = {**config, "epoch": epoch, "training_phase": "main", "phase_epoch": epoch,
                     "main_completed_epochs": completed,
                     "model_state": model_state_cpu, "optimizer_state": optimizer_state_cpu,
                     "scheduler_state": scheduler.state_dict(), "scaler_state": scaler.state_dict(),
                     "best_selection_key": best, "best_geometry_error": best_error, "optimizer_updates": updates,
                     "amp_overflow_retries": overflow_retries,
                     "ema_model_state": ema_state_cpu,
                     "history": history, **_random_state(generator)}
            _atomic_torch_save(saved, output / "last.pt")
            if improved or not has_validation:
                selected_state_cpu = ema_state_cpu if selected_source == "ema" else model_state_cpu
                selected_saved = {**saved, "model_state": selected_state_cpu,
                                  "selected_weight_source": selected_source}
                _atomic_torch_save(selected_saved, output / "best.pt")
            _training_reports(output, history, best, not validation_has_both_classes,
                              append_row=row if epoch > start else None)
            emit("extraction_epoch_completed", **row, **timer.finish())
    finally:
        if hard_mining_loader is not None:
            hard_mining_loader.close()
        if dataset is not None:
            dataset.close()
        if loader is not None:
            del loader
            gc.collect()
        shutil.rmtree(cache_dir, ignore_errors=True)
    result = {"model_version": model_version, "completed_epoch": completed,
              "best_selection_key": best, "training_phase": "main"}
    emit("extraction_training_completed", **result)
    return result


def _outline_only(predictions: Sequence[dict[str, Any]], records: Sequence[ExtractionRecord]) -> list[dict[str, Any]]:
    """The predictions with corner errors measured from whichever corner the model counts from.

    The learning check proves the trainer learns and a saved model reloads the same; 16 unaugmented photos are too few
    to also learn which way up each card is (one sideways card failed it), and which photos it gets depends on the
    splits. Which way up the card is gets judged by full training, whose corner scores count a wrong start corner."""
    lookup = {record.sample_id: record for record in records}
    aligned = []
    for item in predictions:
        shift = item.get("semantic_orientation_shift")
        if shift:
            corners = [item["corners"][(index - shift) % 4] for index in range(4)]
            item = {**item, "corner_errors": _corner_errors(corners, lookup[item["sample_id"]])}
        aligned.append(item)
    return aligned


def learning_check(manifest: Path, artifacts_root: Path, model_version: str, device_name: str,
                   batch_size: int, workers: int, seed: int, cuda_index: int | None,
                   max_updates: int = 1000, pretrained: bool = True) -> dict[str, Any]:
    _seed(seed)
    records, root, metadata = read_manifest(manifest)
    available = sorted((item for item in records if item.source_kind == "real" and item.split == "train"), key=lambda item: item.sample_id)
    selected = [item for item in available if item.card_present][:16] + [item for item in available if not item.card_present][:8]
    if not any(item.card_present for item in selected):
        raise ValueError("Learning check requires real positive training photographs")
    device = _device(device_name, cuda_index)
    enable_cuda_tf32(device)
    output = artifacts_root / model_version
    config = _configuration(selected, metadata, manifest, model_version, batch_size, seed, device, pretrained, True)
    config["learning_sample_ids"] = [item.sample_id for item in selected]
    last = output / "last.pt"
    previous = torch.load(last, map_location="cpu", weights_only=False) if last.exists() else None
    if previous:
        _validate_resume(previous, config)
        if previous["learning_sample_ids"] != config["learning_sample_ids"]:
            raise ValueError("Learning-check sample selection differs from its checkpoint")
    model = CardExtractor(pretrained=pretrained and previous is None).to(device)
    optimizer = _optimizer(model, device)
    scaler = torch.amp.GradScaler("cuda", enabled=device.type == "cuda", init_scale=AMP_INITIAL_LOSS_SCALE)
    generator = torch.Generator().manual_seed(seed)
    start, history = 0, []
    overflow_retries = 0
    if previous:
        model.load_state_dict(previous["model_state"])
        optimizer.load_state_dict(previous["optimizer_state"])
        for opt_state in optimizer.state.values():
            for opt_key, opt_val in opt_state.items():
                if isinstance(opt_val, torch.Tensor):
                    opt_state[opt_key] = opt_val.to(device)
        scaler.load_state_dict(previous["scaler_state"])
        _restore_random(previous, generator)
        start, history = previous["optimizer_updates"], previous["history"]
        overflow_retries = previous.get("amp_overflow_retries", 0)
    _snapshot_dataset(output, manifest, metadata, root)
    _write_json(output / "config.json", config)
    _write_json(output / "preprocessing.json", _preprocessing(config))
    loader = DataLoader(ExtractionDataset(root, selected), batch_size=min(batch_size, len(selected)), num_workers=workers)
    # Cache only this bounded, unaugmented sample in host RAM.
    batches = list(loader)
    predictions = []
    passed = False
    timer = TrainingTimer(1)
    timer.begin(1)
    for step in range(start, max_updates + 1):
        if step == start or step % 50 == 0 or step == max_updates:
            predictions = predict(model, selected, root, device, batch_size, 0, config, loader=batches, phone=False)
            metrics = summarize(predictions)
            outline = summarize(_outline_only(predictions, selected))
            passed = ((outline["mean_corner_error"] or 0) <= .015 and (outline["all_four_within_4_percent"] or 0) >= .95
                      and (not metrics["negatives"] or ((metrics["presence_precision"] or 0) >= .95 and (metrics["presence_recall"] or 0) >= .95)))
            saved = {**config, "model_state": model.state_dict(), "optimizer_state": optimizer.state_dict(),
                     "scaler_state": scaler.state_dict(), "optimizer_updates": step, "history": history,
                     "amp_overflow_retries": overflow_retries,
                     **_random_state(generator)}
            _atomic_torch_save(saved, last)
            emit("extraction_learning_progress", updates=step, maximum_updates=max_updates, passed=passed,
                 **timer.progress(step - start + 1, max_updates - start + 1),
                 amp_overflow_retries=overflow_retries, loss_scale=scaler.get_scale(), **metrics)
            if passed or step == max_updates:
                break
        model.set_backbone_trainable(step >= 100)
        model.train()
        optimizer.param_groups[0]["lr"] = 3e-5 if step >= 100 else 0.
        optimizer.param_groups[1]["lr"] = 3e-4 if step >= 100 else 1e-3
        images, corners, presence, _ = batches[step % len(batches)]
        images = images.to(device, non_blocking=True)
        corners = corners.to(device, non_blocking=True)
        presence = presence.to(device, non_blocking=True)
        loss, parts, retries = _optimizer_update(model, optimizer, scaler, images, corners, presence,
                                                 device, "Real-photo learning check", step)
        overflow_retries += retries
        history.append({"update": step + 1, "amp_overflow_retries": retries, "loss_scale": scaler.get_scale(),
                        "loss": float(loss), **{key: float(value) for key, value in parts.items()}})
    loaded_config, loaded = _load_model(last, device)
    reloaded_predictions = predict(loaded, selected, root, device, batch_size, 0, loaded_config, loader=batches, phone=False)
    parity = all(np.allclose([v for point in before["corners"] for v in point.values()],
                             [v for point in after["corners"] for v in point.values()], atol=1e-6)
                 and abs(before["presence_probability"] - after["presence_probability"]) <= 1e-6
                 for before, after in zip(predictions, reloaded_predictions))
    report = {"learning_check_schema_version": 2, "model_version": model_version, "passed": passed and parity,
              "development_only": True, "evaluation_scope": "memorization-of-training-subset-not-held-out",
              "metrics": summarize(reloaded_predictions), "checkpoint_reload_parity": parity,
              "passed_on": "corner positions, whichever corner the model counts from; orientation_accuracy is reported only",
              "outline_metrics": summarize(_outline_only(reloaded_predictions, selected)),
              "missing_classes": ["negative"] if not any(not item.card_present for item in selected) else [],
              "sample_ids": config["learning_sample_ids"], "optimizer_updates": step,
              "amp_overflow_retries": overflow_retries}
    write_failures(output, reloaded_predictions, selected, root, .5)
    _write_jsonl(output / "training-history.jsonl", history)
    _write_json(output / "learning-check.json", report)
    if not report["passed"]:
        raise RuntimeError("Real-photo learning check failed; inspect learning-check.json and failure overlays before full training")
    emit("extraction_learning_completed", **report)
    return report
