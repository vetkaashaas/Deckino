"""Shared real-camera metrics for selection, calibration, and locked testing."""
from __future__ import annotations

import math
import json
from pathlib import Path
from dataclasses import replace
from typing import Any, Sequence

import numpy as np
import torch
from PIL import Image, ImageDraw
from torch.utils.data import DataLoader

from .events import emit
from .extraction import (CORNER_ORDER, LEGACY_COORDINATE_TRANSFORM, NORMALIZE_MEAN, NORMALIZE_STD,
                         RECTIFIED_WIDTH, RECTIFIED_HEIGHT,
                         ExtractionDataset, ExtractionRecord, _atomic_torch_save, _device,
                         _homography_coefficients, _load_model, _project_points, _quad_valid, _sha256,
                         _write_json, _write_jsonl, read_manifest, unletterbox)
from .extraction_network import corner_anchor_policy_for_config, decode_geometry, offset_range_for_config

CHECKPOINT_SELECTION_POLICY = "phone-calibrated-coverage-v10"
# Worst-corner error is capped so a single catastrophic photo cannot dominate
# the continuous selection score.
ROBUST_ERROR_CAP = .1
BOOTSTRAP_SAMPLES = 2000


def semantic_orientation_shift(predicted: Sequence[tuple[float, float]],
                               actual: Sequence[tuple[float, float]]) -> int:
    """Return the cyclic semantic-order offset in the final decoded corners."""
    if len(predicted) != 4 or len(actual) != 4:
        raise ValueError("Semantic orientation requires exactly four predicted and annotated corners")
    costs = [sum(math.dist(predicted[index], actual[(index + shift) % 4]) for index in range(4))
             for shift in range(4)]
    return min(range(4), key=costs.__getitem__)


def _corner_errors(corners, record: ExtractionRecord) -> list[float]:
    if not record.card_present:
        return []
    width, height = record.image_width - 1, record.image_height - 1
    pixels = [(point["x"] * width, point["y"] * height) for point in corners]
    actual = [(point["x"] * width, point["y"] * height) for point in record.corners]
    diagonal = max(1., math.dist(actual[0], actual[2]), math.dist(actual[1], actual[3]))
    return [math.dist(point, target) / diagonal for point, target in zip(pixels, actual)]


def measure_corners(corners, record: ExtractionRecord, quad_valid: bool) -> dict[str, Any]:
    pixels = [(p["x"] * (record.image_width - 1), p["y"] * (record.image_height - 1)) for p in corners]
    errors, warp_error, shift = _corner_errors(corners, record), None, None
    if record.card_present:
        actual = [(p["x"] * (record.image_width - 1), p["y"] * (record.image_height - 1)) for p in record.corners]
        if quad_valid:
            shift = semantic_orientation_shift(pixels, actual)
            canonical = [(0., 0.), (RECTIFIED_WIDTH - 1., 0.),
                         (RECTIFIED_WIDTH - 1., RECTIFIED_HEIGHT - 1.), (0., RECTIFIED_HEIGHT - 1.)]
            try:
                landed = _project_points(_homography_coefficients(pixels, canonical), actual)
                value = max(math.dist(p, target) for p, target in zip(landed, canonical)) / math.dist(canonical[0], canonical[2])
                warp_error = value if math.isfinite(value) else None
            except (ValueError, np.linalg.LinAlgError):
                pass
    return {"corner_errors": errors, "warp_error": warp_error, "semantic_orientation_shift": shift,
            "orientation_correct": None if shift is None else shift == 0}


def refine_predictions(refiner, predictions, records, root, device,
                       frame_cache: dict[str, np.ndarray] | None = None, batch_size: int = 32):
    """Replay both phone refinement passes on cached coarse validation outputs; never re-run the extractor."""
    from .extraction_phone import TorchRefinerSession, phone_frame
    from .extraction_mobile import _grid_affine
    from .extraction_refiner import (CROP_HALF_EXTENT, CROP_SIZE, DEFAULT_PASSES, _diagonal, _pixels,
                                     crop_frame, serve_refinement)
    session = TorchRefinerSession(refiner, device)
    lookup = {item.sample_id: item for item in records}
    refined = [dict(item) for item in predictions]

    # Collect valid items grouped by (height, width) so we can batch grid_sample + refiner forwards on GPU.
    by_shape: dict[tuple[int, int], list[tuple[int, ExtractionRecord, np.ndarray, np.ndarray, float, float]]] = {}
    for row_index, item in enumerate(predictions):
        if not item["quad_valid"]:
            continue
        record = lookup[item["sample_id"]]
        if frame_cache is not None and item["sample_id"] in frame_cache:
            frame = frame_cache[item["sample_id"]]
        else:
            with Image.open(root / record.image_path) as image:
                frame = phone_frame(image)
        height, width = frame.shape[:2]
        sized_record = replace(record, image_width=width, image_height=height)
        coarse = _pixels(item["corners"], width, height)
        diagonal = _diagonal(coarse)
        step = 2 * CROP_HALF_EXTENT * diagonal / CROP_SIZE
        if step >= 2:
            result = serve_refinement(coarse, coarse, diagonal, [math.inf] * 4, item["corners"], width, height)
            row = refined[row_index]
            row.update(corners=result["corners"], coarse_corner_errors=item["corner_errors"],
                       refined=result["refined"], corner_refined=result["corner_refined"],
                       refiner_uncertainty=result["corner_uncertainty"])
            row.update(measure_corners(result["corners"], sized_record, True))
            continue
        by_shape.setdefault((height, width), []).append((row_index, sized_record, frame, coarse, diagonal, step))

    for (height, width), entries in by_shape.items():
        for start in range(0, len(entries), batch_size):
            chunk = entries[start : start + batch_size]
            planar = np.stack([np.ascontiguousarray(entry[2].transpose(2, 0, 1)) for entry in chunk])
            frames_centered = torch.from_numpy(planar).to(device, dtype=torch.float32, non_blocking=True) - session.fill
            points_list = [entry[3].copy() for entry in chunk]
            uncertainties: list[list[float | None]] = [[None] * 4 for _ in chunk]
            for _ in range(DEFAULT_PASSES):
                frames_batch = [[crop_frame(pts, corner_idx, entry[4]) for corner_idx in range(4)]
                                for pts, entry in zip(points_list, chunk)]
                affines = np.stack([
                    np.stack([_grid_affine(origin, matrix, width, height) for origin, matrix in item_frames])
                    for item_frames in frames_batch
                ]).astype(np.float32)
                predicted_batch, log_scale_batch = session.run_batch(frames_centered, affines)
                for idx, (entry, item_frames) in enumerate(zip(chunk, frames_batch)):
                    predicted = predicted_batch[idx].astype(np.float64)
                    log_scale = log_scale_batch[idx].astype(np.float64)
                    points_list[idx] = np.array([
                        origin + matrix @ point for (origin, matrix), point in zip(item_frames, predicted)
                    ])
                    uncertainties[idx] = [float(value) for value in np.exp(log_scale) * entry[5] / entry[4]]
            for idx, entry in enumerate(chunk):
                row_index, sized_record, _, coarse, diagonal, _ = entry
                item = predictions[row_index]
                result = serve_refinement(points_list[idx], coarse, diagonal, uncertainties[idx],
                                          item["corners"], width, height)
                row = refined[row_index]
                row.update(corners=result["corners"], coarse_corner_errors=item["corner_errors"],
                           refined=result["refined"], corner_refined=result["corner_refined"],
                           refiner_uncertainty=result["corner_uncertainty"])
                row.update(measure_corners(result["corners"], sized_record, True))
    return refined


