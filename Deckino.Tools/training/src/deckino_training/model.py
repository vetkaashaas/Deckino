from __future__ import annotations

import hashlib
import math
import os
import random
import shutil
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Sequence

import numpy as np
import torch
from PIL import Image
from torch import Tensor, nn
from torch.nn import functional as F
from torch.utils.data import Dataset
from torchvision import transforms
from torchvision.models import MobileNet_V3_Small_Weights, mobilenet_v3_small

from .manifest import ManifestRecord

IMAGE_SIZE = 224
NORMALIZE_MEAN = (0.485, 0.456, 0.406)
NORMALIZE_STD = (0.229, 0.224, 0.225)


class RandomGlare:
    """Adds a bright translucent band that approximates glare and foil sheen."""

    def __init__(self, probability: float = 0.35) -> None:
        self.probability = probability

    def __call__(self, image: Tensor) -> Tensor:
        if torch.rand(()) >= self.probability:
            return image
        _, _height, width = image.shape
        band_width = max(1, int(width * float(torch.empty(()).uniform_(0.06, 0.22))))
        start = int(torch.randint(-band_width, width, ()).item())
        end = min(width, start + band_width)
        start = max(0, start)
        if end <= start:
            return image
        alpha = float(torch.empty(()).uniform_(0.12, 0.38))
        result = image.clone()
        result[:, :, start:end] = result[:, :, start:end].lerp(
            torch.ones_like(result[:, :, start:end]), alpha
        )
        return result


def camera_framing(include_color_jitter: bool = True) -> Callable[[Image.Image], Tensor]:
    """The DataLoader half of the camera recipes: framing and colour jitter, as a uint8 [3, H, W] tensor.

    CameraDegradation does the rest on the training device. When ``include_color_jitter=False``,
    colour jitter is applied on the GPU right before CameraDegradation instead of CPU PIL.
    """
    ops: list[Any] = [
        # Same framing jitter as legacy (the phone's crop is never exactly Scryfall's art box); photometric damage
        # comes from CameraDegradation instead of the legacy colour jitter, Gaussian blur and flat glare band.
        transforms.RandomResizedCrop(IMAGE_SIZE, scale=(0.72, 1.0), ratio=(0.78, 1.28)),
        transforms.RandomPerspective(distortion_scale=0.28, p=0.65),
        transforms.RandomRotation(7),
    ]
    if include_color_jitter:
        ops.append(transforms.RandomApply([transforms.ColorJitter(contrast=0.15, saturation=0.15, hue=0.03)], p=0.5))
    ops.append(transforms.PILToTensor())
    return transforms.Compose(ops)


def build_train_transform(recipe: str = "legacy", normalize: bool = True) -> Callable[[Image.Image], Tensor]:
    """Training views of an art crop, one at a time. ``recipe`` is one of camera_augmentation.AUGMENTATION_RECIPES.

    ``normalize=False`` returns [0, 1] RGB tensors, for previews. Artwork training splits the camera recipes into
    camera_framing() in the workers and CameraDegradation on the GPU.
    """
    from .camera_augmentation import AUGMENTATION_RECIPES, LEGACY_RECIPE, CameraDegradation
    if recipe in AUGMENTATION_RECIPES and recipe != LEGACY_RECIPE:
        framing, degrade = camera_framing(), CameraDegradation()

        def view(image: Image.Image) -> Tensor:
            tensor = degrade(framing(image).unsqueeze(0))[0]
            return transforms.functional.normalize(tensor, NORMALIZE_MEAN, NORMALIZE_STD) if normalize else tensor

        return view
    if recipe != LEGACY_RECIPE:
        raise ValueError(f"Unknown augmentation recipe: {recipe}")
    return transforms.Compose(
        [
            transforms.RandomResizedCrop(
                IMAGE_SIZE, scale=(0.72, 1.0), ratio=(0.78, 1.28)
            ),
            transforms.RandomPerspective(distortion_scale=0.28, p=0.65),
            transforms.RandomRotation(7),
            transforms.RandomApply(
                [
                    transforms.ColorJitter(
                        brightness=0.35,
                        contrast=0.3,
                        saturation=0.25,
                        hue=0.03,
                    )
                ],
                p=0.8,
            ),
            transforms.RandomApply(
                [transforms.GaussianBlur(5, sigma=(0.1, 1.8))], p=0.3
            ),
            transforms.ToTensor(),
            RandomGlare(),
            transforms.RandomErasing(
                p=0.12, scale=(0.01, 0.08), ratio=(0.2, 4.0), value="random"
            ),
        ]
        + ([transforms.Normalize(NORMALIZE_MEAN, NORMALIZE_STD)] if normalize else [])
    )


