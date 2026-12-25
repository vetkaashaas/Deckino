"""Camera retrieval, separate calibration and training-only negative mining for camera-real-v2."""
from __future__ import annotations

import random
import sqlite3
from contextlib import closing
from dataclasses import replace
from pathlib import Path

import numpy as np
import torch
from torch.utils.data import DataLoader, Dataset

from .artwork import ArtworkRecord, PrototypeViewsDataset, STRICT_PRECISION, _thresholds
from .artwork_mobile import (APP_MARGIN_THRESHOLD, APP_SCORE_THRESHOLD, RECOGNIZER_TOP_K,
                             _oracle_table, decide_top_k, phone_recognition_crop)
from .artwork_real_photos import (PHONE_FRAME_CACHE_DIR, RealPhoto, _cached_phone_frame,
                                  load_real_photos)
from .model import NORMALIZE_MEAN, NORMALIZE_STD
from .set_splits import SetPhoto, split_photos


def camera_split(root: Path, prototypes: list[ArtworkRecord]):
    catalogue = {record.artwork_id: record.oracle_ids for record in prototypes}
    eligible = {}
    for photo in load_real_photos(root):
        if any(photo.oracle_id in catalogue.get(key, ()) for key in photo.artwork_ids):
            eligible[photo.image_path] = photo
    split = split_photos(root, [SetPhoto(p.image_path, p.corners, p.oracle_id, p.printing_id)
                                for p in eligible.values()], [])
    training = [eligible[p.image_path] for p in split.training]
    if not training or not split.validation or not split.calibration:
        raise ValueError("camera-real-v2 needs separate training, validation and calibration identities. "
                         "Check the camera dataset and catalogue sync.")
    return split, training