def predict(model, records: Sequence[ExtractionRecord], root: Path, device: torch.device,
            batch_size: int, workers: int, config: dict[str, Any], phase: str = "", loader=None,
            refiner=None, phone: bool = True, compute_diagnostics: bool = True) -> list[dict[str, Any]]:
    """Predict corners; with a refiner, served corners are refined and coarse errors are kept for ablation."""
    model.eval()
    lookup = {record.sample_id: record for record in records}
    coordinate_transform = config.get("coordinate_transform", LEGACY_COORDINATE_TRANSFORM)
    from .extraction_phone import (PhoneExtractionDataset, TorchRefinerSession, decode_phone_geometry,
                                   phone_frame, phone_frame_size, _sigmoid)
    from .extraction_mobile import refine_on_frame
    dataset_type = PhoneExtractionDataset if phone else ExtractionDataset
    refiner_session = TorchRefinerSession(refiner, device) if phone and refiner is not None else None
    loader = loader if loader is not None else DataLoader(dataset_type(root, records, input_size=config["input_size"],
                                         mean=config.get("normalization_mean", NORMALIZE_MEAN),
                                         std=config.get("normalization_std", NORMALIZE_STD),
                                         coordinate_transform=coordinate_transform),
                        batch_size=batch_size, num_workers=workers, pin_memory=device.type == "cuda")
    predictions = []
    with torch.inference_mode():
        for batch, (images, _, _, ids) in enumerate(loader, 1):
            device_images = images.to(device, non_blocking=True)
            if hasattr(model, "forward_geometry"):
                outputs = model.forward_geometry(device_images)
                if phone:
                    arrays = {name: value.detach().cpu().double().numpy() for name, value in outputs.items()}
                    manifest = {**config, "heatmap_size": outputs["corner_logits"].shape[-1],
                                "corner_anchor_policy": corner_anchor_policy_for_config(config),
                                "offset_range": offset_range_for_config(config)}
                    decoded = [decode_phone_geometry({name: value[index] for name, value in arrays.items()}, manifest)
                               for index in range(len(ids))]
                    predicted = torch.tensor([item[0] for item in decoded], dtype=torch.float64)
                    geometry = [item[1] for item in decoded]
                else:
                    predicted, geometry = decode_geometry(outputs, corner_anchor_policy_for_config(config),
                                                          offset_range_for_config(config))
                logits = outputs["presence_logits"]
            else:
                predicted, logits = model(device_images)
                geometry = [{"geometry_valid": True, "candidate_score": None, "ambiguity_margin": 1e9,
                             "geometry_ambiguity_margin": 1e9, "semantic_ambiguity_margin": 1e9,
                             "mask_iou": None, "detected_peaks": None, "candidate_count": None,
                             "corner_scores": None, "peak_points": None, "orientation_class": None,
                             "orientation_probability": None, "global_orientation_class": None,
                             "global_orientation_probability": None, "semantic_corner_scores": None}
                            for _ in range(len(ids))]
            if not torch.isfinite(predicted).all() or not torch.isfinite(logits).all():
                raise RuntimeError("Extractor inference returned non-finite predictions")
            probabilities = ([_sigmoid(value) for value in logits.detach().cpu().double().tolist()]
                             if phone else logits.sigmoid().cpu().tolist())
            for values, probability, details, sample_id in zip(predicted.cpu().tolist(), probabilities, geometry, ids):
                record = lookup[sample_id]
                if phone:
                    width, height = phone_frame_size(record.image_width, record.image_height)
                    record = replace(record, image_width=width, image_height=height)
                corners = unletterbox(values, record.image_width, record.image_height, config["input_size"],
                                      coordinate_transform)
                quad_valid = bool(details["geometry_valid"] and (phone or _quad_valid(corners)))
                coarse_corners, refinement = corners, None
                if refiner is not None and quad_valid:
                    from .extraction_refiner import refine_corners
                    with Image.open(root / record.image_path) as source:
                        refinement = (refine_on_frame(refiner_session, phone_frame(source), corners) if phone else
                                      refine_corners(refiner, source.convert("RGB"), corners, device))
                    corners = refinement["corners"]
                if compute_diagnostics:
                    measured = measure_corners(corners, record, quad_valid)
                    peak_recall = None
                    if record.card_present and details.get("peak_points"):
                        peak_values = [value for point in details["peak_points"] for value in point]
                        peak_corners = unletterbox(peak_values, record.image_width, record.image_height,
                                                   config["input_size"], coordinate_transform)
                        actual = [(p["x"] * (record.image_width - 1), p["y"] * (record.image_height - 1))
                                  for p in record.corners]
                        peak_pixels = [(p["x"] * (record.image_width - 1), p["y"] * (record.image_height - 1))
                                       for p in peak_corners]
                        diagonal = max(1., math.dist(actual[0], actual[2]), math.dist(actual[1], actual[3]))
                        peak_recall = sum(min(math.dist(point, peak) for peak in peak_pixels) / diagonal <= .04
                                          for point in actual) / 4
                    coarse_errors = (measured["corner_errors"] if refinement is None
                                     else _corner_errors(coarse_corners, record))
                else:
                    corner_errors = _corner_errors(corners, record) if record.card_present else []
                    measured = {"corner_errors": corner_errors, "mean_corner_error": None, "max_corner_error": None,
                                "warp_error": None, "orientation_error_quadrants": None, "orientation_correct": None}
                    peak_recall = None
                    coarse_errors = corner_errors
                predictions.append({"sample_id": sample_id, "image_sha256": record.image_sha256,
                                    "actual_present": record.card_present, "presence_probability": probability,
                                    "corners": corners, "quad_valid": quad_valid,
                                    "candidate_score": details["candidate_score"],
                                    "ambiguity_margin": details["ambiguity_margin"], "mask_iou": details["mask_iou"],
                                    "geometry_ambiguity_margin": details.get("geometry_ambiguity_margin"),
                                    "semantic_ambiguity_margin": details.get("semantic_ambiguity_margin"),
                                    "detected_peaks": details["detected_peaks"], "candidate_count": details["candidate_count"],
                                    "corner_scores": details["corner_scores"], "orientation_class": details["orientation_class"],
                                    "orientation_probability": details["orientation_probability"],
                                    "global_orientation_class": details.get("global_orientation_class"),
                                    "global_orientation_probability": details.get("global_orientation_probability"),
                                    "semantic_corner_scores": details.get("semantic_corner_scores"),
                                    "corner_peak_recall_at_8": peak_recall,
                                    **measured,
                                    "coarse_corner_errors": coarse_errors,
                                    "refined": None if refinement is None else refinement["refined"],
                                    "corner_refined": None if refinement is None else refinement["corner_refined"],
                                    "refiner_uncertainty": None if refinement is None
                                        else refinement["corner_uncertainty"],
                                    "source_kind": record.source_kind, "source_group": record.source_group,
                                    "capture_condition": record.capture_condition or "unlabeled",
                                    "condition_tags": record.condition_tags})
            if phase and (batch == 1 or batch == len(loader) or batch % 10 == 0):
                emit("extraction_evaluation_progress", phase=phase, batch=batch, total_batches=len(loader),
                     completed_samples=len(predictions), total_samples=len(records))
    return predictions


def _accepted(item: dict[str, Any], presence_threshold: float, ambiguity_threshold: float) -> bool:
    return (item["presence_probability"] >= presence_threshold and item["quad_valid"]
            and float(item.get("ambiguity_margin", math.inf)) >= ambiguity_threshold)


