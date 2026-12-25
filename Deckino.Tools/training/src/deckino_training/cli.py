from __future__ import annotations

import argparse
from pathlib import Path
from typing import Sequence

import torch

from . import artwork, commands, extraction
from .events import emit, fail


def build_parser() -> argparse.ArgumentParser:
    from .set_identifier import RECIPES

    parser = argparse.ArgumentParser(prog="deckino-training")
    subparsers = parser.add_subparsers(dest="command", required=True)

    doctor_parser = subparsers.add_parser(
        "doctor", help="Report native Windows CUDA readiness"
    )
    doctor_parser.add_argument("--require-cuda", action="store_true")
    doctor_parser.add_argument("--expected-device")
    doctor_parser.add_argument("--minimum-vram-mb", type=int, default=6000)

    subparsers.add_parser("cache-backbone", help="Cache pretrained MobileNetV3 weights")

    smoke_parser = subparsers.add_parser(
        "accelerator-smoke", help="Run the production network CUDA gate"
    )
    smoke_parser.add_argument("--manifest", type=Path, required=True)
    smoke_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="cuda")
    smoke_parser.add_argument("--batch-size", type=int, default=64)
    smoke_parser.add_argument("--embedding-dim", type=int, default=512)
    smoke_parser.add_argument("--steps", type=int, default=2)
    smoke_parser.add_argument("--cuda-device-index", type=int)

    prepare_parser = subparsers.add_parser("prepare", help="Validate and index a versioned dataset")
    prepare_parser.add_argument("--data-root", type=Path, required=True)
    prepare_parser.add_argument("--dataset-version", required=True)
    prepare_parser.add_argument("--max-classes", type=int)

    artwork_prepare_parser = subparsers.add_parser(
        "prepare-artwork", help="Build the schema-v5 artwork identity manifest"
    )
    artwork_prepare_parser.add_argument("--data-root", type=Path, required=True)
    artwork_prepare_parser.add_argument("--dataset-version", required=True)

    index_parser = subparsers.add_parser(
        "build-index", help="Embed the artwork catalog into a prototype index"
    )
    index_parser.add_argument("--manifest", type=Path, required=True)
    index_parser.add_argument("--checkpoint", type=Path, required=True)
    index_parser.add_argument("--output-root", type=Path, required=True)
    index_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    index_parser.add_argument("--batch-size", type=int, default=32)
    index_parser.add_argument("--cuda-device-index", type=int)
    index_parser.add_argument("--workers", type=int, default=0)

    index_evaluate_parser = subparsers.add_parser(
        "evaluate-index", help="Evaluate and calibrate oracle-collapsed artwork retrieval"
    )
    index_evaluate_parser.add_argument("--manifest", type=Path, required=True)
    index_evaluate_parser.add_argument("--checkpoint", type=Path, required=True)
    index_evaluate_parser.add_argument("--index-root", type=Path, required=True)
    index_evaluate_parser.add_argument("--output", type=Path, required=True)
    index_evaluate_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    index_evaluate_parser.add_argument("--batch-size", type=int, default=64)
    index_evaluate_parser.add_argument("--cuda-device-index", type=int)
    index_evaluate_parser.add_argument("--workers", type=int, default=0)

    index_recognize_parser = subparsers.add_parser(
        "recognize-index", help="Recognize one artwork with the prototype index"
    )
    index_recognize_parser.add_argument("--checkpoint", type=Path, required=True)
    index_recognize_parser.add_argument("--index-root", type=Path, required=True)
    index_recognize_parser.add_argument("--image", type=Path, action="append", required=True)
    index_recognize_parser.add_argument("--thresholds", type=Path, required=True)
    index_recognize_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    index_recognize_parser.add_argument("--cuda-device-index", type=int)

    artwork_mobile_parser = subparsers.add_parser(
        "export-artwork-mobile",
        help="Export the artwork embedding (ONNX) and packed prototype index for the app; CPU only",
    )
    artwork_mobile_parser.add_argument("--artifacts-root", type=Path, required=True)
    artwork_mobile_parser.add_argument("--output", type=Path,
                                       help="Default: <training>/mobile/artwork/<model-version>")
    artwork_mobile_parser.add_argument("--model-version",
                                       help="Default: current-artwork.json, else the newest artifact with an index")
    artwork_mobile_parser.add_argument("--index-dtype", choices=("float16", "int8", "float32"), default="float16")
    artwork_mobile_parser.add_argument("--app-score-threshold", type=float, default=None,
                                       help="Score floor the app applies to camera crops (default 0.5, provisional)")
    artwork_mobile_parser.add_argument("--app-margin-threshold", type=float, default=None)

    artwork_probe_parser = subparsers.add_parser(
        "probe-artwork-camera",
        help="Replay the phone's artwork recognition on the annotated camera photos; writes a report",
    )
    artwork_probe_parser.add_argument("--training-root", type=Path, required=True,
                                      help="The data/training folder with artifacts/, mobile/ and camera/imports/")
    artwork_probe_parser.add_argument("--model-version", help="Default: current-artwork.json")
    artwork_probe_parser.add_argument("--output", type=Path,
                                      help="Default: <training>/artifacts/<model-version>/camera-probe")
    artwork_probe_parser.add_argument("--limit", type=int)

    identity_suggestions_parser = subparsers.add_parser(
        "card-identity-worker",
        help="Keep the current artwork model loaded and return card guesses for camera photos over JSONL",
    )
    identity_suggestions_parser.add_argument("--training-root", type=Path, required=True)
    identity_suggestions_parser.add_argument("--model-version", help="Default: current-artwork.json")

    verify_labels_parser = subparsers.add_parser(
        "verify-identity-labels",
        help="Read each labelled camera photo's card title and list labels it clearly contradicts",
    )
    verify_labels_parser.add_argument("--training-root", type=Path, required=True)
    verify_labels_parser.add_argument("--database", type=Path, required=True, help="The Toolbox's deckino.db")
    verify_labels_parser.add_argument("--output", type=Path, required=True)

    benchmark_parser = subparsers.add_parser(
        "score-benchmark",
        help="Score an extractor and an artwork model on the benchmark photos, replaying the phone app",
    )
    benchmark_parser.add_argument("--training-root", type=Path, required=True)
    benchmark_parser.add_argument("--database", type=Path, required=True, help="The Toolbox's deckino.db")
    benchmark_parser.add_argument("--extractor", required=True, help="Extractor version under mobile/extractor")
    benchmark_parser.add_argument("--artwork", required=True, help="Artwork version under mobile/artwork")
    benchmark_parser.add_argument("--output", type=Path, required=True)
    benchmark_parser.add_argument("--benchmark-root", type=Path, help="Default: <training>/camera/benchmark")

    set_benchmark_parser = subparsers.add_parser(
        "score-set-benchmark", help="Score a set model on the benchmark photos whose printing was checked")
    set_benchmark_parser.add_argument("--training-root", type=Path, required=True)
    set_benchmark_parser.add_argument("--set", dest="set_version", required=True, help="Set run under artifacts")
    set_benchmark_parser.add_argument("--output", type=Path, required=True)
    set_benchmark_parser.add_argument("--final", action="store_true",
                                      help="Use only the frozen final benchmark after model selection")
    set_benchmark_parser.add_argument("--benchmark-root", type=Path, help="Default: <training>/camera/benchmark")

    title_reader_parser = subparsers.add_parser(
        "export-title-reader",
        help="Write the app's title reader: the model, its characters, shared constants and a parity fixture",
    )
    title_reader_parser.add_argument("--training-root", type=Path, required=True)
    title_reader_parser.add_argument("--output-dir", type=Path, required=True)

    artwork_train_parser = subparsers.add_parser(
        "train-artwork", help="Train the schema-v5 paired-view artwork embedding fallback"
    )
    artwork_train_parser.add_argument("--manifest", type=Path, required=True)
    artwork_train_parser.add_argument("--artifacts-root", type=Path, required=True)
    artwork_train_parser.add_argument("--model-version", required=True)
    artwork_train_parser.add_argument("--epochs", type=int, default=30)
    artwork_train_parser.add_argument("--batch-size", type=int, default=64)
    artwork_train_parser.add_argument("--learning-rate", type=float, default=3e-4)
    artwork_train_parser.add_argument("--workers", type=int, default=4)
    artwork_train_parser.add_argument("--embedding-dim", type=int, default=512)
    artwork_train_parser.add_argument("--pretrained", action="store_true")
    artwork_train_parser.add_argument("--resume", type=Path)
    artwork_train_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    artwork_train_parser.add_argument("--seed", type=int, default=20260823)
    artwork_train_parser.add_argument("--cuda-device-index", type=int)
    artwork_train_parser.add_argument("--augmentation", choices=("legacy", "camera-v1", "camera-real-v1"),
                                      default="camera-real-v1",
                                      help="Training-view recipe; camera-v1 adds phone-camera degradations, "
                                           "camera-real-v1 also trains on the labelled camera photos")

    augmentation_preview_parser = subparsers.add_parser(
        "preview-artwork-augmentation",
        help="Contact sheet and statistics comparing training views with real camera crops",
    )
    augmentation_preview_parser.add_argument("--data-root", type=Path, required=True,
                                             help="The Deckino data folder (cards/ and training/)")
    augmentation_preview_parser.add_argument("--output", type=Path, required=True)
    augmentation_preview_parser.add_argument("--recipe", choices=("legacy", "camera-v1"), default="camera-v1")
    augmentation_preview_parser.add_argument("--artworks", type=int, default=24)
    augmentation_preview_parser.add_argument("--views", type=int, default=6)
    augmentation_preview_parser.add_argument("--seed", type=int, default=20260929)

    camera_parser = subparsers.add_parser(
        "prepare-camera", help="Validate and copy the labeled Android camera set"
    )
    camera_parser.add_argument("--input-root", type=Path, required=True)
    camera_parser.add_argument("--output-root", type=Path, required=True)
    camera_parser.add_argument("--dataset-manifest", type=Path, required=True)
    camera_parser.add_argument("--camera-version", required=True)

    train_parser = subparsers.add_parser("train", help="Train a MobileNetV3 ArcFace model")
    train_parser.add_argument("--manifest", type=Path, required=True)
    train_parser.add_argument("--artifacts-root", type=Path, required=True)
    train_parser.add_argument("--model-version", required=True)
    train_parser.add_argument("--epochs", type=int, default=20)
    train_parser.add_argument("--batch-size", type=int, default=64)
    train_parser.add_argument("--learning-rate", type=float, default=3e-4)
    train_parser.add_argument("--workers", type=int, default=4)
    train_parser.add_argument("--embedding-dim", type=int, default=512)
    train_parser.add_argument("--pretrained", action="store_true")
    train_parser.add_argument("--resume", type=Path)
    train_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    train_parser.add_argument("--max-batches", type=int, help=argparse.SUPPRESS)
    train_parser.add_argument("--seed", type=int, default=0)
    train_parser.add_argument("--cuda-device-index", type=int)

    evaluate_parser = subparsers.add_parser("evaluate", help="Evaluate a held-out simulated-camera split")
    evaluate_parser.add_argument("--manifest", type=Path, required=True)
    evaluate_parser.add_argument("--checkpoint", type=Path, required=True)
    evaluate_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    evaluate_parser.add_argument("--batch-size", type=int, default=64)
    evaluate_parser.add_argument("--workers", type=int, default=4)
    evaluate_parser.add_argument("--camera-manifest", type=Path)
    evaluate_parser.add_argument("--comparison-checkpoint", type=Path)
    evaluate_parser.add_argument("--cuda-device-index", type=int)

    recognize_parser = subparsers.add_parser("recognize", help="Recognize one saved card-art image")
    recognize_parser.add_argument("--checkpoint", type=Path, required=True)
    recognize_parser.add_argument("--image", type=Path, required=True)
    recognize_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    recognize_parser.add_argument("--score-threshold", type=float)
    recognize_parser.add_argument("--margin-threshold", type=float)
    recognize_parser.add_argument(
        "--input-kind",
        choices=("auto", "card", "art"),
        default="auto",
        help="Treat the image as a full aligned card, an art crop, or infer from aspect ratio",
    )
    recognize_parser.add_argument("--cuda-device-index", type=int)

    extraction_inspect_parser = subparsers.add_parser(
        "inspect-extraction-dataset", help="Inspect an unknown corner-dataset format without importing it"
    )
    extraction_inspect_parser.add_argument("--input-root", type=Path, required=True)
    extraction_inspect_parser.add_argument("--output", type=Path, required=True)

    extraction_prepare_parser = subparsers.add_parser(
        "prepare-extraction", help="Build the versioned four-corner extraction manifest"
    )
    extraction_prepare_parser.add_argument("--data-root", type=Path, required=True)
    extraction_prepare_parser.add_argument("--dataset-version", required=True)
    extraction_prepare_parser.add_argument("--seed", type=int, default=20260824)
    extraction_prepare_parser.add_argument(
        "--include-synthetic", action="store_true",
        help="Include generated card/negative scenes and extraction background assets (default: annotated imports only)",
    )
    extraction_prepare_parser.add_argument("--synthetic-per-card", type=int, default=4)
    extraction_prepare_parser.add_argument("--max-full-cards", type=int, default=5000)

    extraction_smoke_parser = subparsers.add_parser(
        "extraction-smoke", help="Run the 320 px geometry extractor CUDA forward/backward gate"
    )
    extraction_smoke_parser.add_argument("--manifest", type=Path, required=True)
    extraction_smoke_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="cuda")
    extraction_smoke_parser.add_argument("--batch-size", type=int, default=32)
    extraction_smoke_parser.add_argument("--steps", type=int, default=2)
    extraction_smoke_parser.add_argument("--cuda-device-index", type=int)

    extraction_train_parser = subparsers.add_parser(
        "train-extraction", help="Train or resume the MobileNetV3 semantic geometry recipe 11 extractor"
    )
    extraction_train_parser.add_argument("--manifest", type=Path, required=True)
    extraction_train_parser.add_argument("--artifacts-root", type=Path, required=True)
    extraction_train_parser.add_argument("--model-version", required=True)
    extraction_train_parser.add_argument("--epochs", type=int, default=150)
    extraction_train_parser.add_argument("--batch-size", type=int, default=32)
    extraction_train_parser.add_argument("--learning-rate", type=float, default=3e-4)
    extraction_train_parser.add_argument("--workers", type=int, default=4)
    extraction_train_parser.add_argument("--pretrained", action="store_true")
    extraction_train_parser.add_argument("--resume", type=Path)
    extraction_train_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    extraction_train_parser.add_argument("--seed", type=int, default=20260824)
    extraction_train_parser.add_argument("--cuda-device-index", type=int)
    extraction_train_parser.add_argument("--max-batches", type=int, help=argparse.SUPPRESS)

    learning_parser = subparsers.add_parser("extraction-learning-check", help="Prove real-photo learning and checkpoint inference parity")
    learning_parser.add_argument("--manifest", type=Path, required=True)
    learning_parser.add_argument("--artifacts-root", type=Path, required=True)
    learning_parser.add_argument("--model-version", required=True)
    learning_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="cuda")
    learning_parser.add_argument("--cuda-device-index", type=int)
    learning_parser.add_argument("--batch-size", type=int, default=32)
    learning_parser.add_argument("--workers", type=int, default=4)
    learning_parser.add_argument("--seed", type=int, default=20260824)

    extraction_evaluate_parser = subparsers.add_parser(
        "evaluate-extraction", help="Calibrate and evaluate extraction geometry"
    )
    extraction_evaluate_parser.add_argument("--manifest", type=Path, required=True)
    extraction_evaluate_parser.add_argument("--checkpoint", type=Path, required=True)
    extraction_evaluate_parser.add_argument("--output-root", type=Path, required=True)
    extraction_evaluate_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    extraction_evaluate_parser.add_argument("--batch-size", type=int, default=32)
    extraction_evaluate_parser.add_argument("--workers", type=int, default=4)
    extraction_evaluate_parser.add_argument("--cuda-device-index", type=int)
    extraction_evaluate_parser.add_argument("--baseline-checkpoint", type=Path)
    extraction_evaluate_parser.add_argument("--refiner", type=Path,
                                            help="Full-resolution corner refiner applied after the extractor")

    extraction_refiner_parser = subparsers.add_parser(
        "train-extraction-refiner", help="Train the full-resolution second-stage corner refiner"
    )
    extraction_refiner_parser.add_argument("--coarse-checkpoint", type=Path,
                                           help="Selected extractor for actual phone-path validation; defaults to the run best.pt")
    extraction_refiner_parser.add_argument("--manifest", type=Path, required=True)
    extraction_refiner_parser.add_argument("--artifacts-root", type=Path, required=True)
    extraction_refiner_parser.add_argument("--model-version", required=True)
    extraction_refiner_parser.add_argument("--epochs", type=int, default=60)
    extraction_refiner_parser.add_argument("--batch-size", type=int, default=32,
                                           help="Photographs per batch; each contributes four corner crops")
    extraction_refiner_parser.add_argument("--learning-rate", type=float, default=1e-3)
    extraction_refiner_parser.add_argument("--workers", type=int, default=4)
    extraction_refiner_parser.add_argument("--pretrained", action="store_true")
    extraction_refiner_parser.add_argument("--resume", type=Path)
    extraction_refiner_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    extraction_refiner_parser.add_argument("--seed", type=int, default=20260824)
    extraction_refiner_parser.add_argument("--cuda-device-index", type=int)
    extraction_refiner_parser.add_argument("--max-batches", type=int, help=argparse.SUPPRESS)

    extraction_audit_parser = subparsers.add_parser(
        "audit-extraction-labels",
        help="Rank corner annotations that disagree with the refined edge-intersection corners (read-only)",
    )
    extraction_audit_parser.add_argument("--manifest", type=Path, required=True)
    extraction_audit_parser.add_argument("--checkpoint", type=Path, required=True)
    extraction_audit_parser.add_argument("--refiner", type=Path, required=True)
    extraction_audit_parser.add_argument("--output-root", type=Path, required=True)
    extraction_audit_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    extraction_audit_parser.add_argument("--cuda-device-index", type=int)

    extraction_rectify_parser = subparsers.add_parser(
        "rectify-extraction", help="Run extraction diagnostics and write a perspective-corrected preview"
    )
    extraction_rectify_parser.add_argument("--checkpoint", type=Path, required=True)
    extraction_rectify_parser.add_argument("--thresholds", type=Path, required=True)
    extraction_rectify_parser.add_argument("--image", type=Path, required=True)
    extraction_rectify_parser.add_argument("--output-root", type=Path, required=True)
    extraction_rectify_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    extraction_rectify_parser.add_argument("--cuda-device-index", type=int)
    extraction_rectify_parser.add_argument("--refiner", type=Path)

    extraction_suggestion_parser = subparsers.add_parser(
        "extraction-suggestion-worker",
        help="Keep an extraction model loaded and return annotation corner suggestions over JSONL",
    )
    extraction_suggestion_parser.add_argument("--checkpoint", type=Path, required=True)
    extraction_suggestion_parser.add_argument("--thresholds", type=Path, required=True)
    extraction_suggestion_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="cpu")
    extraction_suggestion_parser.add_argument("--cuda-device-index", type=int)
    extraction_suggestion_parser.add_argument("--refiner", type=Path)

    extraction_mobile_parser = subparsers.add_parser(
        "export-extraction-mobile",
        help="Export the extractor to ONNX (and TFLite when the converter is installed)",
    )
    extraction_mobile_parser.add_argument("--artifacts-root", type=Path, required=True)
    extraction_mobile_parser.add_argument("--output", type=Path, required=True)
    extraction_mobile_parser.add_argument("--model-version")
    extraction_mobile_parser.add_argument("--checkpoint", type=Path)
    extraction_mobile_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="cpu")

    dashboard = subparsers.add_parser("set-dashboard", help="Inspect real training photos without starting a run")
    dashboard.add_argument("--data-root", type=Path, required=True)
    dashboard.add_argument("--model-version")

    set_train_parser = subparsers.add_parser(
        "train-set", help="Train the set identifier on printings sharing an artwork")
    set_train_parser.add_argument("--recipe", choices=RECIPES,
                                  help="Defaults to baseline for new runs and the saved recipe for resumes")
    set_train_parser.add_argument("--data-root", type=Path, required=True)
    set_train_parser.add_argument("--artifacts-root", type=Path, required=True)
    set_train_parser.add_argument("--model-version", required=True)
    set_train_parser.add_argument("--epochs", type=int, default=20)
    set_train_parser.add_argument("--batch-size", type=int, default=64, help="Images per step, two views each")
    set_train_parser.add_argument("--learning-rate", type=float, default=3e-4)
    set_train_parser.add_argument("--workers", type=int, default=4)
    set_train_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    set_train_parser.add_argument("--cuda-device-index", type=int)
    set_train_parser.add_argument("--seed", type=int, default=20261129)
    set_train_parser.add_argument("--resume", type=Path)
    set_train_parser.add_argument("--early-stop", action="store_true",
                                  help="Stop after five epochs without validation improvement, from epoch 12")

    set_evaluate_parser = subparsers.add_parser(
        "evaluate-set", help="Embed every printing and score the set identifier on scans, held-out and benchmark photos")
    set_evaluate_parser.add_argument("--data-root", type=Path, required=True)
    set_evaluate_parser.add_argument("--checkpoint", type=Path, required=True)
    set_evaluate_parser.add_argument("--output", type=Path, required=True)
    set_evaluate_parser.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    set_evaluate_parser.add_argument("--cuda-device-index", type=int)
    set_evaluate_parser.add_argument("--batch-size", type=int, default=64)
    set_evaluate_parser.add_argument("--workers", type=int, default=0)

    set_export_parser = subparsers.add_parser("export-set", help="Write printing.onnx beside a set checkpoint")
    set_export_parser.add_argument("--checkpoint", type=Path, required=True)

    set_worker_parser = subparsers.add_parser(
        "set-suggestion-worker", help="Keep the current set model loaded and rank candidate printings over JSONL")
    set_worker_parser.add_argument("--training-root", type=Path, required=True)
    set_worker_parser.add_argument("--model-version", help="Default: current-set.json")
    return parser


