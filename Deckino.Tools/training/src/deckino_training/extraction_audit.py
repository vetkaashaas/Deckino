"""Rank corner annotations for review against the edge-intersection convention.

Labels saved before the convention was written down may sit on the rounded
corner arc, on a sleeve edge, or on the printed frame. This audit runs the
extractor plus corner refiner over every annotated positive photograph and
ranks labels by how far they disagree with the refined corners. It never edits
a sidecar: a person reviews the listed photos in the Corner Annotator (where
"Snap to card edges" applies the same refiner) and saves the corrections.
"""
from __future__ import annotations

import json
import math
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

import numpy as np
import torch
from PIL import Image, ImageDraw
from torch.utils.data import DataLoader
from torchvision.transforms import functional as TF

from .events import emit
from .extraction import (CORNER_ORDER, LEGACY_COORDINATE_TRANSFORM, NORMALIZE_MEAN, NORMALIZE_STD,
                         ExtractionDataset, _device, _load_model, _quad_valid, _write_json, read_manifest,
                         unletterbox)
from .extraction_network import corner_anchor_policy_for_config, decode_geometry, offset_range_for_config
from .extraction_refiner import (DEFAULT_PASSES, _diagonal, _pixels, corner_crops_from_roi_exact,
                                 load_refiner, serve_refinement)
from .model import enable_cuda_tf32

# Disagreement above this fraction of the card diagonal is listed for review.
REVIEW_THRESHOLD = .012
PREVIEW_LIMIT = 60


def _sidecar_convention(image_path: Path) -> str | None:
    sidecar = image_path.with_name(f"{image_path.stem}._annotations.json")
    try:
        return json.loads(sidecar.read_text(encoding="utf-8")).get("CornerConvention")
    except (OSError, json.JSONDecodeError):
        return None


def _preview(image: Image.Image, label: list[dict[str, float]], refined: list[dict[str, float]],
             destination: Path) -> None:
    """Side-by-side zoomed crops of each corner: red label, cyan refined."""
    width, height = image.width - 1, image.height - 1
    label_px = np.array([[p["x"] * width, p["y"] * height] for p in label])
    refined_px = np.array([[p["x"] * width, p["y"] * height] for p in refined])
    diagonal = float(np.linalg.norm(label_px[0] - label_px[2]))
    half = max(12, int(diagonal * .05))
    tiles = []
    for index in range(4):
        cx, cy = label_px[index].round().astype(int)
        tile = image.crop((cx - half, cy - half, cx + half, cy + half)).resize((200, 200), Image.Resampling.BICUBIC)
        draw, scale = ImageDraw.Draw(tile), 200 / (2 * half)
        for points, colour in ((label_px, (255, 90, 90)), (refined_px, (0, 220, 255))):
            x, y = (points[index] - (cx - half, cy - half)) * scale
            draw.ellipse((x - 5, y - 5, x + 5, y + 5), outline=colour, width=2)
        draw.text((4, 4), CORNER_ORDER[index], fill="white", stroke_width=1, stroke_fill="black")
        tiles.append(tile)
    sheet = Image.new("RGB", (800, 200))
    for index, tile in enumerate(tiles):
        sheet.paste(tile, (index * 200, 0))
    sheet.save(destination, quality=90)


