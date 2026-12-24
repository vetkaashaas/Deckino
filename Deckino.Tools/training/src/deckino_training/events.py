from __future__ import annotations

import json
import sys
import time
from typing import Any


class TrainingTimer:
    """Estimate the current training stage only. Relearn its speed after a resume or device change."""

    def __init__(self, epochs: int) -> None:
        self.epochs = epochs
        self.epoch_seconds: float | None = None

    def begin(self, epoch: int) -> None:
        self.epoch = epoch
        self.started = time.monotonic()
        self.first_sample: tuple[int, float] | None = None

    def progress(self, batch: int, batches: int) -> dict[str, int]:
        if not 0 < batch <= batches:
            return {}
        now = time.monotonic()
        if self.first_sample is None:
            self.first_sample = batch, now
        duration = self.epoch_seconds
        if duration is None:
            # Worker startup and warming the image cache skew the first reading.
            first_batch, first_time = self.first_sample
            if batch <= first_batch or now - first_time < 2:
                return {}
            duration = (now - first_time) * batches / (batch - first_batch)
        remaining = (self.epochs - self.epoch + 1 - batch / batches) * duration
        return {"eta_seconds": max(1, round(remaining))} if remaining > 0 else {}

    def finish(self) -> dict[str, int]:
        # Include checkpointing and validation in the observed cost of a full epoch.
        elapsed = time.monotonic() - self.started
        self.epoch_seconds = elapsed if self.epoch_seconds is None else 0.6 * self.epoch_seconds + 0.4 * elapsed
        if self.epoch >= self.epochs:
            return {}
        return {"eta_seconds": max(1, round((self.epochs - self.epoch) * self.epoch_seconds))}


def emit(event: str, **values: Any) -> None:
    payload = {"event": event, **values}
    print(json.dumps(payload, ensure_ascii=False, sort_keys=True), flush=True)


def fail(message: str, **values: Any) -> int:
    emit("error", message=message, **values)
    return 1


def warn(message: str, **values: Any) -> None:
    payload = {"event": "warning", "message": message, **values}
    print(json.dumps(payload, ensure_ascii=False, sort_keys=True), file=sys.stderr, flush=True)