def plan_batches(scans: list, photos: list, scan_count: int, photo_count: int,
                 scan_pairs: int, real_pairs: int, negatives: dict[int, int], seed: int) -> None:
    """Couple the two loaders in the main process, preserving a complete catalogue pass."""
    rng = random.Random(seed)
    remaining = rng.sample(range(scan_count), scan_count)
    scans.clear()
    photos.clear()
    pool = []
    while remaining:
        if len(pool) < real_pairs:
            pool = rng.sample(range(photo_count), photo_count)
        real = pool[-real_pairs:]
        del pool[-real_pairs:]
        hard = list(dict.fromkeys(negatives[i] for i in real if i in negatives))
        batch = hard[:min(4, scan_pairs // 2)]
        take = min(scan_pairs - len(batch), len(remaining))
        batch.extend(remaining[-take:])
        del remaining[-take:]
        scans.append(batch)
        photos.append(real)


def token_variants(root: Path, prototypes: list[ArtworkRecord]) -> list[ArtworkRecord]:
    """Add reference views only. A variant cannot introduce a new card or training class."""
    by_art = {p.illustration_id: p for p in prototypes if p.illustration_id and len(p.oracle_ids) == 1}
    variants = []
    with closing(sqlite3.connect((root / "deckino.db").resolve().as_uri() + "?mode=ro", uri=True)) as db:
        if not db.execute("SELECT 1 FROM sqlite_master WHERE name='printing_images'").fetchone():
            return []
        for path, illustration, oracle, printing, face in db.execute("""
            SELECT i.file_path, i.illustration_id, c.oracle_id, c.scryfall_id, i.face_index
            FROM printing_images i JOIN cards c ON c.scryfall_id = i.scryfall_id
            WHERE c.is_paper = 1 AND c.layout IN ('token','double_faced_token')
              AND i.status = 'downloaded' AND i.file_path IS NOT NULL
            ORDER BY i.file_path
        """):
            base = by_art.get(illustration)
            if (base and base.oracle_ids[0] == oracle and base.printing_id != printing
                    and (root / path).is_file()):
                variants.append(replace(base, printing_id=printing, face_index=face, image_path=path,
                                        input_kind="card"))
    return variants


class _PhoneCrops(Dataset):
    def __init__(self, root, photos):
        self.photos = photos
        self.cache = root / "training" / "camera" / PHONE_FRAME_CACHE_DIR

    def __len__(self):
        return len(self.photos)

    def __getitem__(self, index):
        photo = self.photos[index]
        frame = _cached_phone_frame(photo.image_path, self.cache)
        corners = [{"x": x, "y": y} for x, y in photo.corners]
        return torch.from_numpy(phone_recognition_crop(frame, corners))


@torch.inference_mode()
def embed(model, dataset, device, batch_size, workers):
    mean = torch.tensor(NORMALIZE_MEAN, device=device).view(1, 3, 1, 1)
    std = torch.tensor(NORMALIZE_STD, device=device).view(1, 3, 1, 1)
    result = []
    for inputs in DataLoader(dataset, batch_size=batch_size, num_workers=min(workers, 2),
                             pin_memory=device.type == "cuda"):
        images = inputs.to(device, non_blocking=True)
        if images.dtype == torch.uint8:
            images = images.float() / 255.
        result.append(model((images - mean) / std).float())
    return torch.cat(result)


def camera_metrics(queries, photos, references, labels):
    oracles, table = _oracle_table(labels)
    scores, gaps, correct, top5 = [], [], [], []
    floor = {"score_threshold": APP_SCORE_THRESHOLD, "margin_threshold": APP_MARGIN_THRESHOLD}
    for batch in queries.split(64):
        values, ids = (batch @ references.T).topk(min(RECOGNIZER_TOP_K, len(labels)))
        for values_row, ids_row in zip(values.cpu().numpy(), ids.cpu().numpy(), strict=True):
            photo = photos[len(scores)]
            decision = decide_top_k(values_row, ids_row, oracles, table, floor, len(labels))
            scores.append(-np.inf if decision["rejection_reason"] == "ambiguous_artwork" else decision["score"])
            gaps.append(np.inf if decision["margin"] is None else decision["margin"])
            correct.append(decision["candidate_oracle_id"] == photo.oracle_id)
            top5.append(any(c["oracle_id"] == photo.oracle_id for c in decision["candidates"]))
    # Never lower the app floor on evidence from positive crops alone.
    fitted = _thresholds(np.asarray(scores), np.asarray(gaps), np.asarray(correct),
                         minimum_score=APP_SCORE_THRESHOLD)
    return {**fitted, "samples": len(photos), "top1": float(np.mean(correct)), "top5": float(np.mean(top5))}


@torch.inference_mode()
def validation_run(model, root, prototypes, training: list[RealPhoto], validation,
                   device, batch_size, workers):
    model.eval()
    # One reference per class during training. The final evaluation uses the exported multi-view bank.
    references = embed(model, PrototypeViewsDataset(root, prototypes), device, batch_size, workers)
    queries = embed(model, _PhoneCrops(root, validation + training), device, batch_size, workers)
    labels = [{**vars(p), "ambiguous": len(p.oracle_ids) > 1} for p in prototypes]
    metrics = camera_metrics(queries[:len(validation)], validation, references, labels)
    negatives = {}
    for start in range(0, len(training), batch_size):
        batch = queries[len(validation) + start:len(validation) + start + batch_size]
        indices = (batch @ references.T).topk(min(16, len(prototypes))).indices.tolist()
        for i, row in enumerate(indices, start):
            photo = training[i]
            for index in row:
                candidate = prototypes[index]
                if (photo.oracle_id not in candidate.oracle_ids and candidate.artwork_id not in photo.artwork_ids
                        and len(candidate.oracle_ids) == 1):
                    negatives[i] = index
                    break
    safe = metrics["calibration_precision"] >= STRICT_PRECISION
    key = (safe, 0. if safe else metrics["calibration_precision"], metrics["top5"],
           metrics["calibration_coverage"], metrics["top1"])
    return key, metrics, negatives


@torch.inference_mode()
def calibrate(model, root, prototypes, fingerprint, vectors, labels, device, batch_size, workers):
    split, _ = camera_split(root, prototypes)
    if split.fingerprint != fingerprint:
        raise ValueError("Camera split changed since training. Restore the original snapshot before calibration.")
    references = torch.as_tensor(vectors, device=device).half().float()
    queries = embed(model, _PhoneCrops(root, split.calibration), device, batch_size, workers)
    return camera_metrics(queries, split.calibration, references, labels)
