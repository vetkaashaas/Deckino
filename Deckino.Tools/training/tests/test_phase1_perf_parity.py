from __future__ import annotations

import math
import random
import sqlite3
import tempfile
import unittest
from pathlib import Path

import numpy as np
import torch
from PIL import Image
from torch.nn import functional as F

from deckino_training.artwork import STRICT_COVERAGE, STRICT_PRECISION, _thresholds
from deckino_training.extraction_evaluation import selection_operating_point, summarize
from deckino_training.extraction_network import _orientation_targets, geometry_loss, readable_orientation_class
from deckino_training.extraction_phone import TorchRefinerSession
from deckino_training.extraction_refiner import CornerRefiner
from deckino_training.extraction_training import _optimizer_update
from deckino_training.model import ArcMarginProduct
from deckino_training.set_identifier import evaluate_set, train_set


class Phase1PerfParityTests(unittest.TestCase):
    def test_arcface_sparse_gather_scatter_matches_dense_forward_and_backward(self) -> None:
        torch.manual_seed(123)
        head = ArcMarginProduct(embedding_dim=32, class_count=512, scale=30.0, margin=0.35)
        emb1 = F.normalize(torch.randn(16, 32), dim=1).requires_grad_(True)
        emb2 = emb1.detach().clone().requires_grad_(True)
        w_ref = head.weight.detach().clone().requires_grad_(True)
        labels = torch.randint(0, 512, (16,))

        # Optimized sparse path
        logits_fast = head(emb1, labels)
        loss_fast = F.cross_entropy(logits_fast, labels)
        loss_fast.backward()

        # Original dense one-hot reference
        cosine = F.linear(F.normalize(emb2), F.normalize(w_ref)).clamp(-1 + 1e-7, 1 - 1e-7)
        sine = torch.sqrt((1.0 - cosine.square()).clamp_min(1e-7))
        phi = cosine * math.cos(0.35) - sine * math.sin(0.35)
        threshold = math.cos(math.pi - 0.35)
        phi = torch.where(cosine > threshold, phi, cosine - math.sin(math.pi - 0.35) * 0.35)
        one_hot = labels.unsqueeze(1).eq(torch.arange(512)).to(dtype=cosine.dtype)
        logits_ref = (one_hot * phi + (1.0 - one_hot) * cosine) * 30.0
        loss_ref = F.cross_entropy(logits_ref, labels)
        loss_ref.backward()

        self.assertLess(float((logits_fast - logits_ref).abs().max()), 1e-5)
        self.assertLess(float((emb1.grad - emb2.grad).abs().max()), 1e-5)
        self.assertLess(float((head.weight.grad - w_ref.grad).abs().max()), 1e-5)

    def test_selection_operating_point_matches_bruteforce_exactly(self) -> None:
        def bruteforce(predictions):
            scores = sorted({float(item["presence_probability"]) for item in predictions})
            thresholds = sorted({0., .5, 1., *scores, *((l + r) / 2 for l, r in zip(scores, scores[1:]))})
            candidates = []
            for threshold in thresholds:
                metrics = summarize(predictions, threshold, 0.)
                neg_acc = metrics["negative_acceptance_rate"]
                eligible = (metrics["positives"] > 0 and (metrics["presence_recall"] or 0.) >= .9
                            and (metrics["negatives"] == 0 or neg_acc is not None
                                 and neg_acc * metrics["negatives"] <= max(2, .03 * metrics["negatives"]) + 1e-9))
                key = ((1 if eligible else 0), metrics["correct_warp_coverage"] or 0.,
                       metrics["accepted_warp_coverage"] or 0., -(neg_acc or 0.),
                       metrics["presence_recall"] or 0., threshold)
                candidates.append((key, threshold, metrics, eligible))
            _, threshold, metrics, eligible = max(candidates, key=lambda item: item[0])
            return {"presence_threshold": threshold, "constraints_met": eligible, "metrics": metrics}

        rng = random.Random(2026)
        for scenario in ("mixed", "all_pos", "all_neg", "ties"):
            preds = []
            for i in range(60):
                pos = True if scenario == "all_pos" else (False if scenario == "all_neg" else i < 45)
                prob = rng.choice([0.0, 0.5, 0.9, 1.0]) if scenario == "ties" else (
                    rng.uniform(0.7, 1.0) if pos else rng.uniform(0.0, 0.98)
                )
                preds.append({
                    "actual_present": pos,
                    "presence_probability": prob,
                    "quad_valid": rng.random() < 0.92,
                    "ambiguity_margin": rng.uniform(-0.1, 5.0),
                    "corner_errors": [rng.uniform(0.001, 0.05) for _ in range(4)] if pos else [],
                    "warp_error": rng.uniform(0.002, 0.05) if pos else None,
                    "mask_iou": 0.85 if pos else None,
                    "corner_peak_hits": 4 if pos else 0,
                    "orientation_correct": True if pos else None,
                })
            fast = selection_operating_point(preds)
            ref = bruteforce(preds)
            self.assertEqual(fast["presence_threshold"], ref["presence_threshold"], msg=scenario)
            self.assertEqual(fast["constraints_met"], ref["constraints_met"], msg=scenario)
            self.assertEqual(fast["metrics"], ref["metrics"], msg=scenario)

    def test_vectorized_orientation_targets_match_numpy_reference(self) -> None:
        rng = np.random.default_rng(77)
        quads = []
        for _ in range(150):
            cx, cy = rng.uniform(0.25, 0.75, size=2)
            angle = rng.uniform(-math.pi, math.pi)
            rx, ry = rng.uniform(0.08, 0.22, size=2)
            base = np.array([[-rx, -ry], [rx, -ry], [rx, ry], [-rx, ry]])
            rot = np.array([[math.cos(angle), -math.sin(angle)], [math.sin(angle), math.cos(angle)]])
            q = np.clip(base @ rot.T + [cx, cy], 0.0, 1.0)
            quads.append(q)
        # Add axis-aligned tie cases
        quads.append(np.array([[0.2, 0.2], [0.8, 0.2], [0.8, 0.8], [0.2, 0.8]]))
        quads.append(np.array([[0.8, 0.8], [0.2, 0.8], [0.2, 0.2], [0.8, 0.2]]))
        arr = np.stack(quads)
        fast = _orientation_targets(torch.from_numpy(arr.astype(np.float32))).tolist()
        ref = [readable_orientation_class(q.astype(np.float32)) for q in arr]
        self.assertEqual(fast, ref)

    def test_geometry_loss_handles_all_positive_and_all_negative_batches(self) -> None:
        outputs = {
            "corner_logits": torch.randn(4, 1, 16, 16, requires_grad=True),
            "semantic_corner_logits": torch.randn(4, 4, 16, 16, requires_grad=True),
            "offsets": torch.randn(4, 2, 16, 16, requires_grad=True),
            "mask_logits": torch.randn(4, 1, 16, 16, requires_grad=True),
            "orientation_logits": torch.randn(4, 4, requires_grad=True),
            "presence_logits": torch.randn(4, requires_grad=True),
        }
        corners = torch.tensor([[0.2, 0.2, 0.8, 0.2, 0.8, 0.8, 0.2, 0.8]] * 4)
        for presence in (torch.zeros(4), torch.ones(4), torch.tensor([1., 0., 1., 0.])):
            total, parts = geometry_loss(outputs, corners, presence)
            self.assertTrue(torch.isfinite(total))
            for val in parts.values():
                self.assertTrue(torch.isfinite(val))

    def test_artwork_thresholds_2d_cumsum_matches_bruteforce(self) -> None:
        def bruteforce(scores, margins, correct):
            best = None
            for st in np.linspace(-0.2, 0.95, 116):
                for mt in np.linspace(0.0, 0.30, 61):
                    acc = (scores >= st) & (margins >= mt)
                    cov = float(acc.mean())
                    prec = float(correct[acc].mean()) if acc.any() else 0.0
                    if prec >= STRICT_PRECISION and cov >= STRICT_COVERAGE:
                        cand = (cov, prec, float(st), float(mt))
                        if best is None or cand[:2] > best[:2]:
                            best = cand
            if best is None:
                cands = []
                for st in np.linspace(-0.2, 0.95, 116):
                    for mt in np.linspace(0.0, 0.30, 61):
                        acc = (scores >= st) & (margins >= mt)
                        prec = float(correct[acc].mean()) if acc.any() else 0.0
                        cands.append((prec, float(acc.mean()), float(st), float(mt)))
                prec, cov, st, mt = max(cands)
            else:
                cov, prec, st, mt = best
            return st, mt, prec, cov

        rng = np.random.default_rng(99)
        for high_acc in (True, False):
            scores = rng.uniform(0.3, 0.99, size=400) if high_acc else rng.uniform(-0.1, 0.8, size=400)
            margins = rng.uniform(0.05, 0.35, size=400) if high_acc else rng.uniform(0.0, 0.25, size=400)
            correct = (rng.random(400) < 0.998) if high_acc else (rng.random(400) < 0.6)
            fast = _thresholds(scores, margins, correct)
            st, mt, prec, cov = bruteforce(scores, margins, correct)
            self.assertAlmostEqual(fast["score_threshold"], st, places=12)
            self.assertAlmostEqual(fast["margin_threshold"], mt, places=12)
            self.assertAlmostEqual(fast["calibration_precision"], prec, places=12)
            self.assertAlmostEqual(fast["calibration_coverage"], cov, places=12)

    def test_refiner_run_batch_matches_single_run(self) -> None:
        torch.manual_seed(7)
        refiner = CornerRefiner(pretrained=False).eval()
        session = TorchRefinerSession(refiner, torch.device("cpu"))
        rng = np.random.default_rng(11)
        frames = [rng.integers(0, 256, size=(3, 160, 120), dtype=np.uint8) for _ in range(3)]
        affines = rng.uniform(-0.5, 0.5, size=(3, 4, 2, 3)).astype(np.float32)

        single_pts, single_ls = [], []
        for frame, affine in zip(frames, affines):
            p, ls = session.run(["points", "log_scale"], {"frame": frame[None], "crop_affine": affine})
            single_pts.append(p)
            single_ls.append(ls)
        frames_centered = torch.from_numpy(np.stack(frames)).float() - session.fill
        batch_pts, batch_ls = session.run_batch(frames_centered, affines)
        self.assertLess(float(np.abs(batch_pts - np.stack(single_pts)).max()), 1e-4)
        self.assertLess(float(np.abs(batch_ls - np.stack(single_ls)).max()), 1e-4)

    def test_set_identifier_train_and_evaluate_end_to_end(self) -> None:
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
            # 3 artworks × 3 printings = 9 faces
            for art_i in range(3):
                for p_i in range(3):
                    sid = f"p-{art_i}-{p_i}"
                    rel = f"printing-images/s{p_i}/{sid}.jpg"
                    img_path = root / rel
                    img_path.parent.mkdir(parents=True, exist_ok=True)
                    colour = ((art_i * 70 + p_i * 25) % 255, (p_i * 80 + 30) % 255, (art_i * 60 + 50) % 255)
                    Image.new("RGB", (64, 90), colour).save(img_path, "JPEG")
                    db.execute("INSERT INTO cards VALUES (?, ?, ?, ?, 1, 'normal')",
                               (sid, f"s{p_i}", str(p_i + 1), f"Card {art_i}"))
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

            artifacts = root / "artifacts"
            train_set(root, artifacts, "set-test", epochs=1, batch_size=8, learning_rate=3e-4,
                      workers=0, device_name="cpu", cuda_device_index=None, seed=42, resume=None)
            self.assertTrue((artifacts / "set-test" / "best.pt").is_file())
            self.assertTrue((artifacts / "set-test" / "last.pt").is_file())
            report = evaluate_set(root, artifacts / "set-test" / "best.pt",
                                  artifacts / "set-test" / "set-evaluation.json",
                                  device_name="cpu", cuda_device_index=None, batch_size=8, workers=0)
            self.assertEqual(report["printings"], 9)
            self.assertEqual(report["synthetic"]["count"], 9)
            self.assertIsNotNone(report["synthetic"]["top1"])

    def test_optimizer_update_reports_exact_nan_param_without_corrupting_other_grads(self) -> None:
        class TinyNet(torch.nn.Module):
            def __init__(self) -> None:
                super().__init__()
                self.good_layer = torch.nn.Linear(4, 4)
                self.bad_layer = torch.nn.Linear(4, 4)

            def forward_geometry(self, images: torch.Tensor) -> dict[str, torch.Tensor]:
                batch = images.shape[0]
                g = self.good_layer(images[:, 0, 0, :4]).sum() * 0.0
                b = self.bad_layer(images[:, 0, 0, :4]).sum() * 0.0
                return {
                    "corner_logits": torch.zeros(batch, 1, 8, 8) + g,
                    "semantic_corner_logits": torch.zeros(batch, 4, 8, 8) + b,
                    "offsets": torch.zeros(batch, 2, 8, 8),
                    "mask_logits": torch.zeros(batch, 1, 8, 8),
                    "orientation_logits": torch.zeros(batch, 4),
                    "presence_logits": torch.zeros(batch),
                }

        net = TinyNet()
        # Inject NaN strictly on bad_layer.weight via a backward hook
        net.bad_layer.weight.register_hook(lambda grad: torch.full_like(grad, float("nan")))
        opt = torch.optim.AdamW(net.parameters(), lr=1e-3)
        scaler = torch.amp.GradScaler("cuda", enabled=False)
        images = torch.zeros(2, 3, 8, 8)
        corners = torch.tensor([[0.2, 0.2, 0.8, 0.2, 0.8, 0.8, 0.2, 0.8]] * 2)
        presence = torch.tensor([1.0, 0.0])
        with self.assertRaises(RuntimeError) as ctx:
            _optimizer_update(net, opt, scaler, images, corners, presence, torch.device("cpu"), "Test", 0)
        msg = str(ctx.exception)
        self.assertIn("bad_layer.weight", msg)
        self.assertNotIn("good_layer.weight", msg)


if __name__ == "__main__":
    unittest.main()
