"""Read-only set training report and the per-run record used by Model Sync."""
from __future__ import annotations

import hashlib
import json
import re
import sqlite3
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path
from typing import TYPE_CHECKING, Any, Sequence

from .set_splits import PhotoSplit, SetPhoto

if TYPE_CHECKING:
    from .set_identifier import PrintingFace

SNAPSHOT = "set-dataset.json"


def _photo_key(root: Path, photo: SetPhoto) -> str:
    # Dataset Sync preserves relative paths. Do not put PC paths or camera filenames in the model ZIP.
    relative = photo.image_path.relative_to(root / "training" / "camera").as_posix()
    return hashlib.sha256(relative.encode()).hexdigest()


def _inventory(root: Path, split: PhotoSplit, labelled: Sequence[SetPhoto],
               faces: Sequence[PrintingFace]) -> dict:
    codes = {face.printing_id: face.set_code.lower() for face in faces}
    reviewed = {}
    for photo in labelled:
        label = json.dumps([photo.oracle_id, photo.printing_id, photo.corners], separators=(",", ":"))
        reviewed[_photo_key(root, photo)] = hashlib.sha256(label.encode()).hexdigest()
    training = {_photo_key(root, p): [p.printing_id, codes[p.printing_id]] for p in split.training}
    return {"reviewed": reviewed, "training": training, "split_fingerprint": split.fingerprint}


def save_snapshot(output: Path, root: Path, config: dict, split: PhotoSplit, labelled: Sequence[SetPhoto],
                  faces: Sequence[PrintingFace], *, resuming: bool) -> None:
    path = output / SNAPSHOT
    if resuming and path.exists():
        return  # The trainer verified the split against the checkpoint. Keep the original review inventory.
    payload = dict(schema=1, model_version=config["model_version"], **_inventory(root, split, labelled, faces))
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(payload, sort_keys=True, separators=(",", ":")), encoding="utf-8")
    temporary.replace(path)


def _reviewed_since(photo: SetPhoto, started: datetime) -> bool:
    try:
        stamp = datetime.fromisoformat(photo.reviewed_utc.replace("Z", "+00:00"))
        return stamp.tzinfo is not None and stamp > started
    except (ValueError, AttributeError):
        return False


def _changes(root: Path, version: str | None, split: PhotoSplit, labelled: list[SetPhoto],
             faces: list[PrintingFace]) -> dict:
    if not version:
        return {"mode": "first", "added": len(split.training)}
    if not re.fullmatch(r"set-run-\d{8}T\d{6}Z(?:-[0-9a-f]{32})?", version):
        raise ValueError("Unrecognized set run date")
    started = datetime.strptime(version.split("-")[2], "%Y%m%dT%H%M%SZ").replace(tzinfo=timezone.utc)
    folder = root / "training" / "artifacts" / version
    config = json.loads((folder / "configuration.json").read_text(encoding="utf-8-sig"))
    if config.get("model_version") != version:
        raise ValueError("The set run configuration belongs to a different model")
    info = dict(version=version, date=started.strftime("%d %b %Y"), recipe=config.get("recipe", "baseline"),
                previous=config.get("real_photos"))
    path = folder / SNAPSHOT
    if not path.is_file():
        if config.get("dataset_snapshot"):
            raise ValueError("The dataset snapshot is missing. Pull the model again.")
        info["reviewed_since"] = sum(_reviewed_since(p, started) for p in labelled)
        if config.get("split_fingerprint") == split.fingerprint:
            return dict(info, mode="unchanged", added=0, new_sets=0, new_printings=0, corrected=0, removed=0)
        return dict(info, mode="estimate", added=sum(_reviewed_since(p, started) for p in split.training))

    old = json.loads(path.read_text(encoding="utf-8"))
    if (old.get("schema") != 1 or old.get("model_version") != version
            or old.get("split_fingerprint") != config.get("split_fingerprint")
            or len(old.get("training", {})) != config.get("real_photos")
            or not old["training"].keys() <= old["reviewed"].keys()):
        raise ValueError("The dataset snapshot does not match the set run. Pull the model again.")
    now = _inventory(root, split, labelled, faces)
    past, current = old["training"], now["training"]
    added = current.keys() - old["reviewed"].keys()
    removed = past.keys() - now["reviewed"].keys()
    corrected = sum(old["reviewed"][key] != now["reviewed"][key] for key in current.keys() & past.keys())
    return dict(info, mode="snapshot", added=len(added), removed=len(removed), corrected=corrected,
                reviewed_since=len(now["reviewed"].keys() - old["reviewed"].keys()),
                entered=len(current.keys() - past.keys() - added), left=len(past.keys() - current.keys() - removed),
                new_printings=len({p for p, _ in current.values()} - {p for p, _ in past.values()}),
                new_sets=len({s for _, s in current.values()} - {s for _, s in past.values()}))