def build_evaluation_transform(
    simulated_camera: bool = True,
) -> Callable[[Image.Image], Tensor]:
    operations: list[Callable] = [transforms.Resize(256), transforms.CenterCrop(IMAGE_SIZE)]
    if simulated_camera:
        operations.extend(
            [
                transforms.RandomPerspective(distortion_scale=0.12, p=1.0),
                transforms.ColorJitter(
                    brightness=0.12, contrast=0.12, saturation=0.08
                ),
                transforms.RandomApply(
                    [transforms.GaussianBlur(3, sigma=(0.1, 0.7))], p=0.25
                ),
            ]
        )
    operations.extend(
        [transforms.ToTensor(), transforms.Normalize(NORMALIZE_MEAN, NORMALIZE_STD)]
    )
    return transforms.Compose(operations)


# recognition_crop_v1: the phone rectifies the card to CARD_RECTIFIED_SIZE and recognizes this box of it (pixel
# edges). References are cut from Scryfall's full-card images with the same box, scaled, so the phone and the index
# see the same region of every frame layout. The mobile export hands it to the app as RECOGNITION_CROP.
CARD_RECTIFIED_SIZE = (315, 440)
CARD_ART_BOX = (25, 48, 290, 216)


def crop_card_art(image: Image.Image, input_kind: str) -> Image.Image:
    """Cut the phone's recognition box out of an aligned full-card image; art crops pass through."""
    if input_kind not in {"auto", "card", "art"}:
        raise ValueError(f"Unsupported input kind: {input_kind}")
    is_full_card = input_kind == "card" or (
        input_kind == "auto" and image.height / max(1, image.width) >= 1.18
    )
    if not is_full_card:
        return image
    width, height = image.size
    scale_x, scale_y = width / CARD_RECTIFIED_SIZE[0], height / CARD_RECTIFIED_SIZE[1]
    left, top, right, bottom = CARD_ART_BOX
    return image.crop((round(left * scale_x), round(top * scale_y), round(right * scale_x), round(bottom * scale_y)))


class CardDataset(Dataset[tuple[Tensor, int, str]]):
    def __init__(
        self,
        root: Path,
        records: Sequence[ManifestRecord],
        label_to_index: dict[str, int],
        transform: Callable[[Image.Image], Tensor],
        deterministic: bool = False,
    ) -> None:
        self.root = root
        self.records = list(records)
        self.label_to_index = label_to_index
        self.transform = transform
        self.deterministic = deterministic

    def __len__(self) -> int:
        return len(self.records)

    def __getitem__(self, index: int) -> tuple[Tensor, int, str]:
        record = self.records[index]
        with Image.open(self.root / record.image_path) as source:
            image = crop_card_art(source.convert("RGB"), record.input_kind)
        if self.deterministic:
            seed = record.augmentation_seed
            if seed is None:
                seed = int(
                    hashlib.sha256(record.printing_id.encode("utf-8")).hexdigest()[:15],
                    16,
                )
            python_state = random.getstate()
            try:
                random.seed(seed)
                with torch.random.fork_rng(devices=[]):
                    torch.manual_seed(seed)
                    tensor = self.transform(image)
            finally:
                random.setstate(python_state)
        else:
            tensor = self.transform(image)
        return tensor, self.label_to_index[record.oracle_id], record.printing_id


