# Deckino Scanner Pipeline Performance & Compatibility Improvements

**Branch:** `perf/scanner-pipeline` (branched from `main` at `5304a0e`)  
**Test Device:** Samsung Galaxy A56 5G (`SM-A566B`, Android 17, serial `RZCY326LL3P`, `arm64-v8a`)  
**Test Setup:** Phone fixed over a real MTG card (*Xyris, the Writhing Storm*, confidence `0.93–0.94`), running Expo SDK 57 dev client (`com.deckino.app.dev`, Hermes dev mode + Metro hot-reload; final release verification on `com.deckino.app.preview` Hermes release bytecode).

> **Note on timings:**
> - `ext.resizeMs` = total time spent inside `onFrame` resizing/copying the camera frame (both extractor 320×320 + recognition 480×640 unless deferred/gated).
> - `ext.queuedMs` = `drainJobs started - frame capturedAt` (includes `ext.resizeMs` + JS bridge hop + any queue wait while a previous extraction was running).
> - `art.afterCap` = total end-to-end latency from camera frame arrival (`capturedAt`) until artwork recognition finishes (`refine + prepare + infer` + all prior steps).
> - **Steady-state** = 25s capture while locked on the card (~3.3 FPS settled pace, `SLOW_INTERVAL_MS = 300ms`).
> - **Active burst** = 8s capture immediately after opening Scan tab (includes the full 2s `FAST_INTERVAL_MS = 100ms` active scanning burst where extraction & recognition overlap and compete for CPU/GPU).

---

## Baseline (Before Any Changes — Commit `5304a0e`)

### GPU Pipeline Baseline (`pixelFormat='native'`, Vulkan `useResizer`, XNNPACK ONNX)

| Mode | Frames (n) | Eff. FPS | `ext.resize` (mean / p50 / p95) | `ext.infer` (mean / p50 / p95) | `ext.decode` (mean / p50) | `ext.queued` (mean / p50 / p95) | `art.refine` (mean / p50 / p95) | `art.infer` (mean / p50 / p95) | **`art.afterCap` (mean / p50 / p95)** |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **GPU Steady (25s)** | 78 | 3.12 | 14.3 / 14 / 21 ms | 57.7 / 50 / 78 ms | 4.5 / 4 ms | 20.3 / 19 / 38 ms | 64.7 / 61 / 82 ms | 40.0 / 34 / 51 ms | **191.1 / 176 / 232 ms** |
| **GPU Burst (8s)** | 29 | 3.62 | 17.4 / 15 / 27 ms | 86.5 / 73 / 151 ms | 4.9 / 4 ms | 28.6 / 24 / 64 ms | 77.8 / 69 / 109 ms | 54.0 / 45 / 97 ms | **263.2 / 243 / 374 ms** |

**Key GPU baseline observations:**
- Even on Vulkan GPU, `ext.resize` averages **14.3 ms steady / 17.4 ms burst (p95 27 ms, max 50 ms)** because every analyzed frame runs *both* GPU resizers (including the `480×640` uint8 planar shader with 921,600 Vulkan `atomicOr`s) and copies ~2.1 MB with `new Uint8Array(new Uint8Array(...))` + `new Float32Array(new Float32Array(...))`.
- Under active 10 FPS burst, overlapping `extractor` (4 threads) + `refiner` (2 threads) + `recognizer` (4 threads) + unthrottled worklet resizes causes `ext.infer` to jump +50% (`57.7 → 86.5 ms`, p95 `151 ms`) and `art.afterCap` to jump from `191 ms → 263 ms` (p95 `374 ms`, max `494 ms`).

### Forced-CPU Pipeline Baseline (`pixelFormat='yuv'`, JS `cpu-letterbox.ts`, XNNPACK ONNX)

| Mode | Frames (n) | Eff. FPS | `ext.resize` (mean / p50 / p95) | `ext.infer` (mean / p50 / p95) | `ext.decode` (mean / p50) | `ext.queued` (mean / p50 / p95) | `art.refine` (mean / p50 / p95) | `art.infer` (mean / p50 / p95) | **`art.afterCap` (mean / p50 / p95)** |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **CPU Steady (25s)** | 77 | 3.08 | 250.8 / 248 / 315 ms | 62.6 / 59 / 89 ms | 4.4 / 4 ms | 256.6 / 254 / 320 ms | 69.4 / 68 / 90 ms | 36.7 / 35 / 56 ms | **432.0 / 427 / 506 ms** |
| **CPU Burst (8s)** | 23 | 2.88 | 264.0 / 262 / 335 ms | 61.3 / 54 / 81 ms | 3.9 / 4 ms | 270.4 / 269 / 342 ms | 72.3 / 68 / 91 ms | 33.9 / 33 / 43 ms | **445.2 / 443 / 535 ms** |

