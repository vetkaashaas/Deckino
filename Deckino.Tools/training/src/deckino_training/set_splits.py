"""Disjoint real-camera groups for set identification. Catalogue scans remain references."""
from __future__ import annotations

import hashlib
import json
import math
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from pathlib import Path
from typing import Iterator, Sequence

import numpy as np

from .artwork_benchmark import benchmark_oracles
from .extraction import _perceptual_hash
from .set_holdout import FINAL_FINGERPRINT, FINAL_ORACLES, FINAL_PHOTOS

VALIDATION_SHARE = 0.15


@dataclass(frozen=True)
class SetPhoto:
    image_path: Path
    corners: tuple[tuple[float, float], ...]
    oracle_id: str
    printing_id: str
    reviewed_utc: str = field(default="", compare=False)


@dataclass(frozen=True)
class PhotoSplit:
    training: list[SetPhoto]
    validation: list[SetPhoto]
    excluded: int
    fingerprint: str
    calibration: list[SetPhoto]


def _digest(rows: list[tuple]) -> str:
    return hashlib.sha256(json.dumps(sorted(rows), separators=(",", ":")).encode()).hexdigest()


def verify_final(photos: Sequence[SetPhoto]) -> None:
    fingerprint = _digest([(p.oracle_id, p.printing_id, hashlib.sha256(p.image_path.read_bytes()).hexdigest(),
                            p.corners) for p in photos])
    if fingerprint != FINAL_FINGERPRINT:
        raise ValueError("Final benchmark differs from the frozen photos, corners or labels. Check the dataset sync.")


def benchmark_cohort(photos: Sequence[SetPhoto], *, final: bool = False) -> list[SetPhoto]:
    """A changed identity cannot move a frozen photo into routine evaluation."""
    selected = []
    for photo in photos:
        if photo.oracle_id in FINAL_ORACLES and not final:
            continue
        digest = hashlib.sha256(photo.image_path.read_bytes()).hexdigest()
        if (digest in FINAL_PHOTOS) == final:
            selected.append(photo)
    if final:
        verify_final(selected)
    return selected


def _related_frames(paths: list[Path]) -> Iterator[tuple[int, int]]:
    """Use the extractor's conservative full-frame match, including across conflicting identity labels."""
    with ThreadPoolExecutor(max_workers=6) as pool:
        features = list(pool.map(_perceptual_hash, paths))
    # With at most four differing bits, at least one of five disjoint bands must match.
    bands: dict[tuple[int, int], list[int]] = defaultdict(list)
    for i, (bits, rgb, structure) in enumerate(features):
        candidates: set[int] = set()
        for offset in range(0, 64, 13):
            bucket = bands[offset, (bits >> offset) & 8191]
            candidates.update(bucket)
            bucket.append(i)
        for j in candidates:
            other, colour, shape = features[j]
            if ((bits ^ other).bit_count() <= 4 and math.dist(rgb, colour) <= 35
                    and float(np.abs(structure - shape).mean()) <= 1):
                yield i, j


def split_photos(data_root: Path, photos: Sequence[SetPhoto], benchmark: Sequence[SetPhoto]) -> PhotoSplit:
    """Split whole connected components. Any contact with the benchmark excludes the entire group."""
    blocked = benchmark_oracles(data_root) | FINAL_ORACLES
    camera = data_root / "training" / "camera"
    labelled = [*photos, *benchmark]
    paths = [photo.image_path for photo in labelled]
    # Include benchmark frames even if their identity or printing is still unknown.
    known = set(paths)
    paths.extend(path for path in (camera / "benchmark").rglob("*")
                 if path.suffix.lower() in {".jpg", ".jpeg", ".png", ".webp"} and path not in known)
    parent = list(range(len(paths)))

    def find(i: int) -> int:
        while parent[i] != i:
            parent[i] = parent[parent[i]]
            i = parent[i]
        return i

    def merge(i: int, j: int) -> None:
        a, b = find(i), find(j)
        parent[max(a, b)] = min(a, b)

    by_card: dict[str, int] = {}
    by_printing: dict[str, int] = {}
    for i, photo in enumerate(labelled):
        merge(i, by_card.setdefault(photo.oracle_id, i))
        merge(i, by_printing.setdefault(photo.printing_id, i))
    for i, j in _related_frames(paths):
        merge(i, j)

    excluded = {find(i) for i in range(len(photos), len(paths))}
    excluded.update(find(i) for oid, i in by_card.items() if oid in blocked)
    # Lexicographically first identity makes the split independent of enumeration, sessions and file names.
    representative = {}
    for oid in sorted(by_card):
        representative.setdefault(find(by_card[oid]), oid)
    training, validation, calibration, records = [], [], [], []
    for i, photo in enumerate(photos):
        group = find(i)
        if group in excluded:
            continue
        key = "oracle:" + representative[group]
        val = int(hashlib.sha256(key.encode()).hexdigest()[:15], 16) % 1000 < VALIDATION_SHARE * 1000
        # Keep the original training boundary. Reserve half the validation components for temperature fitting.
        calibrate = val and hashlib.sha256(("calibration:" + key).encode()).digest()[0] < 128
        (calibration if calibrate else validation if val else training).append(photo)
        records.append((photo.image_path.relative_to(camera).as_posix(), photo.oracle_id, photo.printing_id,
                        photo.corners, val))
    return PhotoSplit(training, validation, len(photos) - len(records), _digest(records), calibration)