def run(arguments: argparse.Namespace) -> int:
    if arguments.command == "doctor":
        return commands.doctor(
            arguments.require_cuda,
            arguments.expected_device,
            arguments.minimum_vram_mb,
        )
    if arguments.command == "cache-backbone":
        return commands.cache_backbone()
    if arguments.command == "accelerator-smoke":
        return commands.accelerator_smoke(
            arguments.manifest,
            arguments.device,
            arguments.batch_size,
            arguments.embedding_dim,
            arguments.steps,
            arguments.cuda_device_index,
        )
    if arguments.command == "prepare":
        return commands.prepare(
            arguments.data_root,
            arguments.dataset_version,
            arguments.max_classes,
        )
    if arguments.command == "prepare-artwork":
        artwork.prepare_artwork_dataset(arguments.data_root, arguments.dataset_version)
        return 0
    if arguments.command == "build-index":
        artwork.build_index(
            arguments.manifest,
            arguments.checkpoint,
            arguments.output_root,
            arguments.device,
            arguments.batch_size,
            arguments.cuda_device_index,
            arguments.workers,
        )
        return 0
    if arguments.command == "evaluate-index":
        artwork.evaluate_index(
            arguments.manifest,
            arguments.checkpoint,
            arguments.index_root,
            arguments.output,
            arguments.device,
            arguments.batch_size,
            arguments.cuda_device_index,
            arguments.workers,
        )
        return 0
    if arguments.command == "recognize-index":
        image_arg = arguments.image[0] if len(arguments.image) == 1 else arguments.image
        artwork.recognize_index(
            arguments.checkpoint,
            arguments.index_root,
            image_arg,
            arguments.thresholds,
            arguments.device,
            arguments.cuda_device_index,
        )
        return 0
    if arguments.command == "export-artwork-mobile":
        from .artwork_mobile import export_artwork_mobile
        from .artwork_mobile import APP_MARGIN_THRESHOLD, APP_SCORE_THRESHOLD
        export_artwork_mobile(arguments.artifacts_root, arguments.output, arguments.model_version,
                              arguments.index_dtype,
                              app_score_threshold=APP_SCORE_THRESHOLD if arguments.app_score_threshold is None
                              else arguments.app_score_threshold,
                              app_margin_threshold=APP_MARGIN_THRESHOLD if arguments.app_margin_threshold is None
                              else arguments.app_margin_threshold)
        return 0
    if arguments.command == "probe-artwork-camera":
        from .artwork_camera_probe import probe_artwork_camera
        probe_artwork_camera(arguments.training_root, arguments.model_version, arguments.output, arguments.limit)
        return 0
    if arguments.command == "card-identity-worker":
        from .identity_suggestions import run_identity_worker
        return run_identity_worker(arguments.training_root, arguments.model_version)
    if arguments.command == "set-dashboard":
        from .set_dashboard import dashboard
        emit("set_dashboard", **dashboard(arguments.data_root, arguments.model_version))
        return 0
    if arguments.command == "train-set":
        from .set_identifier import train_set
        train_set(arguments.data_root, arguments.artifacts_root, arguments.model_version, arguments.epochs,
                  arguments.batch_size, arguments.learning_rate, arguments.workers, arguments.device,
                  arguments.cuda_device_index, arguments.seed, arguments.resume, arguments.recipe, arguments.early_stop)
        return 0
    if arguments.command == "evaluate-set":
        from .set_identifier import evaluate_set
        evaluate_set(arguments.data_root, arguments.checkpoint, arguments.output, arguments.device,
                     arguments.cuda_device_index, arguments.batch_size, arguments.workers)
        return 0
    if arguments.command == "export-set":
        from .set_identifier import export_set
        export_set(arguments.checkpoint)
        return 0
    if arguments.command == "set-suggestion-worker":
        from .set_identifier import run_set_worker
        return run_set_worker(arguments.training_root, arguments.model_version)
    if arguments.command == "export-title-reader":
        from .title_ocr import export_title_reader
        export_title_reader(arguments.training_root, arguments.output_dir)
        return 0
    if arguments.command == "verify-identity-labels":
        from .title_ocr import verify_identity_labels
        verify_identity_labels(arguments.training_root, arguments.database, arguments.output)
        return 0
    if arguments.command == "score-benchmark":
        from .benchmark_scoring import score_benchmark
        score_benchmark(arguments.training_root, arguments.database, arguments.extractor, arguments.artwork,
                        arguments.output, arguments.benchmark_root)
        return 0
    if arguments.command == "score-set-benchmark":
        from .set_identifier import score_set_benchmark
        score_set_benchmark(arguments.training_root, arguments.set_version, arguments.output, arguments.benchmark_root,
                            final=arguments.final)
        return 0
    if arguments.command == "train-artwork":
        artwork.train_artwork(
            arguments.manifest,
            arguments.artifacts_root,
            arguments.model_version,
            arguments.epochs,
            arguments.batch_size,
            arguments.learning_rate,
            arguments.workers,
            arguments.embedding_dim,
            arguments.pretrained,
            arguments.resume,
            arguments.device,
            arguments.seed,
            arguments.cuda_device_index,
            arguments.augmentation,
        )
        return 0
    if arguments.command == "preview-artwork-augmentation":
        from .artwork_augmentation_preview import preview_artwork_augmentation
        preview_artwork_augmentation(arguments.data_root, arguments.output, arguments.recipe, arguments.artworks,
                                     arguments.views, arguments.seed)
        return 0
    if arguments.command == "prepare-camera":
        return commands.prepare_camera(
            arguments.input_root,
            arguments.output_root,
            arguments.dataset_manifest,
            arguments.camera_version,
        )
    if arguments.command == "train":
        return commands.train(
            arguments.manifest,
            arguments.artifacts_root,
            arguments.model_version,
            arguments.epochs,
            arguments.batch_size,
            arguments.learning_rate,
            arguments.workers,
            arguments.embedding_dim,
            arguments.pretrained,
            arguments.resume,
            arguments.device,
            arguments.max_batches,
            arguments.seed,
            arguments.cuda_device_index,
        )
    if arguments.command == "evaluate":
        return commands.evaluate(
            arguments.manifest,
            arguments.checkpoint,
            arguments.device,
            arguments.batch_size,
            arguments.workers,
            arguments.camera_manifest,
            arguments.comparison_checkpoint,
            arguments.cuda_device_index,
        )
    if arguments.command == "recognize":
        return commands.recognize(
            arguments.checkpoint,
            arguments.image,
            arguments.device,
            arguments.score_threshold,
            arguments.margin_threshold,
            arguments.input_kind,
            arguments.cuda_device_index,
        )
    if arguments.command == "inspect-extraction-dataset":
        extraction.inspect_foreign_dataset(arguments.input_root, arguments.output)
        return 0
    if arguments.command == "prepare-extraction":
        extraction.prepare_extraction_dataset(
            arguments.data_root, arguments.dataset_version, arguments.seed,
            arguments.synthetic_per_card, arguments.max_full_cards,
            include_synthetic=arguments.include_synthetic,
        )
        return 0
    if arguments.command == "extraction-smoke":
        extraction.extractor_smoke(
            arguments.manifest, arguments.device, arguments.batch_size,
            arguments.steps, arguments.cuda_device_index,
        )
        return 0
    if arguments.command == "train-extraction":
        extraction.train_extractor(
            arguments.manifest, arguments.artifacts_root, arguments.model_version,
            arguments.epochs, arguments.batch_size, arguments.learning_rate,
            arguments.workers, arguments.pretrained, arguments.resume,
            arguments.device, arguments.seed, arguments.cuda_device_index,
            arguments.max_batches,
        )
        return 0
    if arguments.command == "evaluate-extraction":
        extraction.evaluate_extractor(
            arguments.manifest, arguments.checkpoint, arguments.output_root,
            arguments.device, arguments.batch_size, arguments.workers,
            arguments.cuda_device_index, arguments.baseline_checkpoint, arguments.refiner,
        )
        return 0
    if arguments.command == "train-extraction-refiner":
        from .extraction_refiner import train_refiner
        train_refiner(
            arguments.manifest, arguments.artifacts_root, arguments.model_version,
            arguments.epochs, arguments.batch_size, arguments.learning_rate, arguments.workers,
            arguments.pretrained, arguments.resume, arguments.device, arguments.seed,
            arguments.cuda_device_index, arguments.max_batches, arguments.coarse_checkpoint,
        )
        return 0
    if arguments.command == "extraction-learning-check":
        from .extraction_training import learning_check
        learning_check(arguments.manifest, arguments.artifacts_root, arguments.model_version,
                       arguments.device, arguments.batch_size, arguments.workers, arguments.seed,
                       arguments.cuda_device_index)
        return 0
    if arguments.command == "audit-extraction-labels":
        from .extraction_audit import audit_labels
        audit_labels(arguments.manifest, arguments.checkpoint, arguments.refiner, arguments.output_root,
                     arguments.device, arguments.cuda_device_index)
        return 0
    if arguments.command == "rectify-extraction":
        extraction.rectify_extractor(
            arguments.checkpoint, arguments.thresholds, arguments.image,
            arguments.output_root, arguments.device, arguments.cuda_device_index, arguments.refiner,
        )
        return 0
    if arguments.command == "extraction-suggestion-worker":
        from .extraction_suggestion import run_worker
        return run_worker(
            arguments.checkpoint,
            arguments.thresholds,
            arguments.device,
            arguments.cuda_device_index,
            arguments.refiner,
        )
    if arguments.command == "export-extraction-mobile":
        from .extraction_mobile import export_extraction_mobile
        export_extraction_mobile(
            arguments.artifacts_root,
            arguments.output,
            arguments.model_version,
            arguments.checkpoint,
            arguments.device,
        )
        return 0
    raise AssertionError(f"Unknown command: {arguments.command}")


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_parser()
    arguments = parser.parse_args(argv)
    try:
        return run(arguments)
    except torch.cuda.OutOfMemoryError as error:
        batch_size = getattr(arguments, "batch_size", 32)
        recommended_batch_size = max(16, batch_size // 2)
        return fail(
            f"CUDA out of memory: {error}. Retry with --batch-size {recommended_batch_size}.",
            command=arguments.command,
            error_code="cuda_out_of_memory",
            recommended_batch_size=recommended_batch_size,
        )
    except RuntimeError as error:
        if "cuda" in str(error).casefold() and "out of memory" in str(error).casefold():
            batch_size = getattr(arguments, "batch_size", 32)
            recommended_batch_size = max(16, batch_size // 2)
            return fail(
                f"CUDA out of memory: {error}. Retry with --batch-size {recommended_batch_size}.",
                command=arguments.command,
                error_code="cuda_out_of_memory",
                recommended_batch_size=recommended_batch_size,
            )
        return fail(str(error), command=arguments.command)
    except (FileNotFoundError, OSError, ValueError) as error:
        return fail(str(error), command=arguments.command)


if __name__ == "__main__":
    raise SystemExit(main())