def summarize(predictions: Sequence[dict[str, Any]], threshold: float = 0.5,
              ambiguity_threshold: float = 0.) -> dict[str, Any]:
    positive = [item for item in predictions if item["actual_present"]]
    negative = [item for item in predictions if not item["actual_present"]]
    present = [item for item in predictions if item["presence_probability"] >= threshold]
    true = [item for item in present if item["actual_present"]]
    accepted = [item for item in predictions if _accepted(item, threshold, ambiguity_threshold)]
    accepted_positive = [item for item in accepted if item["actual_present"]]
    successful = [item for item in accepted_positive if item["warp_error"] is not None and item["warp_error"] <= 0.03]
    errors = [error for item in positive for error in item["corner_errors"]]
    ambiguity_margins = [item["ambiguity_margin"] for item in predictions
                         if item.get("quad_valid") and item.get("ambiguity_margin") is not None
                         and math.isfinite(item["ambiguity_margin"])]
    ratio = lambda numerator, denominator: numerator / denominator if denominator else None
    coarse_errors = [error for item in positive for error in item.get("coarse_corner_errors") or []]
    refined_items = [item for item in positive if item.get("refined") is not None]
    return {"samples": len(predictions), "positives": len(positive), "negatives": len(negative),
            "presence_precision": ratio(len(true), len(present)), "presence_recall": ratio(len(true), len(positive)),
            "negative_false_positive_rate": ratio(len(present) - len(true), len(negative)),
            "accepted_extraction_precision": ratio(len(accepted_positive), len(accepted)),
            "negative_acceptance_rate": ratio(len(accepted) - len(accepted_positive), len(negative)),
            "mean_corner_error": float(np.mean(errors)) if errors else None,
            "p95_corner_error": float(np.percentile(errors, 95)) if errors else None,
            "median_corner_error": float(np.median(errors)) if errors else None,
            "corners_within_1_percent": float(np.mean(np.array(errors) <= .01)) if errors else None,
            "robust_geometry_error": robust_geometry_error(predictions),
            "coarse_mean_corner_error": float(np.mean(coarse_errors)) if refined_items and coarse_errors else None,
            "coarse_p95_corner_error": float(np.percentile(coarse_errors, 95)) if refined_items and coarse_errors else None,
            "refined_rate": ratio(sum(bool(item["refined"]) for item in refined_items), len(refined_items)),
            # Share of corners the refiner moved; the rest failed the uncertainty or crop checks.
            "refined_corner_rate": ratio(sum(sum(item["corner_refined"]) for item in refined_items),
                                         4 * len(refined_items)),
            "all_four_within_4_percent": ratio(sum(max(item["corner_errors"]) <= 0.04 for item in positive), len(positive)),
            "all_four_within_2_percent": ratio(sum(max(item["corner_errors"]) <= 0.02 for item in positive), len(positive)),
            "valid_predicted_quadrilateral_rate": ratio(sum(item["quad_valid"] for item in present), len(present)),
            "accepted_warp_success": ratio(len(successful), len(accepted_positive)),
            "accepted_warp_coverage": ratio(len(accepted_positive), len(positive)),
            "correct_warp_coverage": ratio(len(successful), len(positive)),
            "corner_measurement_coverage": ratio(sum(bool(item["corner_errors"]) and item["quad_valid"] for item in positive),
                                                 len(positive)),
            "mean_mask_iou": float(np.mean([item["mask_iou"] for item in predictions if item.get("mask_iou") is not None]))
                if any(item.get("mask_iou") is not None for item in predictions) else None,
            "mean_ambiguity_margin": float(np.mean(ambiguity_margins)) if ambiguity_margins else None,
            "corner_peak_recall_at_8": float(np.mean([item["corner_peak_recall_at_8"] for item in positive
                if item.get("corner_peak_recall_at_8") is not None]))
                if any(item.get("corner_peak_recall_at_8") is not None for item in positive) else None,
            "orientation_accuracy": float(np.mean([item["orientation_correct"] for item in positive
                if item.get("orientation_correct") is not None]))
                if any(item.get("orientation_correct") is not None for item in positive) else None,
            "accepted": len(accepted), "accepted_positive": len(accepted_positive),
            "presence_threshold": threshold, "ambiguity_margin_threshold": ambiguity_threshold}


def selection_operating_point(predictions: Sequence[dict[str, Any]]) -> dict[str, Any]:
    """Find a provisional validation threshold without using the locked test set."""
    if not predictions:
        return {"presence_threshold": .5, "constraints_met": False, "metrics": summarize(predictions, .5, 0.)}
    probs = np.array([float(item["presence_probability"]) for item in predictions], dtype=np.float64)
    if not np.isfinite(probs).all() or (probs < 0).any() or (probs > 1).any():
        raise ValueError("Checkpoint selection requires finite presence probabilities in [0, 1]")
    unique_scores = np.unique(probs)
    mids = (unique_scores[:-1] + unique_scores[1:]) / 2 if len(unique_scores) > 1 else np.empty(0, dtype=np.float64)
    thresholds = np.unique(np.concatenate(([0., .5, 1.], unique_scores, mids)))

    order = np.argsort(probs, kind="mergesort")
    sorted_probs = probs[order]
    actual = np.array([bool(item["actual_present"]) for item in predictions], dtype=np.bool_)[order]
    quad_valid = np.array([bool(item["quad_valid"]) for item in predictions], dtype=np.bool_)[order]
    margin_ok = np.array([float(item.get("ambiguity_margin", math.inf)) >= 0. for item in predictions], dtype=np.bool_)[order]
    warp_ok = np.array([item.get("warp_error") is not None and item["warp_error"] <= 0.03
                        for item in predictions], dtype=np.bool_)[order]

    positives = int(actual.sum())
    negatives = len(predictions) - positives
    accepted_mask = quad_valid & margin_ok

    def suffix_sum(flags: np.ndarray) -> np.ndarray:
        out = np.zeros(len(flags) + 1, dtype=np.int64)
        out[:-1] = np.cumsum(flags[::-1], dtype=np.int64)[::-1]
        return out

    true_suf = suffix_sum(actual)
    acc_pos_suf = suffix_sum(accepted_mask & actual)
    acc_neg_suf = suffix_sum(accepted_mask & ~actual)
    succ_suf = suffix_sum(accepted_mask & actual & warp_ok)

    idx = np.searchsorted(sorted_probs, thresholds, side="left")
    true_cnt = true_suf[idx]
    acc_pos_cnt = acc_pos_suf[idx]
    acc_neg_cnt = acc_neg_suf[idx]
    succ_cnt = succ_suf[idx]

    if positives > 0:
        presence_recall = true_cnt / positives
        correct_warp_coverage = succ_cnt / positives
        accepted_warp_coverage = acc_pos_cnt / positives
    else:
        presence_recall = np.zeros_like(thresholds)
        correct_warp_coverage = np.zeros_like(thresholds)
        accepted_warp_coverage = np.zeros_like(thresholds)
    negative_acceptance = (acc_neg_cnt / negatives) if negatives > 0 else np.zeros_like(thresholds)

    # A few accepted no-card photos are tolerated (2, or 3% of many): with dozens of hard negatives a hard
    # zero rejects every trained epoch, and the serving threshold is calibrated separately afterwards anyway.
    neg_limit = max(2, .03 * negatives) + 1e-9
    eligible_arr = ((positives > 0) & (presence_recall >= .9)
                    & ((negatives == 0) | (acc_neg_cnt <= neg_limit)))

    best_index = max(
        range(len(thresholds)),
        key=lambda i: (
            1 if eligible_arr[i] else 0,
            float(correct_warp_coverage[i]),
            float(accepted_warp_coverage[i]),
            -float(negative_acceptance[i]),
            float(presence_recall[i]),
            float(thresholds[i]),
        ),
    )
    threshold = float(thresholds[best_index])
    eligible = bool(eligible_arr[best_index])
    metrics = summarize(predictions, threshold, 0.)
    return {"presence_threshold": threshold, "constraints_met": eligible, "metrics": metrics}


def robust_geometry_error(predictions: Sequence[dict[str, Any]]) -> float | None:
    """Mean capped worst-corner error over positives; invalid geometry scores the cap.

    With only ~70 validation positives, pass/fail coverage counts move in 1.4%
    steps and swap checkpoints on single photos. This continuous score uses every
    photo's actual error, so ranking follows real accuracy rather than noise.
    """
    positive = [item for item in predictions if item["actual_present"]]
    if not positive:
        return None
    return float(np.mean([min(max(item["corner_errors"]), ROBUST_ERROR_CAP)
                          if item["corner_errors"] and item["quad_valid"] else ROBUST_ERROR_CAP
                          for item in positive]))


