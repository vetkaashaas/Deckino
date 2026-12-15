from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

import numpy as np
import torch
from PIL import Image

from deckino_training import artwork
from deckino_training.artwork_camera_probe import _topk_indices_stable
from deckino_training.extraction_network import decode_geometry
from deckino_training.model import EmbeddingNetwork


class Phase3PerfParityTests(unittest.TestCase):
    def test_decode_one_vectorized_iou_detects_exact_quad_and_ignores_distractor(self) -> None:
        logits = torch.full((1, 1, 80, 80), -12.0)
        for y, x in ((12, 14), (12, 66), (68, 66), (68, 14)):
            logits[0, 0, y, x] = 9.0
        logits[0, 0, 40, 40] = 11.0  # stronger interior distractor
        mask = torch.full((1, 1, 80, 80), -10.0)
        mask[:, :, 12:69, 14:67] = 10.0
        outputs = {
            "corner_logits": logits,
            "offsets": torch.zeros(1, 2, 80, 80),
            "mask_logits": mask,
            "orientation_logits": torch.tensor([[10.0, 0.0, 0.0, 0.0]]),
            "presence_logits": torch.ones(1),
        }
        corners, details = decode_geometry(outputs)
        self.assertTrue(details[0]["geometry_valid"])
        self.assertGreater(details[0]["mask_iou"], 0.98)
        self.assertEqual(corners.shape, (1, 8))

    def test_argpartition_topk_matches_stable_argsort_including_ties(self) -> None:
        rng = np.random.default_rng(2026)
        scores = rng.choice(np.linspace(-0.5, 0.99, 50), size=2000).astype(np.float32)
        top_k = 32
        ref = np.argsort(-scores, kind="stable")[:top_k]
        fast = _topk_indices_stable(scores, top_k)
        self.assertTrue(np.array_equal(ref, fast))

    def test_recognize_index_supports_multiple_images_and_compact_embedding_augmentation(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            model = EmbeddingNetwork(embedding_dim=32, pretrained=False).eval()
            img_a = root / "a.jpg"
            img_b = root / "b.jpg"
            Image.new("RGB", (128, 178), (220, 40, 40)).save(img_a, "JPEG")
            Image.new("RGB", (128, 178), (30, 60, 220)).save(img_b, "JPEG")

            ckpt_path = root / "embedding.pt"
            torch.save({
                "artifact_schema_version": artwork.ARTWORK_ARTIFACT_SCHEMA_VERSION,
                "identity_key": "artwork_prototype",
                "dataset_version": "ds-v1",
                "model_version": "art-test",
                "config": {"embedding_dim": 32, "augmentation": "camera-real-v1"},
                "model_state": model.state_dict(),
            }, ckpt_path)

            # Build a tiny 2-prototype index matching img_a and img_b
            index_root = root / "index"
            index_root.mkdir()
            with torch.inference_mode():
                vec_a = model(artwork._view(artwork.crop_card_art(Image.open(img_a), "auto"), "clean", 0).unsqueeze(0))[0].numpy()
                vec_b = model(artwork._view(artwork.crop_card_art(Image.open(img_b), "auto"), "clean", 0).unsqueeze(0))[0].numpy()
            matrix = np.stack([vec_a, vec_b]).astype(np.float32)
            matrix.tofile(index_root / "index.f32")
            labels = [
                {"index": 0, "artwork_id": "art-a", "oracle_id": "ora-a", "oracle_ids": ["ora-a"],
                 "oracle_names": {"ora-a": "Card A"}, "ambiguous": False, "printing_id": "p-a",
                 "face_index": 0, "card_name": "Card A", "category": "normal"},
                {"index": 1, "artwork_id": "art-b", "oracle_id": "ora-b", "oracle_ids": ["ora-b"],
                 "oracle_names": {"ora-b": "Card B"}, "ambiguous": False, "printing_id": "p-b",
                 "face_index": 0, "card_name": "Card B", "category": "normal"},
            ]
            import hashlib
            meta = {
                "index_schema_version": artwork.INDEX_SCHEMA_VERSION,
                "artifact_schema_version": artwork.ARTWORK_ARTIFACT_SCHEMA_VERSION,
                "dataset_version": "ds-v1",
                "checkpoint_model_version": "art-test",
                "checkpoint_file": "embedding.pt",
                "count": 2,
                "embedding_dimension": 32,
                "dtype": "float32",
                "normalization": "l2",
                "vectors_sha256": hashlib.sha256(memoryview(matrix).cast("B")).hexdigest(),
                "labels_sha256": hashlib.sha256(
                    json.dumps(labels, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
                ).hexdigest(),
            }
            (index_root / "index-metadata.json").write_text(json.dumps(meta), encoding="utf-8")
            (index_root / "index-labels.json").write_text(json.dumps({**meta, "labels": labels}), encoding="utf-8")
            thresholds_path = root / "artwork-thresholds.json"
            thresholds_path.write_text(json.dumps({
                "artifact_schema_version": artwork.ARTWORK_ARTIFACT_SCHEMA_VERSION,
                "dataset_version": "ds-v1",
                "checkpoint_model_version": "art-test",
                "score_threshold": 0.5,
                "margin_threshold": 0.0,
            }), encoding="utf-8")

            single_a = artwork.recognize_index(ckpt_path, index_root, img_a, thresholds_path, "cpu", None)
            multi = artwork.recognize_index(ckpt_path, index_root, [img_a, img_b], thresholds_path, "cpu", None)
            self.assertIsInstance(multi, list)
            self.assertEqual(len(multi), 2)
            self.assertEqual(multi[0]["candidate_oracle_id"], single_a["candidate_oracle_id"])
            self.assertEqual(multi[0]["candidate_oracle_id"], "ora-a")
            self.assertEqual(multi[1]["candidate_oracle_id"], "ora-b")


if __name__ == "__main__":
    unittest.main()
