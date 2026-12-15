"""Tests for set_identifier training improvements: balanced sampling, real-scan pairing, validation selection, calibration."""
from __future__ import annotations

import json
import sqlite3
import tempfile
import unittest
from pathlib import Path

import numpy as np
import torch
from PIL import Image

from deckino_training import set_identifier as si


class SetIdentifierImprovementTests(unittest.TestCase):
    def test_set_balanced_weights_and_weighted_sampler(self) -> None:
        faces = [
            si.PrintingFace("p-ths", 0, "art-1", "a.jpg", "ths", "1", "Card A"),
            si.PrintingFace("p-one", 0, "art-2", "b.jpg", "one", "1", "Card B"),
        ]
        photos = [
            si.SetPhoto(Path(f"ths_{i}.jpg"), ((0.1, 0.1), (0.9, 0.1), (0.9, 0.9), (0.1, 0.9)), "o1", "p-ths")
            for i in range(16)
        ] + [
            si.SetPhoto(Path("one_0.jpg"), ((0.1, 0.1), (0.9, 0.1), (0.9, 0.9), (0.1, 0.9)), "o2", "p-one")
        ]
        weights = si._set_balanced_weights(photos, faces)
        self.assertEqual(len(weights), 17)
        # Rare set photo gets 4x weight of the 16-photo set (1/sqrt(1) vs 1/sqrt(16) = 1.0 vs 0.25).
        self.assertAlmostEqual(weights[-1] / weights[0], 4.0, places=5)

        sampler = si._EndlessIndexBatches(len(photos), 4, weights=weights)
        np.random.seed(123)
        batches = [sampler.next_batch() for _ in range(50)]
        for batch in batches:
            self.assertEqual(len(batch), 4)
            self.assertEqual(len(set(batch)), 4)

    def test_gpu_real_photo_views_pairs_single_face_with_scan_and_falls_back(self) -> None:
        torch.manual_seed(7)
        frames = [
            torch.full((3, 480, 640), 120, dtype=torch.uint8),
            torch.full((3, 480, 640), 200, dtype=torch.uint8),
        ]
        scans = [
            torch.full((3, si.REFERENCE_SIZE[1], si.REFERENCE_SIZE[0]), 60, dtype=torch.uint8),
            None,  # simulates multi-face printing fallback
        ]
        corners = [
            ((0.1, 0.1), (0.9, 0.1), (0.9, 0.9), (0.1, 0.9)),
            ((0.15, 0.15), (0.85, 0.15), (0.85, 0.85), (0.15, 0.85)),
        ]
        views = si._gpu_real_photo_views(frames, corners, [0, 1], torch.device("cpu"), scan_frames_u8=scans)
        self.assertEqual(tuple(views.shape), (4, 3, si.CARD_SIZE[1], si.CARD_SIZE[0]))
        self.assertGreaterEqual(float(views.min()), 0.0)
        self.assertLessEqual(float(views.max()), 1.0)
        # Slot 2 is photo 0's paired scan (~60/255 = 0.235); slot 3 is photo 1's second real view (~200/255 = 0.784).
        self.assertLess(float(views[2].mean()), float(views[3].mean()))

    def test_fit_confidence_scale_calibrates_overconfident_logits(self) -> None:
        dummy_photo = si.SetPhoto(Path("x.jpg"), ((0.0, 0.0),) * 4, "o", "p0")
        # Below minimum threshold -> default CONFIDENCE_SCALE
        small = [(dummy_photo, [("p0", 0.9), ("p1", 0.8)])] * (si.MIN_VALIDATION_FOR_SELECTION - 1)
        self.assertEqual(si._fit_confidence_scale(small), si.CONFIDENCE_SCALE)

        # 75% right, 25% wrong with 0.15 margin -> scale=30 is heavily overconfident, calibrated scale should drop.
        noisy = [(dummy_photo, [("p0", 0.85), ("p1", 0.70)])] * 30 + [
            (dummy_photo, [("p1", 0.85), ("p0", 0.70)])
        ] * 10
        cal = si._fit_confidence_scale(noisy)
        self.assertGreaterEqual(cal, si.CALIBRATION_SCALE_RANGE[0])
        self.assertLess(cal, 20.0)

    def test_evaluate_and_shipped_model_persist_confidence_scale(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db = sqlite3.connect(root / "deckino.db")
            db.executescript("""
                CREATE TABLE cards (scryfall_id TEXT PRIMARY KEY, set_code TEXT, collector_number TEXT,
                                    name TEXT, is_paper INTEGER, layout TEXT);
                CREATE TABLE card_images (scryfall_id TEXT, face_index INTEGER, illustration_id TEXT,
                                          status TEXT, file_path TEXT);
                CREATE TABLE printing_images (scryfall_id TEXT, face_index INTEGER, illustration_id TEXT,
                                              status TEXT, file_path TEXT);
            """)
            for art_i in range(2):
                for p_i in range(2):
                    sid = f"p-{art_i}-{p_i}"
                    rel = f"printing-images/s{p_i}/{sid}.jpg"
                    img_path = root / rel
                    img_path.parent.mkdir(parents=True, exist_ok=True)
                    Image.new("RGB", (64, 90), (40 + art_i * 60, 50 + p_i * 90, 120)).save(img_path, "JPEG")
                    db.execute("INSERT INTO cards VALUES (?, ?, ?, ?, 1, 'normal')",
                               (sid, f"s{p_i}", str(p_i), f"Card {art_i}"))
                    table = "card_images" if p_i == 0 else "printing_images"
                    db.execute(f"INSERT INTO {table} VALUES (?, 0, ?, 'downloaded', ?)",
                               (sid, f"art-{art_i}", rel))
            db.commit()
            db.close()

            camera_dir = root / "training" / "camera"
            (camera_dir / "benchmark").mkdir(parents=True, exist_ok=True)
            bench_db = sqlite3.connect(camera_dir / "benchmark-sync.db")
            bench_db.execute("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT)")
            bench_db.execute("INSERT INTO meta VALUES ('last_successful_sync_utc', '2026-12-15T00:00:00Z')")
            bench_db.commit()
            bench_db.close()

            artifacts = root / "training" / "artifacts"
            si.train_set(root, artifacts, "set-cal-test", epochs=1, batch_size=8, learning_rate=3e-4,
                         workers=0, device_name="cpu", cuda_device_index=None, seed=7, resume=None)
            ckpt = artifacts / "set-cal-test" / "best.pt"
            report = si.evaluate_set(root, ckpt, artifacts / "set-cal-test" / "set-evaluation.json",
                                     device_name="cpu", cuda_device_index=None, batch_size=8, workers=0)
            self.assertEqual(report["confidence_scale"], si.CONFIDENCE_SCALE)
            si.export_set(ckpt)

            meta_path = artifacts / "set-cal-test" / "printing-embeddings.json"
            meta = json.loads(meta_path.read_text(encoding="utf-8"))
            self.assertEqual(meta["confidence_scale"], si.CONFIDENCE_SCALE)

            # Verify ShippedSetModel reads custom confidence_scale from printing-embeddings.json.
            meta["confidence_scale"] = 18.5
            meta_path.write_text(json.dumps(meta), encoding="utf-8")
            shipped = si.ShippedSetModel(root / "training", "set-cal-test")
            self.assertEqual(shipped.confidence_scale, 18.5)

            # Verify backwards compatibility when confidence_scale is absent.
            del meta["confidence_scale"]
            meta_path.write_text(json.dumps(meta), encoding="utf-8")
            shipped_legacy = si.ShippedSetModel(root / "training", "set-cal-test")
            self.assertEqual(shipped_legacy.confidence_scale, si.CONFIDENCE_SCALE)

    def test_validation_evaluator_selects_best_checkpoint(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db = sqlite3.connect(root / "deckino.db")
            db.executescript("""
                CREATE TABLE cards (scryfall_id TEXT PRIMARY KEY, set_code TEXT, collector_number TEXT,
                                    name TEXT, is_paper INTEGER, layout TEXT);
                CREATE TABLE card_images (scryfall_id TEXT, face_index INTEGER, illustration_id TEXT,
                                          status TEXT, file_path TEXT);
                CREATE TABLE printing_images (scryfall_id TEXT, face_index INTEGER, illustration_id TEXT,
                                              status TEXT, file_path TEXT);
            """)
            for art_i in range(2):
                for p_i in range(2):
                    sid = f"p-{art_i}-{p_i}"
                    rel = f"printing-images/s{p_i}/{sid}.jpg"
                    img_path = root / rel
                    img_path.parent.mkdir(parents=True, exist_ok=True)
                    Image.new("RGB", (64, 90), (40 + art_i * 60, 50 + p_i * 90, 120)).save(img_path, "JPEG")
                    db.execute("INSERT INTO cards VALUES (?, ?, ?, ?, 1, 'normal')",
                               (sid, f"s{p_i}", str(p_i), f"Card {art_i}"))
                    table = "card_images" if p_i == 0 else "printing_images"
                    db.execute(f"INSERT INTO {table} VALUES (?, 0, ?, 'downloaded', ?)",
                               (sid, f"art-{art_i}", rel))
            db.commit()
            db.close()

            camera_dir = root / "training" / "camera"
            (camera_dir / "benchmark").mkdir(parents=True, exist_ok=True)
            bench_db = sqlite3.connect(camera_dir / "benchmark-sync.db")
            bench_db.execute("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT)")
            bench_db.execute("INSERT INTO meta VALUES ('last_successful_sync_utc', '2026-12-15T00:00:00Z')")
            bench_db.commit()
            bench_db.close()

            imp_dir = camera_dir / "imports" / "valtest"
            imp_dir.mkdir(parents=True, exist_ok=True)
            # Create enough photos that at least 2 hash into the 15% validation split.
            for idx in range(25):
                fname = f"vphoto_{idx}.jpg"
                Image.new("RGB", (640, 480), (40 + (idx % 2) * 60, 50 + (idx % 2) * 90, 120)).save(imp_dir / fname, "JPEG")
                (imp_dir / f"vphoto_{idx}._identity.json").write_text(json.dumps({
                    "Status": "confirmed", "OracleId": f"ora-{idx % 2}", "PrintingId": f"p-{idx % 2}-{idx % 2}",
                    "PrintingReviewedUtc": "2026-12-15T00:00:00Z", "ImageFile": fname,
                }), encoding="utf-8")
                (imp_dir / f"vphoto_{idx}._annotations.json").write_text(json.dumps({
                    "CardPresent": True,
                    "TopLeft": {"X": 0.15, "Y": 0.15}, "TopRight": {"X": 0.85, "Y": 0.15},
                    "BottomRight": {"X": 0.85, "Y": 0.85}, "BottomLeft": {"X": 0.15, "Y": 0.85},
                }), encoding="utf-8")

            orig_min = si.MIN_VALIDATION_FOR_SELECTION
            try:
                si.MIN_VALIDATION_FOR_SELECTION = 2
                artifacts = root / "training" / "artifacts"
                si.train_set(root, artifacts, "set-val-test", epochs=1, batch_size=8, learning_rate=3e-4,
                             workers=0, device_name="cpu", cuda_device_index=None, seed=11, resume=None)
                cfg = json.loads((artifacts / "set-val-test" / "configuration.json").read_text(encoding="utf-8"))
                self.assertEqual(cfg["selection_metric"], "real_validation")
                self.assertGreaterEqual(cfg["validation_photos"], 2)
                ckpt = torch.load(artifacts / "set-val-test" / "best.pt", map_location="cpu", weights_only=False)
                self.assertTrue(np.isfinite(ckpt["best_val_score"]))
            finally:
                si.MIN_VALIDATION_FOR_SELECTION = orig_min


if __name__ == "__main__":
    unittest.main()
