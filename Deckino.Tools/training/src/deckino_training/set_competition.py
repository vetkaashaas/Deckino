"""Training-only competitors and validation objectives for the Combined set recipe."""
from __future__ import annotations

import random
from collections import defaultdict

import torch
from torch import Tensor
from torch.nn import functional as F


class SetCompetition:
    """Couple single-face camera queries with a different set of the same card and illustration."""

    def __init__(self, photos, faces, weights: list[float], device: torch.device):
        by_printing = defaultdict(list)
        by_art = defaultdict(list)
        for index, face in enumerate(faces):
            by_printing[face.printing_id].append(index)
            if face.image_path:
                by_art[face.illustration_id].append(index)
        self.options = []
        self.weights = list(weights)
        for i, photo in enumerate(photos):
            options = []
            anchors = by_printing[photo.printing_id]
            if len(anchors) == 1 and faces[anchors[0]].image_path:
                anchor = faces[anchors[0]]
                siblings = [j for j in by_art[anchor.illustration_id]
                            if not faces[j].oracle_id or faces[j].oracle_id == photo.oracle_id]
                options = [j for j in siblings if faces[j].set_code != anchor.set_code
                           and faces[j].printing_id != anchor.printing_id]
                if options and len({faces[j].printing_id for j in siblings}) >= 5:
                    self.weights[i] *= 2.
            self.options.append(options)
        width = max(1, max(map(len, self.options)))
        self.candidates = torch.tensor([row + [-1] * (width - len(row)) for row in self.options], device=device)
        self.hardest = torch.full((len(photos),), -1, device=device, dtype=torch.long)

    @torch.no_grad()
    def observe(self, query_logits: Tensor, photo_indices: Tensor) -> None:
        # Non-target ArcFace logits are scaled similarities to the learned printing centres.
        # The sampler draws each photo at most once per step. Transfer once at the epoch boundary.
        candidates = self.candidates[photo_indices]
        scores = query_logits.gather(1, candidates.clamp_min(0)).masked_fill(candidates < 0, -torch.inf)
        self.hardest[photo_indices] = candidates.gather(1, scores.argmax(1, keepdim=True)).squeeze(1)

    def plan(self, batches, sampler):
        hardest = self.hardest.tolist()
        plan = []
        for batch in batches:
            indices = sampler.next_batch()
            pairs = []
            for position, index in enumerate(indices):
                options = self.options[index]
                if not options:
                    continue
                # Keep exploring other printings even after the first mined epoch.
                negative = hardest[index]
                if negative not in options or random.random() < .25:
                    negative = random.choice(options)
                if negative not in batch:
                    batch.append(negative)
                pairs.append((position, batch.index(negative)))
            plan.append((indices, pairs))
        return plan


def reference_ranking_loss(embeddings: Tensor, scan_count: int, photo_count: int,
                           pairs: list[tuple[int, int]]) -> Tensor:
    """Rank the matching reference above the selected different-set scan for each real query."""
    positions, negatives = torch.tensor(pairs, device=embeddings.device).T
    query = embeddings[2 * scan_count + positions]
    positive = embeddings[2 * scan_count + photo_count + positions]
    gap = (query * (positive - embeddings[negatives])).sum(dim=1)
    return F.relu(.10 - gap).mean()


def selection_key(metrics: dict, exact: float, margin: float) -> tuple:
    """Prefer safe automatic answers, then reduce deficits against all three deployment targets."""
    if not metrics["multi_set_photos"]:
        return (exact, margin)
    wrong = metrics["multi_set_wrong"]
    precision = metrics["multi_set_precision"]
    safe = wrong <= 1 and (precision is None or precision >= .99)
    coverage = metrics["multi_set_coverage"]
    top1 = metrics["multi_set_top1"]
    small = metrics["small_top1"]
    shortfall = max(0., .85 - coverage) + max(0., .95 - top1)
    if small is not None:
        shortfall += max(0., .95 - small)
    return (safe, -wrong if not safe else 0, -shortfall, exact, coverage, top1, margin)