def dashboard(data_root: Path, version: str | None) -> dict[str, Any]:
    from .set_identifier import _camera_split, load_printing_faces

    root = data_root.resolve()
    faces, missing = load_printing_faces(root)
    if not faces:
        raise ValueError("No shared printing images found. Sync the Scryfall catalogue and printing images first.")
    # Use the full catalogue for difficulty, even when a reference has not downloaded yet.
    arts = defaultdict(set)
    groups = defaultdict(set)
    codes = {}
    promos = set()
    with sqlite3.connect((root / "deckino.db").as_uri() + "?mode=ro", uri=True) as db:
        names = {code.lower(): name for code, name in db.execute("SELECT code, name FROM sets")}
        for pid, art, code, number in db.execute("""
                WITH images AS (
                    SELECT scryfall_id, illustration_id FROM cards
                    UNION SELECT scryfall_id, illustration_id FROM card_images
                    UNION SELECT scryfall_id, illustration_id FROM printing_images)
                SELECT c.scryfall_id, i.illustration_id, c.set_code, c.collector_number
                FROM cards c JOIN images i ON i.scryfall_id = c.scryfall_id
                WHERE c.is_paper = 1 AND c.layout IS NOT 'art_series' AND i.illustration_id IS NOT NULL"""):
            pid, code = pid.lower(), code.lower()
            arts[pid].add(art)
            groups[art].add(pid)
            codes[pid] = code
            if (code == "plst" or re.search(r"\b(promos?|prerelease)\b", names.get(code, ""), re.I)
                    or re.fullmatch(r"\d+[ps]", number, re.I)):
                promos.add(pid)

    shared = {pid for members in groups.values() if len(members) > 1 for pid in members}
    review = Counter()
    split, benchmark, labelled = _camera_split(root, faces, review=review, shared=shared)
    eligible = split.training
    # Classify each photo once. Multi-face printings may be linked to several illustrations.
    difficulty = Counter()
    multi_cards = set()
    for photo in labelled:
        pid = photo.printing_id
        options = {other for art in arts[pid] for other in groups[art]}
        count = len({codes[other] for other in options})
        if count > 1:
            multi_cards.add(photo.oracle_id)
        if not options:
            difficulty["unknown"] += 1
        elif len(options) == 1:
            difficulty["single"] += 1
        elif count == 1:
            difficulty["same"] += 1
        elif count < 5:
            difficulty["few"] += 1
        elif count < 10:
            difficulty["many"] += 1
        else:
            difficulty["ten"] += 1
    printing_counts = Counter(p.printing_id for p in eligible)
    by_set = defaultdict(Counter)
    for pid in shared:
        row = by_set[codes[pid]]
        row["available"] += 1
        row["photos"] += printing_counts[pid]
        row["represented"] += int(pid in printing_counts)
    coverage = [dict(code=code.upper(), name=names.get(code, code.upper()), **counts)
                for code, counts in by_set.items()]
    coverage.sort(key=lambda row: (row["photos"], -row["available"], row["name"]))
    try:
        changes = _changes(root, version, split, labelled, faces)
    except (OSError, ValueError, TypeError, KeyError, AttributeError) as error:
        changes = {"mode": "unavailable", "error": str(error)}
    return dict(changes=changes, training=len(eligible), labelled=len(labelled), validation=len(split.validation),
                calibration=len(split.calibration), benchmark=len(benchmark), excluded=split.excluded,
                pending=review["pending"], proxy=review["proxy"], unreadable=review["unreadable"],
                missing=sum(missing.values()), cards=len({p.oracle_id for p in eligible}),
                sets=sum(row["photos"] > 0 for row in coverage), printings=len(printing_counts),
                artworks=len({art for pid in printing_counts for art in arts[pid]}),
                multi_cards=len(multi_cards),
                promos=sum(p.printing_id in promos for p in labelled), difficulty=difficulty, coverage=coverage)