def checkpoint_operating_point(predictions: Sequence[dict[str, Any]]) -> dict[str, Any]:
    """Calibrate raw and EMA alike. Keep exploratory points explicit when infeasible."""
    report = calibration_report(predictions, selection=True)
    if not report["constraints_met"]:
        return {**selection_operating_point(predictions), "serving_constraints_met": False}
    return {"presence_threshold": report["presence_threshold"],
            "ambiguity_margin_threshold": report["ambiguity_margin_threshold"],
            "metrics": report["selected_metrics"], "constraints_met": True,
            "serving_constraints_met": report["raw_constraints_met"]}


def selection_key(predictions: Sequence[dict[str, Any]],
                  operating: dict[str, Any] | None = None) -> tuple:
    operating = operating if operating is not None else checkpoint_operating_point(predictions)
    metrics = operating["metrics"]
    robust = metrics["robust_geometry_error"]
    # With fewer than 20 positives, one photo changes coverage by over five points.
    geometry = -robust if robust is not None else -1e9
    return (bool(operating["constraints_met"]), bool(operating.get("serving_constraints_met")),
            geometry if metrics["positives"] < 20 else 0.,
            metrics["correct_warp_coverage"] or 0., -(metrics["negative_acceptance_rate"] or 0.),
            -(metrics["negative_false_positive_rate"] or 0.), geometry,
            metrics["all_four_within_4_percent"] or 0., metrics["orientation_accuracy"] or 0.)


def _legacy_calibrate(predictions: Sequence[dict[str, Any]]) -> tuple[float, bool]:
    if not any(item["actual_present"] for item in predictions) or not any(not item["actual_present"] for item in predictions):
        return 0.5, False
    best, selected = (-1., -1.), 0.5
    for threshold in sorted({0.5, *(item["presence_probability"] for item in predictions)}):
        metrics = summarize(predictions, threshold)
        precision, recall = metrics["presence_precision"] or 0, metrics["presence_recall"] or 0
        key = (recall if precision >= 0.99 else -1., precision)
        if key > best:
            best, selected = key, threshold
    return selected, best[0] >= 0


def calibration_report(predictions: Sequence[dict[str, Any]], *, selection: bool = False) -> dict[str, Any]:
    positives = sum(item["actual_present"] for item in predictions)
    negatives = len(predictions) - positives
    report = {"policy": "raw-and-accepted-false-positives, precision, recall, correct-warp-coverage",
              "maximum_raw_false_positive_rate": .01, "raw_constraints_met": False,
              "validation_positives": positives, "validation_negatives": negatives,
              "minimum_accepted_precision": .99, "maximum_negative_acceptance": .01,
              "provisional": negatives < 200, "candidates_evaluated": 0, "constraints_met": False,
              "presence_threshold": .5, "ambiguity_margin_threshold": 0.,
              "calibrated": False, "status": "missing_presence_class"}
    if not positives or not negatives:
        report["selected_metrics"] = summarize(predictions, .5, 0.)
        return report
    scores = sorted({float(item["presence_probability"]) for item in predictions})
    if any(not math.isfinite(score) or score < 0 or score > 1 for score in scores):
        raise ValueError("Calibration requires finite presence probabilities in [0, 1]")
    thresholds = sorted({.5, 0., 1., *scores, *((a + b) / 2 for a, b in zip(scores, scores[1:]))})
    margins = sorted({0., *(max(0., float(item.get("ambiguity_margin", 1e9))) for item in predictions)})
    margin_thresholds = sorted({0., *margins, *((a + b) / 2 for a, b in zip(margins, margins[1:]))})
    # Bin once. Suffix sums count every accepted pair without repeatedly multiplying
    # large dense matrices. Keep midpoint tie breaking for final serving calibration.
    if selection:
        thresholds, margin_thresholds = scores, margins
    report["candidates_evaluated"] = len(thresholds) * len(margin_thresholds)
    actual = np.array([bool(item["actual_present"]) for item in predictions])
    valid = np.array([bool(item["quad_valid"]) for item in predictions])
    warped = actual & np.array([item.get("warp_error") is not None and item["warp_error"] <= .03 for item in predictions])
    cols = np.searchsorted(thresholds, [p["presence_probability"] for p in predictions], side="right") - 1
    rows = np.searchsorted(margin_thresholds, [p.get("ambiguity_margin", math.inf) for p in predictions],
                           side="right") - 1
    valid &= rows >= 0

    def counts(mask):
        grid = np.zeros((len(margin_thresholds), len(thresholds)), dtype=np.int32)
        keep = mask & valid
        np.add.at(grid, (rows[keep], cols[keep]), 1)
        reverse = grid[::-1, ::-1]
        reverse.cumsum(axis=0, out=reverse)
        reverse.cumsum(axis=1, out=reverse)
        return grid

    accepted_positive = counts(actual)
    accepted = accepted_positive + counts(~actual)
    successful = counts(warped)
    pos = np.bincount(cols[actual], minlength=len(thresholds))[::-1].cumsum()[::-1]
    neg = np.bincount(cols[~actual], minlength=len(thresholds))[::-1].cumsum()[::-1]
    raw_ok = (neg <= .01 * negatives) & (pos >= .98 * positives) & (pos >= .99 * (pos + neg))
    eligible = ((accepted > 0) & (accepted_positive >= .99 * accepted)
                & (accepted - accepted_positive <= .01 * negatives))
    # Fall back to a post-geometry point if raw rejection would sacrifice recall.
    if (eligible & raw_ok).any():
        eligible &= raw_ok
        report["raw_constraints_met"] = True
    best, tied = None, []
    if eligible.any():
        # Coverage ratios share the denominator, so ranking (successful, accepted positive) counts ranks them too.
        key = np.where(eligible, successful.astype(np.int64) * (positives + 1) + accepted_positive, -1)
        rows, columns = np.nonzero(key == key.max())
        if selection:
            i = np.lexsort((-columns, accepted[rows, columns]))[0]
            presence, margin = thresholds[columns[i]], margin_thresholds[rows[i]]
            report.update(presence_threshold=presence, ambiguity_margin_threshold=margin,
                          calibrated=True, constraints_met=True, status="selected",
                          selected_metrics=summarize(predictions, presence, margin))
            return report
        tied = [(thresholds[column], margin_thresholds[row]) for row, column in zip(rows, columns)]
        best = (int(successful[rows[0], columns[0]]) / positives, int(accepted_positive[rows[0], columns[0]]) / positives)
    if best is not None:
        report["tied_candidates"] = len(tied)
        presence, margin = _middle_of_ties(predictions, tied, best)
        middle = summarize(predictions, presence, margin)
        if report["raw_constraints_met"] and (middle["negative_false_positive_rate"] > .01
                or middle["presence_recall"] < .98 or (middle["presence_precision"] or 0.) < .99):
            presence, margin = max(tied)
        report.update(presence_threshold=presence, ambiguity_margin_threshold=margin,
                      calibrated=True, constraints_met=True, status="selected")
    else:
        if selection:
            return report
        threshold, _ = _legacy_calibrate(predictions)
        report.update(presence_threshold=threshold, status="constraints_unmet_legacy_fallback")
    report["selected_metrics"] = summarize(predictions, report["presence_threshold"],
                                           report["ambiguity_margin_threshold"])
    return report