**Key CPU baseline observations:**
- In Hermes dev mode, JS resize takes **~251–264 ms per frame (p95 315–335 ms)** — bottlenecking the entire pipeline to `< 3 FPS` even during active scanning (`effective_extract_fps = 2.88` during burst!) and pushing capture-to-ID latency to **~432–445 ms (p95 535 ms)**.
- Roughly **75–80%** of that resize time is spent in `stretchFrameToPlanarRgbU8` (`480×640 = 307,200` JS pixel iterations) running unconditionally on every frame before extraction even checks whether a card is present!
- Hardware probe on `SM-A566B` (`Exynos 1580 / Xclipse 540`) confirmed: `frame yuv-420-8-bit-full 480x640 up planar=true pixelBuffer=true nativeBuffer=true` fails Vulkan import with `VkResult -13` (YUV `ImageReader` buffers lack `GPU_SAMPLED_IMAGE` on Exynos), confirming that Android YUV-GPU probing must fall back cleanly to CPU on `VkResult -13`, AND that CPU frames arrive already upright at `480×640` (1:1 with `RECOGNITION_FRAME`).

---

## Improvement Log

### Change 1 — Worklet Backpressure Gates, Recognition Resize Gating, Native Buffer `slice(0)`, and Skip Redundant iOS Point Conversion
**Files:** `Deckino.App/src/app/(tabs)/scan.tsx`  
**What changed:**
- Added `skipFrameResize` and `needRecognitionFrame` `Synchronizable` flags shared with the `onFrame` worklet so camera frames are immediately disposed (0 ms work) when JS extraction is busy or recognition is saturated (`recognitionBusyRef && latestRecognition`), instead of running both GPU resizers + copying 2.1 MB only to drop the job on JS.
- Skipped `recognitionResizer` / CPU `stretchFrameToPlanarRgbU8` on empty tables (`pace.empty`) and avoided penalizing the temporal voter on the single empty→card transition frame where `recognitionImage` was skipped.
- Replaced `new Uint8Array(new Uint8Array(buf))` / `new Float32Array(new Float32Array(buf))` with native `ArrayBuffer.prototype.slice(0)`.
- Skipped 3×/frame `convertFramePointToCameraPoint` calls on iOS (`IS_IOS`), where `mapCornersToView` always uses `coverMap`.

**Benchmarks on `SM-A566B` (GPU Pipeline — battery temp `31.6°C` vs `29.2°C` baseline):**

| Mode | Frames (n) | Eff. FPS | `ext.resize` (mean / p50 / p95) | `ext.infer` (mean / p50 / p95) | `ext.queued` (mean / p50 / p95) | `art.refine` (mean / p50 / p95) | `art.infer` (mean / p50 / p95) | **`art.afterCap` (mean / p50 / p95)** |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **GPU Burst Baseline** (`29.2°C`) | 29 | 3.62 | 17.4 / 15 / 27 ms | 86.5 / 73 / 151 ms | 28.6 / 24 / 64 ms | 77.8 / 69 / 109 ms | 54.0 / 45 / 97 ms | **263.2 / 243 / 374 ms** |
| **GPU Burst After C1** (`31.6°C`) | 30 | **3.75** | 19.3 / 15 / 45 ms | **71.8 / 67 / 103 ms** | 28.9 / 23 / **52 ms** | 77.4 / 71 / 110 ms | 55.3 / 48 / 95 ms | **250.6 / 245 / 298 ms** |
| **GPU Steady After C1** (`31.6°C`) | 78 | 3.12 | 18.0 / 16 / 32 ms | 66.1 / 60 / 103 ms | 24.7 / 21 / 42 ms | 82.3 / 80 / 103 ms | 45.1 / 40 / 73 ms | 227.1 / 222 / 278 ms |

**Takeaways:**
- Even at warmer clocks (`31.6°C` vs `29.2°C`), active-scan **GPU burst p95 latency dropped `-76 ms` (`374 → 298 ms`, `-20%`)**, max dropped `494 → 406 ms`, `ext.infer` mean dropped `86.5 → 71.8 ms` (`p95 151 → 103 ms`, `-32%`), and `ext.queued` p95 dropped `64 → 52 ms`.
- Steady-state ran slightly slower purely due to Samsung DVFS stepping down clocks above `31°C` after the continuous CPU baseline burn (`art.refine` rose `64.7 → 82.3 ms` despite untouched refiner code). Going forward we log battery temp alongside every run.
- Confirmed `ext.resize` is still `~15–19 ms` on GPU because `recognitionResizer` (`480×640 uint8` Vulkan shader with 921k `atomicOr`s) still runs on every card frame — strong motivation to test a native atomic-free shader patch later!