class EmbeddingNetwork(nn.Module):
    def __init__(self, embedding_dim: int = 512, pretrained: bool = False) -> None:
        super().__init__()
        weights = MobileNet_V3_Small_Weights.DEFAULT if pretrained else None
        mobilenet = mobilenet_v3_small(weights=weights)
        self.features = mobilenet.features
        self.pool = mobilenet.avgpool
        self.embedding = nn.Sequential(
            nn.Linear(576, embedding_dim, bias=False),
            nn.BatchNorm1d(embedding_dim),
        )

    def forward(self, images: Tensor) -> Tensor:
        values = self.features(images)
        values = self.pool(values)
        values = torch.flatten(values, 1)
        return F.normalize(self.embedding(values), dim=1)


class ArcMarginProduct(nn.Module):
    def __init__(
        self,
        embedding_dim: int,
        class_count: int,
        scale: float = 30.0,
        margin: float = 0.35,
    ) -> None:
        super().__init__()
        self.scale = scale
        self.margin = margin
        self._cos_m = math.cos(margin)
        self._sin_m = math.sin(margin)
        self._threshold = math.cos(math.pi - margin)
        self._mm = math.sin(math.pi - margin) * margin
        self.weight = nn.Parameter(torch.empty(class_count, embedding_dim))
        nn.init.xavier_uniform_(self.weight)

    def forward(self, embeddings: Tensor, labels: Tensor) -> Tensor:
        # Normalize in FP32 so unit norms never underflow under autocast, while letting
        # F.linear use Tensor Cores (FP16 under autocast or TF32 in FP32).
        cosine = F.linear(F.normalize(embeddings.float()), F.normalize(self.weight.float()))
        # Only the ground-truth class per row receives the additive angular margin; computing
        # sqrt/phi/where on just [B, 1] instead of [B, C] avoids gigabytes of wasted VRAM traffic.
        target_idx = labels.unsqueeze(1)
        target_cos = cosine.gather(1, target_idx).float().clamp(-1.0 + 1e-7, 1.0 - 1e-7)
        target_sin = torch.sqrt((1.0 - target_cos.square()).clamp_min(1e-7))
        target_phi = target_cos * self._cos_m - target_sin * self._sin_m
        target_phi = torch.where(target_cos > self._threshold, target_phi, target_cos - self._mm)
        logits = cosine.scatter(1, target_idx, target_phi.to(cosine.dtype))
        return logits * self.scale

    def centers(self) -> Tensor:
        return F.normalize(self.weight.detach(), dim=1)


@dataclass(frozen=True)
class Prediction:
    actual: int
    predicted: int
    top5_correct: bool
    cosine_score: float
    margin: float


@dataclass(frozen=True)
class EvaluationResult:
    samples: int
    top1: float
    top5: float
    accepted_precision: float
    coverage: float
    accepted: int
    accepted_incorrect: int
    confusion_pairs: list[dict[str, int | str]]


@dataclass(frozen=True)
class ThresholdCalibration:
    score_threshold: float
    margin_threshold: float
    target_precision: float
    minimum_coverage: float
    accepted_precision: float
    coverage: float
    qualified: bool


@torch.inference_mode()
def collect_predictions(
    model: EmbeddingNetwork,
    head: ArcMarginProduct,
    loader: torch.utils.data.DataLoader,
    device: torch.device,
) -> list[Prediction]:
    model.eval()
    centers = head.centers().to(device)
    result: list[Prediction] = []
    for images, labels, _printing_ids in loader:
        images = images.to(device)
        labels = labels.to(device)
        similarities = model(images) @ centers.T
        top_count = min(5, similarities.shape[1])
        values, indices = similarities.topk(top_count, dim=1)
        for row_index, actual in enumerate(labels.tolist()):
            best_score = float(values[row_index, 0].item())
            runner_up = (
                float(values[row_index, 1].item()) if top_count > 1 else -1.0
            )
            result.append(
                Prediction(
                    actual=actual,
                    predicted=int(indices[row_index, 0].item()),
                    top5_correct=actual in indices[row_index].tolist(),
                    cosine_score=best_score,
                    margin=best_score - runner_up,
                )
            )
    return result