def audit_labels(manifest: Path, checkpoint_path: Path, refiner_path: Path, output: Path,
                 device_name: str, cuda_index: int | None, threshold: float = REVIEW_THRESHOLD) -> dict[str, Any]:
    records, root, _ = read_manifest(manifest)
    positives = [record for record in records if record.source_kind == "real" and record.card_present]
    device = _device(device_name, cuda_index)
    enable_cuda_tf32(device)
    config, model = _load_model(checkpoint_path, device)
    refiner_config, refiner = load_refiner(refiner_path, device)
    trained = set(config.get("training_image_hashes") or []) | set(refiner_config.get("training_image_hashes") or [])
    coordinate_transform = config.get("coordinate_transform", LEGACY_COORDINATE_TRANSFORM)
    anchor_policy = corner_anchor_policy_for_config(config)
    offset_range = offset_range_for_config(config)
    dataset = ExtractionDataset(root, positives, input_size=config["input_size"],
                                mean=config.get("normalization_mean", NORMALIZE_MEAN),
                                std=config.get("normalization_std", NORMALIZE_STD),
                                coordinate_transform=coordinate_transform)
    previews = output / "previews"
    previews.mkdir(parents=True, exist_ok=True)

    # 1. Batched coarse inference over all positive photos (batch_size=64 instead of 1).
    num_workers = min(8, os.cpu_count() or 1) if len(positives) >= 32 else 0
    loader = DataLoader(dataset, batch_size=64, num_workers=num_workers, pin_memory=device.type == "cuda")
    coarse_by_index: list[list[dict[str, float]]] = []
    model.eval()
    with torch.inference_mode():
        offset = 0
        for images, _, _, _ in loader:
            outputs = model.forward_geometry(images.to(device, non_blocking=True))
            predicted, _ = decode_geometry(outputs, anchor_policy, offset_range)
            for row_i, vals in enumerate(predicted.tolist()):
                rec = positives[offset + row_i]
                coarse_by_index.append(unletterbox(vals, rec.image_width, rec.image_height,
                                                   config["input_size"], coordinate_transform))
            offset += images.shape[0]

    # 2. Multi-threaded factor-aligned ROI cropping + batched CornerRefiner (32 photos = 128 crops/forward).
    rows: list[dict[str, Any] | None] = [None] * len(positives)
    valid_indices: list[int] = []
    conventions: list[str | None] = [None] * len(positives)

    def _read_conv(idx: int) -> tuple[int, str | None]:
        return idx, _sidecar_convention(root / positives[idx].image_path)

    if len(positives) > 8:
        with ThreadPoolExecutor(max_workers=min(8, os.cpu_count() or 1)) as pool:
            for idx, conv in pool.map(_read_conv, range(len(positives))):
                conventions[idx] = conv
    else:
        for idx in range(len(positives)):
            conventions[idx] = _sidecar_convention(root / positives[idx].image_path)

    for idx, record in enumerate(positives):
        row_base: dict[str, Any] = {
            "sample_id": record.sample_id, "image_path": record.image_path,
            "split": record.split, "source_group": record.source_group,
            "seen_in_training": record.image_sha256 in trained,
            "corner_convention": conventions[idx],
        }
        if not _quad_valid(coarse_by_index[idx]):
            rows[idx] = {**row_base, "status": "model_geometry_invalid", "max_disagreement": None}
        else:
            rows[idx] = row_base
            valid_indices.append(idx)

    norm_mean = torch.tensor(NORMALIZE_MEAN, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    norm_std = torch.tensor(NORMALIZE_STD, dtype=torch.float32, device=device).view(1, 3, 1, 1)
    refiner.eval()
    completed = len(positives) - len(valid_indices)
    pool_workers = min(8, os.cpu_count() or 1)
    with torch.inference_mode(), ThreadPoolExecutor(max_workers=pool_workers) as pool:
        for start in range(0, len(valid_indices), 32):
            chunk = valid_indices[start : start + 32]

            def _load_rgb(rec_idx: int) -> Image.Image:
                with Image.open(root / positives[rec_idx].image_path) as source:
                    return source.copy() if source.mode == "RGB" else source.convert("RGB")

            chunk_images = list(pool.map(_load_rgb, chunk)) if len(chunk) > 2 else [_load_rgb(i) for i in chunk]
            coarses_px = [_pixels(coarse_by_index[idx], img.width, img.height)
                          for idx, img in zip(chunk, chunk_images)]
            diagonals = [_diagonal(c) for c in coarses_px]
            points_list = [c.copy() for c in coarses_px]
            uncertainties: list[list[float | None]] = [[None] * 4 for _ in chunk]

            for _ in range(max(1, DEFAULT_PASSES)):
                def _make_crops(item: tuple[Image.Image, np.ndarray, float]):
                    img, pts, diag = item
                    crops, frames, factor = corner_crops_from_roi_exact(img, pts, diag)
                    crop_u8 = torch.stack([TF.pil_to_tensor(c) for c in crops])
                    return crop_u8, frames, factor

                work_items = list(zip(chunk_images, points_list, diagonals))
                crop_results = list(pool.map(_make_crops, work_items)) if len(work_items) > 2 else [_make_crops(w) for w in work_items]
                crops_u8 = torch.cat([res[0] for res in crop_results], dim=0).to(device, non_blocking=True)
                crops_f32 = (crops_u8.to(dtype=torch.float32) * (1.0 / 255.0) - norm_mean) / norm_std
                out = refiner(crops_f32)
                pred_all = out["points"].reshape(len(chunk), 4, 2).cpu().double().numpy()
                scales_all = out["log_scale"].exp().reshape(len(chunk), 4).cpu().double().numpy()
                for local_i, (_, frames, factor) in enumerate(crop_results):
                    scale_val = 1.0 / factor
                    refined_work = []
                    for corner_i, ((origin, matrix), point) in enumerate(zip(frames, pred_all[local_i])):
                        refined_work.append(origin + matrix @ point)
                        uncertainties[local_i][corner_i] = float(
                            scales_all[local_i, corner_i] * np.linalg.norm(matrix @ np.array([1., 0.]))
                            / (scale_val * diagonals[local_i])
                        )
                    points_list[local_i] = (np.array(refined_work) + 0.5) * factor - 0.5

            for local_i, (rec_idx, img) in enumerate(zip(chunk, chunk_images)):
                record = positives[rec_idx]
                refined = serve_refinement(
                    points_list[local_i], coarses_px[local_i], diagonals[local_i],
                    uncertainties[local_i], coarse_by_index[rec_idx], img.width, img.height,
                )
                width, height = record.image_width - 1, record.image_height - 1
                label = [(p["x"] * width, p["y"] * height) for p in record.corners]
                served = [(p["x"] * width, p["y"] * height) for p in refined["corners"]]
                diagonal = max(1., math.dist(label[0], label[2]))
                disagreement = [math.dist(a, b) / diagonal for a, b in zip(served, label)]
                center = np.mean(label, axis=0)
                # Positive radial: the model places the corner outside the label (label on the arc or frame).
                radial = [float(np.dot(np.subtract(a, b), np.subtract(b, center)) / (np.linalg.norm(np.subtract(b, center)) * diagonal))
                          for a, b in zip(served, label)]
                rows[rec_idx].update(
                    status="compared", refined=refined["refined"], corner_disagreement=disagreement,
                    corner_radial_offset=radial, max_disagreement=max(disagreement),
                    refined_corners=refined["corners"], label_corners=record.corners,
                )
            completed += len(chunk)
            emit("extraction_label_audit_progress", completed=completed, total=len(positives))

    final_rows = [row for row in rows if row is not None]
    compared = [row for row in final_rows if row["max_disagreement"] is not None]
    compared.sort(key=lambda row: -row["max_disagreement"])
    flagged = [row for row in compared if row["max_disagreement"] >= threshold]
    for rank, row in enumerate(flagged[:PREVIEW_LIMIT]):
        name = f"{rank:03d}-{row['sample_id'][:12]}.jpg"
        with Image.open(root / row["image_path"]) as source:
            _preview(source if source.mode == "RGB" else source.convert("RGB"),
                     row["label_corners"], row["refined_corners"], previews / name)
        row["preview"] = f"previews/{name}"
    radial = [value for row in compared for value in row["corner_radial_offset"]]
    report = {"audit_schema_version": 1, "convention": "edge-intersection-v1",
              "model_version": config.get("model_version"), "review_threshold": threshold,
              "positives": len(positives), "compared": len(compared), "flagged": len(flagged),
              "unrecorded_convention": sum(row["corner_convention"] is None for row in final_rows),
              "median_disagreement": float(np.median([row["max_disagreement"] for row in compared])) if compared else None,
              # A consistent positive median means labels systematically sit inside the edge intersection.
              "median_radial_offset": float(np.median(radial)) if radial else None,
              "note": "Disagreement on photos seen in training understates label error; the model partly memorized those labels.",
              "review_queue": [{key: row.get(key) for key in (
                  "image_path", "split", "seen_in_training", "corner_convention", "max_disagreement",
                  "corner_disagreement", "corner_radial_offset", "preview")} for row in flagged],
              "invalid": [row for row in final_rows if row["max_disagreement"] is None]}
    _write_json(output / "label-audit.json", report)
    emit("extraction_label_audit_completed", **{key: report[key] for key in (
        "positives", "compared", "flagged", "unrecorded_convention", "median_disagreement", "median_radial_offset")})
    return report