def _middle_of_ties(predictions: Sequence[dict[str, Any]], tied: Sequence[tuple[float, float]],
                    best: tuple[float, float]) -> tuple[float, float]:
    """The middle of the cutoffs that tie with `best` on validation (presence in logits).

    Every tied cutoff is equally good on validation, but the strictest sits just under the least confident validation
    card and turns away unseen cards that score a little lower (extractor-run-20261122: cutoff logit 10.36 where 7.28
    tied, 5 benchmark cards lost). Without a no-card photo that would get through, the low end is the best-scoring
    no-card photo's presence instead of 0.
    """
    strictest = max(tied)
    logit = lambda p: math.log(min(max(p, 1e-12), 1 - 1e-12) / (1 - min(max(p, 1e-12), 1 - 1e-12)))
    high = max(threshold for threshold, _ in tied)
    low = min(threshold for threshold, _ in tied)
    if low <= 0:
        low = min(high, max(item["presence_probability"] for item in predictions if not item["actual_present"]))
    presence = 1 / (1 + math.exp(-(logit(low) + logit(high)) / 2))
    margin = (min(margin for _, margin in tied) + strictest[1]) / 2
    # The tied cutoffs have formed a rectangle so far, so the middle ties too; when not, keep the strictest.
    metrics = summarize(predictions, presence, margin)
    if ((metrics["correct_warp_coverage"], metrics["accepted_warp_coverage"]) != best
            or (metrics["accepted_extraction_precision"] or 0) < .99 or metrics["negative_acceptance_rate"] > .01):
        return strictest
    return presence, margin


def calibrate(predictions: Sequence[dict[str, Any]]) -> tuple[float, bool]:
    report = calibration_report(predictions)
    return report["presence_threshold"], report["calibrated"]


def comparison_result(candidate: dict[str, Any], baseline: dict[str, Any]) -> dict[str, Any]:
    keys = ("mean_corner_error", "p95_corner_error", "all_four_within_4_percent",
            "correct_warp_coverage", "negative_acceptance_rate")
    if any(candidate[key] is None or baseline[key] is None for key in keys):
        return {"accuracy_improved": None, "reason": "required_validation_metrics_unavailable"}
    deltas = {key: candidate[key] - baseline[key] for key in keys}
    regressions = [key for key in ("mean_corner_error", "p95_corner_error", "negative_acceptance_rate")
                   if deltas[key] > 1e-12]
    return {"accuracy_improved": deltas["correct_warp_coverage"] > 1e-12 and not regressions,
            "metric_deltas": deltas, "regressions": regressions,
            "policy": "higher correct-warp coverage without worse mean/p95 corner error or negative acceptance"}


def _per_image(predictions: Sequence[dict[str, Any]]) -> dict[str, dict[str, float]]:
    rows = {}
    for item in predictions:
        if not item["actual_present"]:
            continue
        usable = bool(item["corner_errors"]) and item["quad_valid"]
        rows[item["sample_id"]] = {
            "mean_corner_error": float(np.mean(item["corner_errors"])) if usable else ROBUST_ERROR_CAP,
            "robust_geometry_error": min(max(item["corner_errors"]), ROBUST_ERROR_CAP) if usable else ROBUST_ERROR_CAP,
            "all_four_within_2_percent": float(usable and max(item["corner_errors"]) <= .02),
            "all_four_within_4_percent": float(usable and max(item["corner_errors"]) <= .04),
            "geometry_warp_success": float(item["warp_error"] is not None and item["warp_error"] <= .03),
        }
    return rows


def paired_bootstrap(candidate: Sequence[dict[str, Any]], baseline: Sequence[dict[str, Any]],
                     seed: int = 20260924) -> dict[str, Any]:
    """Paired image-level bootstrap of candidate-minus-baseline geometry metrics on the same photos.

    Small validation sets make single-number comparisons unreliable; the 95%
    interval says whether a difference is larger than photo-sampling noise.
    """
    left, right = _per_image(candidate), _per_image(baseline)
    shared = sorted(set(left) & set(right))
    if len(shared) < 5:
        return {"status": "insufficient_shared_positives", "shared_positives": len(shared)}
    rng = np.random.default_rng(seed)
    draws = rng.integers(0, len(shared), size=(BOOTSTRAP_SAMPLES, len(shared)))
    lower_is_better = {"mean_corner_error", "robust_geometry_error"}
    metrics = {}
    for key in left[shared[0]]:
        a = np.array([left[sample][key] for sample in shared])
        b = np.array([right[sample][key] for sample in shared])
        deltas = (a - b)[draws].mean(1)
        improved = deltas < 0 if key in lower_is_better else deltas > 0
        low, high = np.percentile(deltas, [2.5, 97.5])
        metrics[key] = {"candidate": float(a.mean()), "baseline": float(b.mean()), "delta": float((a - b).mean()),
                        "ci95": [float(low), float(high)], "probability_improved": float(improved.mean()),
                        "significant_improvement": bool(high < 0 if key in lower_is_better else low > 0),
                        "significant_regression": bool(low > 0 if key in lower_is_better else high < 0),
                        "direction": "lower-is-better" if key in lower_is_better else "higher-is-better"}
    return {"status": "compared", "shared_positives": len(shared), "bootstrap_samples": BOOTSTRAP_SAMPLES,
            "seed": seed, "metrics": metrics}


def failure_details(item: dict[str, Any], threshold: float, ambiguity_threshold: float = 0.) -> dict[str, Any]:
    present = item["presence_probability"] >= threshold
    ambiguity_valid = float(item.get("ambiguity_margin", 1e9)) >= ambiguity_threshold
    accepted = present and item["quad_valid"] and ambiguity_valid
    reasons = []
    if item["actual_present"]:
        if not present:
            reasons.append("confidence_rejection")
        if not item["quad_valid"]:
            reasons.append("invalid_geometry")
        elif not ambiguity_valid:
            reasons.append("ambiguous_geometry")
        if max(item["corner_errors"], default=math.inf) > .04:
            reasons.append("corner_tolerance_failure")
        if item["warp_error"] is None or item["warp_error"] > .03:
            reasons.append("warp_tolerance_failure")
    else:
        if present:
            reasons.append("presence_false_positive")
        if accepted:
            reasons.append("negative_accepted")
    return {**item, "presence_threshold": threshold, "ambiguity_margin_threshold": ambiguity_threshold,
            "presence_detected": present,
            "accepted": accepted, "failure_reasons": reasons}


def write_failures(output: Path, predictions: Sequence[dict[str, Any]], records: Sequence[ExtractionRecord],
                   root: Path, threshold: float, ambiguity_threshold: float = 0.,
                   *, model=None, config=None, device=None) -> None:
    lookup = {record.sample_id: record for record in records}
    detailed = (failure_details(item, threshold, ambiguity_threshold) for item in predictions)
    failures = sorted((item for item in detailed if item["failure_reasons"]), key=lambda item: (
        item["actual_present"] == (item["presence_probability"] >= threshold),
        -max(item["corner_errors"], default=0)))[:100]
    gallery = output / "diagnostics" / "failures"
    gallery.mkdir(parents=True, exist_ok=True)
    previews = []
    for index, item in enumerate(failures):
        record = lookup[item["sample_id"]]
        item["ground_truth_corners"] = record.corners
        item["image_path"] = record.image_path
        item["boundary_review_hint"] = None
        if record.corners and item["corner_errors"] and np.mean(item["corner_errors"]) >= .01:
            actual = np.array([[p["x"], p["y"]] for p in record.corners])
            predicted = np.array([[p["x"], p["y"]] for p in item["corners"]])
            radial = ((predicted - actual) * (actual - actual.mean(0))).sum(-1)
            if np.all(radial > 0) or np.all(radial < 0):
                item["boundary_review_hint"] = "Review physical card versus sleeve/inner-frame boundary; not an automatic label correction."
        if index >= 20:
            continue
        with Image.open(root / record.image_path) as source:
            image = source.convert("RGB")
        heatmaps = None
        if model is not None:
            from .extraction_diagnostics import write_corner_heatmaps
            heatmaps = write_corner_heatmaps(image, model, config, device, gallery,
                                            f"failure-{index:03d}-{record.sample_id[:12]}", record.corners)
            item["heatmaps"] = heatmaps
            emit("extraction_heatmap_progress", completed=index + 1, total=min(20, len(failures)))
        image.thumbnail((640, 640), Image.Resampling.BICUBIC)
        draw = ImageDraw.Draw(image)
        for points, color in ((item["corners"], (0, 220, 255)), (record.corners, (255, 90, 90))):
            if points:
                pixels = [(point["x"] * (image.width - 1), point["y"] * (image.height - 1)) for point in points]
                draw.line([*pixels, pixels[0]], fill=color, width=3)
                for number, (x, y) in enumerate(pixels, 1):
                    draw.text((max(0, min(image.width - 20, x)), max(0, min(image.height - 15, y))),
                              str(number), fill=color, stroke_width=1, stroke_fill="black")
        caption = Image.new("RGB", (image.width, image.height + 65), "black")
        caption.paste(image, (0, 65))
        ImageDraw.Draw(caption).text((4, 3),
            f"Cyan: prediction  Red: label (1 TL, 2 TR, 3 BR, 4 BL)\n"
            f"Presence {item['presence_probability']:.4f} / {threshold:.4f}  Accepted: {item['accepted']}\n"
            f"Ambiguity {item.get('ambiguity_margin', 1e9):.4f} / {ambiguity_threshold:.4f}\n"
            + ", ".join(item["failure_reasons"]), fill="white")
        name = f"failure-{index:03d}-{record.sample_id[:12]}.jpg"
        caption.save(gallery / name, quality=90)
        previews.append({"sample_id": record.sample_id, "preview": name,
                         "heatmaps": heatmaps,
                         "accepted": item["accepted"], "failure_reasons": item["failure_reasons"],
                         "boundary_review_hint": item["boundary_review_hint"]})
    _write_jsonl(output / "failures.jsonl", failures)
    _write_json(gallery / "index.json", {"failures": previews})