def summarize_predictions(
    predictions: Sequence[Prediction],
    index_to_oracle: Sequence[str],
    score_threshold: float = -1.0,
    margin_threshold: float = -1.0,
) -> EvaluationResult:
    samples = len(predictions)
    correct = sum(item.actual == item.predicted for item in predictions)
    top5 = sum(item.top5_correct for item in predictions)
    accepted_predictions = [
        item
        for item in predictions
        if item.cosine_score >= score_threshold and item.margin >= margin_threshold
    ]
    accepted_correct = sum(
        item.actual == item.predicted for item in accepted_predictions
    )
    confusions: Counter[tuple[int, int]] = Counter(
        (item.actual, item.predicted)
        for item in predictions
        if item.actual != item.predicted
    )
    pairs = [
        {
            "actual_oracle_id": index_to_oracle[actual],
            "predicted_oracle_id": index_to_oracle[predicted],
            "count": count,
        }
        for (actual, predicted), count in confusions.most_common(100)
    ]
    accepted = len(accepted_predictions)
    return EvaluationResult(
        samples=samples,
        top1=correct / samples if samples else 0.0,
        top5=top5 / samples if samples else 0.0,
        accepted_precision=accepted_correct / accepted if accepted else 0.0,
        coverage=accepted / samples if samples else 0.0,
        accepted=accepted,
        accepted_incorrect=accepted - accepted_correct,
        confusion_pairs=pairs,
    )


def calibrate_thresholds(
    predictions: Sequence[Prediction],
    target_precision: float = 0.99,
    minimum_coverage: float = 0.80,
) -> ThresholdCalibration:
    if not predictions:
        raise ValueError("Cannot calibrate thresholds without predictions")
    scores = np.asarray([item.cosine_score for item in predictions])
    margins = np.asarray([item.margin for item in predictions])
    correct = np.asarray([item.actual == item.predicted for item in predictions])
    candidates: list[tuple[bool, float, float, float, float]] = []
    for score_threshold in np.linspace(-0.2, 0.9, 111):
        score_mask = scores >= score_threshold
        for margin_threshold in np.linspace(0.0, 0.30, 61):
            accepted = score_mask & (margins >= margin_threshold)
            accepted_count = int(accepted.sum())
            precision = float(correct[accepted].mean()) if accepted_count else 0.0
            coverage = accepted_count / len(predictions)
            qualified = precision >= target_precision and coverage >= minimum_coverage
            candidates.append(
                (
                    qualified,
                    coverage,
                    precision,
                    float(score_threshold),
                    float(margin_threshold),
                )
            )
    qualified_candidates = [item for item in candidates if item[0]]
    if qualified_candidates:
        selected = max(
            qualified_candidates,
            key=lambda item: (item[1], item[2], -item[3], -item[4]),
        )
    else:
        selected = max(candidates, key=lambda item: (item[2], item[1], -item[3], -item[4]))
    qualified, coverage, precision, score_threshold, margin_threshold = selected
    return ThresholdCalibration(
        score_threshold=score_threshold,
        margin_threshold=margin_threshold,
        target_precision=target_precision,
        minimum_coverage=minimum_coverage,
        accepted_precision=precision,
        coverage=coverage,
        qualified=qualified,
    )


def enable_cuda_tf32(device: torch.device) -> None:
    """Enable TF32 Tensor Cores on Ampere+ CUDA GPUs without touching cudnn.benchmark."""
    if device.type == "cuda":
        torch.backends.cuda.matmul.allow_tf32 = True
        torch.backends.cudnn.allow_tf32 = True


def hardlink_or_copy(source: Path, destination: Path) -> None:
    """Atomically publish ``destination`` from ``source`` via hardlink (zero bytes copied) with copy fallback."""
    temporary = destination.with_suffix(destination.suffix + ".tmp")
    temporary.unlink(missing_ok=True)
    try:
        os.link(source, temporary)
    except OSError:
        shutil.copyfile(source, temporary)
    temporary.replace(destination)


def evaluate_model(
    model: EmbeddingNetwork,
    head: ArcMarginProduct,
    loader: torch.utils.data.DataLoader,
    index_to_oracle: Sequence[str],
    device: torch.device,
    score_threshold: float = -1.0,
    margin_threshold: float = -1.0,
) -> EvaluationResult:
    predictions = collect_predictions(model, head, loader, device)
    return summarize_predictions(
        predictions,
        index_to_oracle,
        score_threshold=score_threshold,
        margin_threshold=margin_threshold,
    )
