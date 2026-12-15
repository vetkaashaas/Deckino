from __future__ import annotations

import json
import math
import sqlite3
import tempfile
import unittest
from pathlib import Path

import numpy as np
import torch
from PIL import Image
from torch.nn import functional as F
from torchvision.transforms import functional as TF

from deckino_training import camera_augmentation as ca
from deckino_training import extraction_phone as ep
from deckino_training import set_identifier as si
from deckino_training.artwork_mobile import (
    _fixture_frame,
    fast_phone_recognition_crops_u8,
    phone_recognition_crop,
)
from deckino_training.artwork_real_photos import _cached_phone_frame
from deckino_training.extraction_augmentation import apply_camera_artifacts_gpu
from deckino_training.extraction_network import CORNER_ANCHOR_POLICY, _screen_clockwise_indices
from deckino_training.extraction_refiner import (
    WorkingImage,
    _diagonal,
    corner_crops,
    corner_crops_from_roi_exact,
)


class Phase2PerfParityTests(unittest.TestCase):
    def test_camera_degradation_separable_disk_and_dct_match_reference(self) -> None:
        torch.manual_seed(42)
        img = torch.rand(6, 3, 64, 64)

        for sigma_max, k_size in ((2.0, 13), (1.8, 13), (1.6, 11), (0.8, 7)):
            sigma = torch.linspace(0.3, sigma_max, 6).view(-1, 1, 1, 1)
            ref = ca._convolve(img, ca._gaussian_kernels(sigma, 13))
            fast = ca._convolve_separable_gaussian(img, sigma, k_size)
            self.assertLess(float((ref - fast).abs().max()), 1e-5)

        radius = torch.linspace(1.0, 3.5, 6).view(-1, 1, 1, 1)
        ref_disk = ca._convolve(img, ca._disk_kernels(radius, 13))
        fast_disk = ca._convolve(img, ca._disk_kernels(radius, 7))
        self.assertLess(float((ref_disk - fast_disk).abs().max()), 1e-5)

        for height, width in ((64, 64), (32, 48), (35, 51)):
            planes = torch.randn(4, 2, height, width) * 60.0
            tables = torch.randint(4, 90, (4, 64)).float()
            padded = F.pad(planes, (0, -width % 8, 0, -height % 8), mode="replicate")
            rows, cols = padded.shape[-2] // 8, padded.shape[-1] // 8
            blocks = padded.view(4, 2, rows, 8, cols, 8).transpose(3, 4)
            steps = torch.arange(8, dtype=planes.dtype)
            dct = torch.cos((2 * steps[None, :] + 1) * steps[:, None] * math.pi / 16) * 0.5
            dct[0] /= math.sqrt(2)
            t6 = tables.view(4, 1, 1, 1, 8, 8)
            coeffs = (dct @ blocks @ dct.T / t6).round() * t6
            ref_q = (dct.T @ coeffs @ dct).transpose(3, 4).reshape(4, 2, rows * 8, cols * 8)[..., :height, :width]
            fast_q = ca._quantize_blocks(planes, tables)
            self.assertLess(float((ref_q - fast_q).abs().max()), 1e-4)

    def test_gpu_adjust_hue_matches_torchvision(self) -> None:
        torch.manual_seed(9)
        img = torch.rand(4, 3, 48, 48)
        for dh in (-0.25, -0.03, 0.0, 0.02, 0.15):
            ref = torch.stack([TF.adjust_hue(img[i], dh) for i in range(4)])
            fast = ca._gpu_adjust_hue(img, torch.full((4, 1, 1), dh))
            self.assertLess(float((ref - fast).abs().max()), 1e-5)

    def test_decode_phone_geometry_fast_quad_and_bounded_iou_match_reference(self) -> None:
        rng = np.random.default_rng(2026)
        size = 80
        grid_x, grid_y = np.meshgrid(np.arange(size) / (size - 1), np.arange(size) / (size - 1))
        coords = ep._coords_1d(size)
        checked = 0
        for _ in range(300):
            pts = rng.uniform(0.05, 0.95, size=(4, 2))
            group = tuple((float(p[0]), float(p[1]), 0.9, 10, 10) for p in pts)
            fast = ep._order_and_validate_quad_fast(group, CORNER_ANCHOR_POLICY)
            order_ref = _screen_clockwise_indices(pts, CORNER_ANCHOR_POLICY).tolist()
            pts_ref = pts[order_ref]
            valid_ref = ep._valid_ordered_quad(pts_ref)
            self.assertEqual(fast is not None, valid_ref)
            if fast is not None:
                order_f, pts_f, is_pos = fast
                self.assertEqual(order_f, order_ref)
                mask = rng.random((size, size)) > 0.35
                iou_ref = ep._mask_iou(pts_ref, mask, grid_x, grid_y)
                iou_fast = ep._mask_iou_bounded(pts_f, mask, int(mask.sum()), coords, size, is_pos)
                self.assertAlmostEqual(iou_fast, iou_ref, places=12)
                checked += 1
        self.assertGreater(checked, 100)

    def test_refiner_factor_aligned_roi_crops_are_bit_exact_and_gpu_artifacts_finite(self) -> None:
        rng = np.random.default_rng(17)
        for width, height, scale in ((640, 480, 0.5), (1023, 1365, 0.8), (2401, 3203, 0.8)):
            img = Image.fromarray(rng.integers(0, 256, size=(height, width, 3), dtype=np.uint8))
            coarse = np.array(
                [[width * 0.2, height * 0.18], [width * 0.78, height * 0.21],
                 [width * 0.81, height * 0.82], [width * 0.19, height * 0.79]],
                dtype=np.float64,
            )
            diag = _diagonal(coarse) * scale
            ref_crops, _ = corner_crops(WorkingImage(img, diag), coarse, diag)
            fast_crops, _, factor = corner_crops_from_roi_exact(img, coarse, diag)
            self.assertEqual(factor, WorkingImage(img, diag).factor)
            for idx in range(4):
                diff = int(np.abs(np.asarray(ref_crops[idx], dtype=np.int16)
                                  - np.asarray(fast_crops[idx], dtype=np.int16)).max())
                self.assertEqual(diff, 0)

        crops_u8 = torch.randint(0, 256, (16, 3, 128, 128), dtype=torch.uint8)
        aug = apply_camera_artifacts_gpu(crops_u8)
        self.assertEqual(aug.shape, crops_u8.shape)
        self.assertTrue(torch.isfinite(aug).all())
        self.assertGreaterEqual(float(aug.min()), 0.0)
        self.assertLessEqual(float(aug.max()), 1.0)

    def test_fast_phone_recognition_crop_and_cached_phone_frame_parity(self) -> None:
        frame = _fixture_frame(7)
        corners = [{"x": 0.15, "y": 0.12}, {"x": 0.82, "y": 0.16},
                   {"x": 0.86, "y": 0.88}, {"x": 0.11, "y": 0.84}]
        ref = phone_recognition_crop(frame, corners)
        fast_u8 = fast_phone_recognition_crops_u8(frame, [corners])[0]
        self.assertEqual(fast_u8.dtype, torch.uint8)
        self.assertLess(float(np.abs(ref - fast_u8.float().numpy() / 255.0).max()), 1.0 / 255.0)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src_path = root / "photo.png"
            Image.fromarray(frame).save(src_path, "PNG")
            cache_root = root / "cache"
            verified: set[Path] = set()
            f1 = _cached_phone_frame(src_path, cache_root, verified)
            f2 = _cached_phone_frame(src_path, cache_root, verified)
            self.assertTrue(np.array_equal(f1, f2))
            self.assertEqual(len(verified), 1)

    def test_set_gpu_warp_parity_unicode_decode_and_real_photos_training(self) -> None:
        w, h = si.REFERENCE_SIZE
        yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
        arr = np.stack([(xx / w * 255), (yy / h * 255), ((xx + yy) / (w + h) * 255)], axis=-1).clip(0, 255).astype(np.uint8)
        pil_img = Image.fromarray(arr)
        corners_px = [(12.0, 15.0), (w - 18.0, 9.0), (w - 10.0, h - 20.0), (14.0, h - 12.0)]
        pil_warped = np.asarray(si._warp(pil_img, corners_px, fill=(100, 150, 200)), dtype=np.float32) / 255.0

        c_norm = torch.tensor([[(2 * x / (w - 1) - 1.0, 2 * y / (h - 1) - 1.0) for x, y in corners_px]], dtype=torch.float32)
        grids = si._batched_homography_grids(c_norm, torch.device("cpu"))
        src = torch.from_numpy(arr).permute(2, 0, 1).unsqueeze(0).float() / 255.0
        bg = torch.tensor([100, 150, 200], dtype=torch.float32).view(1, 3, 1, 1) / 255.0
        gpu_warped = (F.grid_sample(src - bg, grids, mode="bilinear", padding_mode="zeros", align_corners=True) + bg)[0]
        self.assertLess(float(np.abs(pil_warped - gpu_warped.permute(1, 2, 0).numpy()).mean()), 0.005)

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
            # Include a Windows Unicode '★' filename to verify decode_jpeg byte-buffer safety.
            for art_i in range(3):
                for p_i in range(3):
                    sid = f"p-{art_i}-{p_i}"
                    star = "\u2605" if (art_i == 0 and p_i == 1) else ""
                    rel = f"printing-images/s{p_i}/10{p_i}{star}-{sid}.jpg"
                    img_path = root / rel
                    img_path.parent.mkdir(parents=True, exist_ok=True)
                    colour = ((art_i * 70 + p_i * 25) % 255, (p_i * 80 + 30) % 255, (art_i * 60 + 50) % 255)
                    Image.new("RGB", (64, 90), colour).save(img_path, "JPEG")
                    db.execute("INSERT INTO cards VALUES (?, ?, ?, ?, 1, 'normal')",
                               (sid, f"s{p_i}", f"10{p_i}{star}", f"Card {art_i}"))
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

            # Add 4 labelled real training photos to exercise in-RAM VGA preload + GPU real-photo warps.
            imp_dir = camera_dir / "imports" / "batch1"
            imp_dir.mkdir(parents=True, exist_ok=True)
            for idx in range(4):
                fname = f"photo_{idx}.jpg"
                Image.new("RGB", (640, 480), (40 + idx * 30, 120, 180)).save(imp_dir / fname, "JPEG")
                (imp_dir / f"photo_{idx}._identity.json").write_text(json.dumps({
                    "Status": "confirmed", "OracleId": f"oracle-{idx}", "PrintingId": f"p-0-{idx % 3}",
                    "PrintingReviewedUtc": "2026-12-15T00:00:00Z", "ImageFile": fname,
                }), encoding="utf-8")
                (imp_dir / f"photo_{idx}._annotations.json").write_text(json.dumps({
                    "CardPresent": True,
                    "TopLeft": {"X": 0.15, "Y": 0.15}, "TopRight": {"X": 0.85, "Y": 0.15},
                    "BottomRight": {"X": 0.85, "Y": 0.85}, "BottomLeft": {"X": 0.15, "Y": 0.85},
                }), encoding="utf-8")

            artifacts = root / "artifacts"
            si.train_set(root, artifacts, "set-p2", epochs=1, batch_size=8, learning_rate=3e-4,
                         workers=0, device_name="cpu", cuda_device_index=None, seed=42, resume=None)
            self.assertTrue((artifacts / "set-p2" / "best.pt").is_file())


if __name__ == "__main__":
    unittest.main()