def evaluate(manifest: Path, checkpoint_path: Path, output: Path, device_name: str,
             batch_size: int, workers: int, cuda_index: int | None,
             baseline_checkpoint: Path | None = None, refiner_checkpoint: Path | None = None) -> dict[str, Any]:
    records, root, _ = read_manifest(manifest)
    device = _device(device_name, cuda_index)
    from concurrent.futures import ThreadPoolExecutor
    from .extraction_phone import phone_frame
    from .model import enable_cuda_tf32
    enable_cuda_tf32(device)
    eval_batch = max(batch_size, 128)
    checkpoint, model = _load_model(checkpoint_path, device)
    refiner, refiner_config = None, None
    if refiner_checkpoint is not None:
        from .extraction_refiner import load_refiner
        refiner_config, refiner = load_refiner(refiner_checkpoint, device)
        if refiner_config.get("manifest_sha256") != _sha256(manifest):
            raise ValueError("Corner refiner was trained on a different manifest snapshot")
    if checkpoint["dataset_version"] != records[0].dataset_version or (
            checkpoint.get("manifest_sha256") and checkpoint["manifest_sha256"] != _sha256(manifest)):
        raise ValueError("Evaluation manifest does not match the checkpoint training snapshot")
    validation = [item for item in records if item.source_kind == "real" and item.split == "validation"]
    test = [item for item in records if item.source_kind == "real" and item.split == "test"]
    # A completed locked evaluation is immutable for this exact checkpoint and manifest.
    identity = {"checkpoint_sha256": _sha256(checkpoint_path), "manifest_sha256": _sha256(manifest),
                "inference_pipeline": "phone-frame-480-nearest-grid-refiner-v1"}
    if refiner_checkpoint is not None:
        identity["refiner_sha256"] = _sha256(refiner_checkpoint)
    previous_path = output / "evaluation.json"
    if previous_path.exists():
        previous = json.loads(previous_path.read_text(encoding="utf-8"))
        if previous.get("evaluation_identity") != identity:
            raise ValueError("Evaluation output already belongs to a different checkpoint or manifest")
        for name in {"thresholds.json", "grouped-metrics.json", "extractor.pt", "failures.jsonl", *previous.get("artifact_checksums", {})}:
            artifact = output / name
            expected = previous.get("artifact_checksums", {}).get(name)
            if not artifact.is_file() or (expected and _sha256(artifact) != expected):
                raise ValueError(f"Completed evaluation artifact is missing or changed: {name}; restore the original run artifacts")
        return previous
    def _decode_phone_frames(subset: Sequence[ExtractionRecord]) -> dict[str, np.ndarray]:
        def _one(rec: ExtractionRecord) -> tuple[str, np.ndarray]:
            with Image.open(root / rec.image_path) as source:
                return rec.sample_id, phone_frame(source)
        if workers > 0 and len(subset) > 2:
            with ThreadPoolExecutor(max_workers=min(8, workers)) as pool:
                return dict(pool.map(_one, subset))
        return dict(_one(rec) for rec in subset)

    # Reuse refiner-validation-coarse.jsonl when it matches the exact checkpoint & manifest, else run coarse once.
    coarse_calibration = None
    cached_coarse_path = output / "refiner-validation-coarse.jsonl"
    cached_refiner_cfg = output / "refiner-config.json"
    if cached_coarse_path.is_file() and cached_refiner_cfg.is_file():
        try:
            ref_cfg = json.loads(cached_refiner_cfg.read_text(encoding="utf-8"))
            if (ref_cfg.get("coarse_checkpoint_sha256") == identity["checkpoint_sha256"]
                    and ref_cfg.get("manifest_sha256") == identity["manifest_sha256"]):
                loaded_coarse = [json.loads(line) for line in cached_coarse_path.read_text(encoding="utf-8").splitlines()
                                 if line.strip()]
                if [row["sample_id"] for row in loaded_coarse] == [rec.sample_id for rec in validation]:
                    coarse_calibration = loaded_coarse
        except (OSError, json.JSONDecodeError, KeyError):
            coarse_calibration = None
    if coarse_calibration is None:
        coarse_calibration = predict(model, validation, root, device, eval_batch, workers, checkpoint,
                                     "Real validation coarse-only ablation" if refiner is not None else "Real validation calibration")
    val_frame_cache: dict[str, np.ndarray] | None = None
    if refiner is not None:
        val_frame_cache = _decode_phone_frames(validation)
        calibration = refine_predictions(refiner, coarse_calibration, validation, root, device,
                                         frame_cache=val_frame_cache)
    else:
        calibration = coarse_calibration
    calibration_evidence = calibration_report(calibration)
    threshold = calibration_evidence["presence_threshold"]
    ambiguity_threshold = calibration_evidence.get("ambiguity_margin_threshold", 0.)
    calibrated = calibration_evidence["calibrated"]
    _write_json(output / "calibration.json", calibration_evidence)
    baseline_report = {"status": "not_available", "accuracy_improved": None,
                       "reason": "no_baseline_checkpoint" if baseline_checkpoint is None else
                                 "baseline_checkpoint_missing" if not baseline_checkpoint.is_file() else
                                 "no_real_validation_photos"}
    if baseline_checkpoint is not None and baseline_checkpoint.is_file() and validation:
        if baseline_checkpoint.resolve() == checkpoint_path.resolve():
            raise ValueError("Baseline must be a different preserved model, not the candidate")
        baseline_evaluation = baseline_checkpoint.parent / "evaluation.json"
        old_report = {}
        if baseline_evaluation.is_file():
            old_report = json.loads(baseline_evaluation.read_text(encoding="utf-8"))
            expected_hash = old_report.get("evaluation_identity", {}).get("checkpoint_sha256")
            if expected_hash and expected_hash != _sha256(baseline_checkpoint):
                raise ValueError("Preserved baseline checkpoint differs from its completed evaluation")
        old_config, old_model = _load_model(baseline_checkpoint, device)
        old_refiner, old_refiner_config, old_refiner_hash = None, None, None
        old_refiner_path = baseline_checkpoint.parent / "refiner.pt"
        expected_refiner_hash = old_report.get("evaluation_identity", {}).get("refiner_sha256")
        if expected_refiner_hash is None and old_report.get("refiner"):
            expected_refiner_hash = old_report["refiner"].get("sha256")
        if expected_refiner_hash and not old_refiner_path.is_file():
            raise ValueError("Preserved baseline corner refiner is missing; restore the original run artifacts")
        if old_refiner_path.is_file():
            from .extraction_refiner import load_refiner
            old_refiner_hash = _sha256(old_refiner_path)
            if expected_refiner_hash and expected_refiner_hash != old_refiner_hash:
                raise ValueError("Preserved baseline corner refiner differs from its completed evaluation")
            old_refiner_config, old_refiner = load_refiner(old_refiner_path, device)
            if old_refiner_config.get("model_version") != old_config["model_version"]:
                raise ValueError("Preserved baseline corner refiner belongs to a different model")
            if old_refiner_config.get("manifest_sha256") != old_config.get("manifest_sha256"):
                raise ValueError("Preserved baseline corner refiner was trained on a different manifest snapshot")
        old_coarse = predict(old_model, validation, root, device, eval_batch, workers, old_config,
                             "Baseline coarse-only on real validation")
        if val_frame_cache is None and (old_refiner is not None or refiner is not None):
            val_frame_cache = _decode_phone_frames(validation)
        # The primary comparison must include each run's own refiner; coarse-only remains an ablation.
        old_predictions = (refine_predictions(old_refiner, old_coarse, validation, root, device,
                                              frame_cache=val_frame_cache)
                           if old_refiner is not None else old_coarse)
        # The refiner only needs a coarse quad, so it can also be measured on top of the old extractor.
        old_refined = (refine_predictions(refiner, old_coarse, validation, root, device,
                                          frame_cache=val_frame_cache)
                       if refiner is not None else None)
        new_with_old_refiner = (refine_predictions(old_refiner, coarse_calibration, validation, root, device,
                                                   frame_cache=val_frame_cache)
                                if old_refiner is not None else None)
        new_with_old_calibration = (calibration_report(new_with_old_refiner)
                                    if new_with_old_refiner is not None else None)
        old_calibration = calibration_report(old_predictions)
        old_metrics = summarize(old_predictions, old_calibration["presence_threshold"],
                                old_calibration.get("ambiguity_margin_threshold", 0.))
        hashes = old_config.get("training_image_hashes")
        if old_refiner_config is not None:
            refiner_hashes = old_refiner_config.get("training_image_hashes")
            hashes = None if hashes is None or refiner_hashes is None else set(hashes) | set(refiner_hashes)
        overlap = None if hashes is None else sum(item.image_sha256 in hashes for item in validation)
        baseline_report = {"status": "compared", "model_version": old_config["model_version"],
            "comparison_schema_version": 2,
            "pipeline_policy": "Each extractor with its own preserved refiner, when present",
            "refiner_sha256": old_refiner_hash,
            "checkpoint_sha256": _sha256(baseline_checkpoint), "split": "validation",
            "candidate_model_version": checkpoint["model_version"],
            "candidate_checkpoint_sha256": identity["checkpoint_sha256"],
            "candidate_refiner_sha256": identity.get("refiner_sha256"),
            "manifest_sha256": identity["manifest_sha256"],
            "candidate_metrics_at_0_5": summarize(calibration),
            "candidate_metrics_at_serving_threshold": summarize(calibration, threshold, ambiguity_threshold),
            "orientation_metric": "best-cyclic-final-semantic-corner-order-on-valid-positive-quadrilaterals",
            "threshold_policy": "Both checkpoints calibrated independently on these same real validation photos",
            "selected_epoch": old_config.get("epoch"), "candidate_selected_epoch": checkpoint.get("epoch"),
            "metrics_at_0_5": summarize(old_predictions), "metrics_at_serving_threshold": old_metrics,
            "calibration": old_calibration, "training_overlap": "unknown" if overlap is None else overlap,
            "samples": [{"sample_id": item.sample_id, "previously_seen": None if hashes is None else item.image_sha256 in hashes}
                        for item in validation],
            **comparison_result(summarize(calibration, threshold, ambiguity_threshold), old_metrics),
            "paired_bootstrap": paired_bootstrap(calibration, old_predictions),
            "coarse_paired_bootstrap": paired_bootstrap(coarse_calibration, old_coarse),
            "coarse_baseline_metrics_at_0_5": summarize(old_coarse),
            "baseline_with_candidate_refiner": None if old_refined is None else {
                "metrics_at_0_5": summarize(old_refined),
                "paired_bootstrap_vs_baseline": paired_bootstrap(old_refined, old_predictions)},
            "candidate_with_baseline_refiner": None if new_with_old_refiner is None else {
                "refiner_sha256": old_refiner_hash,
                "metrics_at_0_5": summarize(new_with_old_refiner),
                "metrics_at_serving_threshold": summarize(new_with_old_refiner,
                    new_with_old_calibration["presence_threshold"], new_with_old_calibration["ambiguity_margin_threshold"]),
                "paired_bootstrap_vs_baseline": paired_bootstrap(new_with_old_refiner, old_predictions)},
            "warning": "Training membership is unknown or overlaps validation; comparison is diagnostic, not unbiased held-out evidence."
                       if overlap is None or overlap else None}
        if overlap is None or overlap:
            baseline_report["accuracy_improved"] = None
        del old_model, old_refiner
    _write_json(output / "baseline-comparison.json", baseline_report)
    emit("extraction_baseline_compared", **{key: baseline_report.get(key)
         for key in ("status", "reason", "model_version", "accuracy_improved", "training_overlap")})
    write_failures(output / "diagnostics" / "validation", calibration, validation, root, threshold,
                   ambiguity_threshold,
                   model=model, config=checkpoint, device=device)
    # All calibration/comparison decisions precede the locked-test prediction pass.
    coarse_test = predict(model, test, root, device, eval_batch, workers, checkpoint, "Locked real test")
    if refiner is not None and test:
        valid_test_ids = {item["sample_id"] for item in coarse_test if item["quad_valid"]}
        test_frame_cache = _decode_phone_frames([item for item in test if item.sample_id in valid_test_ids])
        predictions = refine_predictions(refiner, coarse_test, test, root, device, frame_cache=test_frame_cache)
    else:
        predictions = coarse_test
    metrics = summarize(predictions, threshold, ambiguity_threshold)
    # Per condition tag (a photo with several tags counts under each); untagged photos are "unlabeled".
    conditions = {}
    for condition in sorted({tag for item in predictions for tag in item["condition_tags"] or ["unlabeled"]}):
        subset = [item for item in predictions if condition in (item["condition_tags"] or ["unlabeled"])]
        conditions[condition] = {**summarize(subset, threshold, ambiguity_threshold),
                                 "source_groups": len({item["source_group"] for item in subset})}
    # Per capture session: a session the model never trained on shows how it does on new situations.
    sessions = {group: summarize([item for item in predictions if item["source_group"] == group], threshold,
                                 ambiguity_threshold)
                for group in sorted({item["source_group"] for item in predictions})}
    def at_least(key: str, limit: float) -> bool:
        return metrics[key] is not None and metrics[key] >= limit
    def at_most(key: str, limit: float) -> bool:
        return metrics[key] is not None and metrics[key] <= limit
    metric_gate = (at_least("presence_precision", .99) and at_least("presence_recall", .98)
                   and at_most("negative_false_positive_rate", .01) and at_most("mean_corner_error", .015)
                   and at_most("p95_corner_error", .04) and at_least("all_four_within_4_percent", .95)
                   and at_least("valid_predicted_quadrilateral_rate", .99) and at_least("accepted_warp_success", .97))
    coverage_gate = metrics["positives"] >= 200 and metrics["negatives"] >= 200 and len({item.source_group for item in test}) >= 5
    qualified = calibrated and metric_gate and coverage_gate
    # Tags are optional. Keep weak results on well-represented conditions visible for review.
    condition_warnings = []
    for tag, item in conditions.items():
        if tag == "unlabeled" or item["source_groups"] < 3 or not item["positives"]:
            continue
        if item["presence_recall"] < .95:
            condition_warnings.append(f"Recall on {tag} photos fell below 95%.")
        if item["accepted_warp_success"] is None:
            condition_warnings.append(f"No card crops were accepted for {tag} photos.")
        elif item["accepted_warp_success"] < .9:
            condition_warnings.append(f"Fewer than 90% of accepted crops succeeded on {tag} photos.")
    report = {"evaluation_schema_version": 8, "artifact_schema_version": checkpoint["artifact_schema_version"],
              "dataset_version": checkpoint["dataset_version"], "model_version": checkpoint["model_version"],
              "evaluation_identity": identity, "split": "test" if test else "unavailable",
              "development_only": not calibrated or not test, "validation_samples": len(validation),
              "test_samples": len(test), "metrics": metrics,
              "validation_metrics": summarize(calibration, threshold, ambiguity_threshold),
              "validation_at_0_5": summarize(calibration), "grouped_conditions": conditions,
              "test_sessions": sessions,
              "refiner": None if refiner is None else {
                  "architecture": refiner_config["architecture"], "sha256": identity["refiner_sha256"],
                  "selected_epoch": refiner_config.get("epoch"),
                  "coarse_only_validation_at_0_5": summarize(coarse_calibration),
                  "refined_vs_coarse_paired_bootstrap": paired_bootstrap(calibration, coarse_calibration)},
              "metric_contract": {"inference_pipeline": "phone-frame-480-nearest-grid-refiner-v1",
                                  "orientation_accuracy": "best-cyclic-final-semantic-corner-order",
                                  "orientation_population": "valid-positive-quadrilaterals"},
              "gates": {"metrics": metric_gate, "real_camera_coverage": coverage_gate},
              "qualified": qualified, "calibrated": calibrated,
              "calibration": calibration_evidence, "baseline_comparison": baseline_report,
              "test_usage": {"purpose": "locked regression check", "fresh_blind_qualification_claimed": False,
                             "note": "Prior supplied test failures were inspected during recipe design; they must not enter training."},
              "coverage_warnings": condition_warnings
                  + (["Insufficient independent locked-test photographs/groups."] if not coverage_gate else [])
                  + (["Calibration constraints unavailable or unmet; using a labeled fallback threshold."] if not calibrated else [])
                  + (["Calibration is provisional: fewer than 200 validation negatives."] if calibration_evidence["provisional"] else [])}
    validation_metrics = report["validation_metrics"]
    report["development_targets_met"] = all(validation_metrics[key] is not None and predicate(validation_metrics[key])
        for key, predicate in (("mean_corner_error", lambda value: value <= .03),
                               ("p95_corner_error", lambda value: value <= .08),
                               ("all_four_within_4_percent", lambda value: value >= .8),
                               ("correct_warp_coverage", lambda value: value >= .9)))
    promotion_targets = {"correct_warp_coverage": .70, "all_four_within_4_percent": .85,
                         "maximum_mean_corner_error": .03, "maximum_p95_corner_error": .06,
                         "maximum_accepted_negatives": 0}
    promotion_eligible = bool(test and metrics["correct_warp_coverage"] is not None
        and metrics["correct_warp_coverage"] >= promotion_targets["correct_warp_coverage"]
        and metrics["all_four_within_4_percent"] is not None
        and metrics["all_four_within_4_percent"] >= promotion_targets["all_four_within_4_percent"]
        and metrics["mean_corner_error"] is not None and metrics["mean_corner_error"] <= .03
        and metrics["p95_corner_error"] is not None and metrics["p95_corner_error"] <= .06
        and metrics["accepted"] - metrics["accepted_positive"] == 0)
    report["promotion"] = {"eligible": promotion_eligible, "targets": promotion_targets,
                           "purpose": "development regression protection, not blind qualification",
                           "previous_preview_preserved_when_ineligible": True}
    synthetic = [item for item in records if item.source_kind != "real" and item.split == "test"]
    synthetic_predictions = predict(model, synthetic, root, device, batch_size, workers, checkpoint, "Separate synthetic test",
                                    refiner=refiner)
    report["synthetic_metrics"] = summarize(synthetic_predictions, threshold, ambiguity_threshold)
    thresholds = {"threshold_schema_version": 4, "artifact_schema_version": checkpoint["artifact_schema_version"],
                  "inference_pipeline": "phone-frame-480-nearest-grid-refiner-v1",
                  "dataset_version": checkpoint["dataset_version"], "model_version": checkpoint["model_version"],
                  "presence_threshold": threshold, "ambiguity_margin_threshold": ambiguity_threshold,
                  "calibrated": calibrated, "minimum_area": .0025,
                  "calibration_provisional": calibration_evidence["provisional"],
                  "calibration_status": calibration_evidence["status"],
                  "corner_order": list(CORNER_ORDER)}
    _write_json(output / "thresholds.json", thresholds)
    _write_json(output / "grouped-metrics.json", {"capture_conditions": conditions,
        "condition_tags": {tag: summarize([item for item in predictions if tag in item["condition_tags"]], threshold,
                                           ambiguity_threshold)
                           for tag in sorted({tag for item in predictions for tag in item["condition_tags"]})},
        "source_kinds": {kind: summarize([item for item in [*predictions, *synthetic_predictions]
                                          if item["source_kind"] == kind], threshold, ambiguity_threshold)
                         for kind in sorted({item["source_kind"] for item in [*predictions, *synthetic_predictions]})}})
    write_failures(output, predictions, test, root, threshold, ambiguity_threshold,
                   model=model, config=checkpoint, device=device)
    compact = {key: checkpoint[key] for key in ("artifact_schema_version", "dataset_version", "model_version",
               "architecture", "input_size", "corner_order")}
    compact.update({key: checkpoint[key] for key in ("heatmap_size", "decoder_channels", "decoder_policy",
                                                     "corner_anchor_policy", "offset_range")
                    if key in checkpoint})
    compact.update(normalization_mean=checkpoint.get("normalization_mean", NORMALIZE_MEAN),
                   normalization_std=checkpoint.get("normalization_std", NORMALIZE_STD), model_state=model.state_dict(),
                   training_recipe_version=checkpoint.get("training_recipe_version"),
                   coordinate_transform=checkpoint.get("coordinate_transform", LEGACY_COORDINATE_TRANSFORM),
                   target_boundary=checkpoint.get("target_boundary", "physical-card-excluding-sleeve"),
                   selected_weight_source=checkpoint.get("selected_weight_source", "raw"))
    _atomic_torch_save(compact, output / "extractor.pt")
    compact_config, compact_model = _load_model(output / "extractor.pt", device)
    parity_records = validation[:1] or test[:1]
    if parity_records:
        original = predict(model, parity_records, root, device, 1, 0, checkpoint)
        reloaded = predict(compact_model, parity_records, root, device, 1, 0, compact_config)
        parity = (np.allclose([[value for point in item["corners"] for value in point.values()] for item in original],
                              [[value for point in item["corners"] for value in point.values()] for item in reloaded], atol=1e-6)
                  and np.allclose([item["presence_probability"] for item in original],
                                  [item["presence_probability"] for item in reloaded], atol=1e-6))
        if not parity:
            raise RuntimeError("Compact extractor reload changed inference output")
    else:
        parity = True
    report["compact_reload_parity"] = parity
    report["artifact_checksums"] = {name: _sha256(output / name)
        for name in ("thresholds.json", "grouped-metrics.json", "extractor.pt", "failures.jsonl", "calibration.json", "baseline-comparison.json")}
    _write_json(output / "evaluation.json", report)
    emit("extraction_evaluated", qualified=qualified, split=report["split"], **metrics)
    return report
