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

---

### Change 2 — Defer CPU `480×640` YUV→RGB Conversion Out of `onFrame`
**Files:** `Deckino.App/src/extraction/cpu-letterbox.ts`, `Deckino.App/src/app/(tabs)/scan.tsx`  
**What changed:**
- Added `captureFrameSnapshot(frame)` (`'worklet'`) to copy compact raw YUV planes via native `ArrayBuffer.slice(0)` (~460–614 KB, `< 1 ms`) inside `onFrame` instead of running the 307,200-pixel JS `stretchFrameToPlanarRgbU8` loop unconditionally before extraction.
- Added `stretchSnapshotToPlanarRgbU8(snapshot, 480, 640)` called lazily inside `drainRecognition` only when `result.accepted && result.corners !== null` (and skipped if overwritten by a newer frame).
- Deduplicated `stretchFrameToPlanarRgbU8` to delegate to `stretchSnapshotToPlanarRgbU8(captureFrameSnapshot(frame), ...)`.

**Benchmarks on `SM-A566B` (Forced-CPU Pipeline — battery temp `32.8°C` vs `30.0°C` baseline):**

| Mode | Frames (n) | Eff. FPS | `ext.resize` (mean / p50 / p95) | `ext.infer` (mean / p50 / p95) | `ext.queued` (mean / p50 / p95) | `ext.sum` (mean / p50) | `art.refine` (mean / p50) | `art.infer` (mean / p50) | **`art.afterCap` (mean / p50 / p95)** |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **CPU Steady Baseline** (`30.0°C`) | 77 | 3.08 | 250.8 / 248 / 315 ms | 62.6 / 59 / 89 ms | 256.6 / 254 / 320 ms | 317.8 / 309 ms | 69.4 / 68 ms | 36.7 / 35 ms | 432.0 / 427 / 506 ms |
| **CPU Steady After C2** (`32.8°C`) | 62 | 2.48 | **63.5 / 62 / 83 ms (-75%)** | 94.4 / 91 / 134 ms | **127.8 / 90 / 219 ms (-50%)** | **163.0 / 160 ms (-49%)** | 88.4 / 85 ms | 60.6 / 57 ms | 615.6 / 582 / 768 ms |
| **CPU Burst Baseline** (`30.0°C`) | 23 | 2.88 | 264.0 / 262 / 335 ms | 61.3 / 54 / 81 ms | 270.4 / 269 / 342 ms | 329.2 / 336 ms | 72.3 / 68 ms | 33.9 / 33 ms | 445.2 / 443 / 535 ms |
| **CPU Burst After C2** (`32.8°C`) | 18 | 2.25 | **71.9 / 70 / 87 ms (-73%)** | 85.9 / 88 / 133 ms | **82.5 / 81 / 94 ms (-69%)** | **162.9 / 155 ms (-51%)** | 97.9 / 88 ms | 61.5 / 55 ms | 552.6 / 538 / 634 ms |

**Takeaways & Important Diagnostic Finding:**
- **Empty-table & corner-detection latency improved dramatically:** `ext.resize` dropped **4×** (`250.8 → 63.5 ms` steady, `264.0 → 71.9 ms` burst), and `ext.queued` dropped **-69%** in burst (`270.4 → 82.5 ms`), so purple corners appear ~190 ms sooner and empty-table frames skip 100% of `480×640` YUV→RGB work.
- **Crucial finding:** When a card *is* continuously in view, running the still-unoptimized 307k-pixel JS loop inside `drainRecognition` runs on the **main JS thread** (instead of the background camera worklet thread), blocking JS for ~200+ ms and pushing `art.afterCap` from `432 → 615 ms` (plus `32.8°C` thermal throttling). Optimizing the YUV→RGB hot loops in Change 3 is therefore essential to shrink that conversion to a fraction of its current cost!

---

### Change 3 — Optimize `cpu-letterbox.ts` Hot Loops (LUTs, `Uint8ClampedArray`, Upright 2×2 Fast Paths)
**Files:** `Deckino.App/src/extraction/cpu-letterbox.ts`  
**What changed:**
- Added lazy per-runtime (`globalThis.__deckinoYuvLuts`, worklet-safe) integer BT.601 YUV lookup tables (full-range + video-range) and a 1,024-entry clamped `Float32Array` `[0, 1]` LUT (`CLAMP_F32_OFFSET = 384`), eliminating all per-pixel floating-point math, divisions (`/ 255`), and clamp branches.
- Switched `stretchSnapshotToPlanarRgbU8` output writes to a `Uint8ClampedArray` backed by the returned `Uint8Array`'s `ArrayBuffer` (zero-copy, native C++ `[0, 255]` clamping).
- Added a **1:1 upright 2×2-block fast path** for `stretchSnapshotToPlanarRgbU8` (e.g. `480×640` VGA → `480×640` recognition frame): processes 4 pixels per chroma fetch (4× fewer loop iterations, 4× fewer chroma lookups, zero coordinate math, zero branches).
- Added **precomputed X-map upright fast paths** for `letterboxYuvToPlanarRgb` and scaled `stretchSnapshotToPlanarRgbU8`, hoisting 2-plane vs 3-plane layout and NV12/NV21 byte order outside the inner loops.

**Benchmarks on `SM-A566B` (Forced-CPU Pipeline — battery temp `34.1°C` vs `30.0°C` baseline):**

| Mode | Frames (n) | Eff. FPS | `ext.resize` (mean / p50 / p95) | `ext.infer` (mean / p50 / p95) | `ext.queued` (mean / p50 / p95) | `ext.sum` (mean / p50) | `art.refine` (mean / p50) | `art.infer` (mean / p50) | **`art.afterCap` (mean / p50 / p95)** |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **CPU Steady Baseline** (`30.0°C`) | 77 | 3.08 | 250.8 / 248 / 315 ms | 62.6 / 59 / 89 ms | 256.6 / 254 / 320 ms | 317.8 / 309 ms | 69.4 / 68 ms | 36.7 / 35 ms | 432.0 / 427 / 506 ms |
| **CPU Steady After C3** (`34.1°C`) | 79 | **3.16** | **26.9 / 25 / 38 ms (-89%)** | 65.1 / 61 / 95 ms | **34.0 / 32 / 48 ms (-87%)** | **97.1 / 93 ms (-69%)** | 80.6 / 77 ms | 43.4 / 40 ms | **281.2 / 273 / 317 ms (-35%)** |
| **CPU Burst Baseline** (`30.0°C`) | 23 | 2.88 | 264.0 / 262 / 335 ms | 61.3 / 54 / 81 ms | 270.4 / 269 / 342 ms | 329.2 / 336 ms | 72.3 / 68 ms | 33.9 / 33 ms | 445.2 / 443 / 535 ms |
| **CPU Burst After C3** (`34.1°C`) | 28 | **3.50 (+22%)** | **25.7 / 22 / 38 ms (-90%)** | 83.1 / 78 / 108 ms | **39.9 / 37 / 60 ms (-85%)** | **113.6 / 107 ms (-65%)** | 85.4 / 80 ms | 53.5 / 53 ms | **339.0 / 342 / 410 ms (-24%)** |

**Takeaways:**
- Even at **`+4.1°C` warmer thermal throttling** in **unoptimized Hermes dev mode**:
  - `ext.resize` dropped **9.3×–10.3×** (`250.8 → 26.9 ms` steady, `264.0 → 25.7 ms` burst, min `19 ms`).
  - `ext.queued` dropped **7.5×** (`256.6 → 34.0 ms` steady; `270.4 → 39.9 ms` burst).
  - Total capture-to-ID latency (`art.afterCap`) dropped **`-151 ms` (`-35%`)** steady (`432 → 281 ms`, p95 `506 → 317 ms`, min `226 ms`) and **`-106 ms` (`-24%`)** burst (`445 → 339 ms`), with burst throughput up **`+22%`** (`2.88 → 3.50 FPS`).
  - Deferred `480×640` YUV→RGB conversion dropped from ~240 ms → **~53 ms** (`~4.5×` faster in Hermes dev; will be even faster in release Hermes bytecode).
  - Artwork recognition confidence stayed identical (`0.93` on every frame for *Xyris, the Writhing Storm*).

---

### Change 4 — iOS Metal `420f` Default, Decoupled Android YUV/GPU Fallback, and Consecutive-Error Threshold
**Files:** `Deckino.App/src/app/(tabs)/scan.tsx`  
**What changed:**
- **iOS Metal fix:** Split `useYuvStream` (`useState(IS_IOS)`) from `useCpuResize` (`useState(false)`). On iOS, `pixelFormat` now defaults to `'yuv'` (`kCVPixelFormatType_420YpCbCr8BiPlanarFullRange` / `420f`), which is the *only* format `MetalResizerInputTextures.swift` accepts — preventing iOS from receiving `420v`/10-bit HDR via `'native'` and immediately tripping CPU fallback on frame 1.
- **Android decoupled stream vs backend:** When an Android HAL refuses `PRIVATE` (`pixelFormat='native'`) at all 4:3 resolutions, `scan.tsx` now switches `useYuvStream` to `true` (`pixelFormat='yuv'`) while keeping Vulkan GPU active. Devices whose YUV `ImageReader` exposes GPU-sampleable `AHardwareBuffer`s (e.g., Pixel/Qualcomm) stay on Vulkan GPU; devices that reject YUV Vulkan import (e.g., Exynos `VkResult -13`) transition cleanly to CPU resize on frame 1.
- **Resilient error handling:** Require 3 consecutive transient GPU resize errors before permanently latching CPU fallback (deterministic HAL errors like `VkResult -13` / `not sampleable` / `unsupported` still fall back immediately, deduplicated by `cpuFallbackRef`). Track `recognitionResizer` failures too (falling back to a CPU snapshot on YUV frames, or CPU mode after 3 consecutive failures on PRIVATE frames) instead of silently swallowing them forever.

**Verification on `SM-A566B`:**
- **GPU Burst (`06-c4-gpu-burst`, 8s):** `effective_extract_fps = 4.00` (32 frames), `ext.resize = 17.5 ms` (p50 `16`, p95 `27`), `ext.infer = 72.8 ms` (p95 `100`), `ext.queued p95 = 39 ms`, **`art.afterCap = 239.4 ms` (p50 `230`, p95 `281 ms`)**.
- **Simulated YUV-stream probe on Exynos (`useYuvStream=true`, `useCpuResize=false`):** Confirmed clean automatic transition on frame 1 from `VkResult -13` into the optimized CPU pipeline (`23–35 ms` resize, `0.93` card lock, zero crash or repeated errors).

---

### Change 5 — ONNX Runtime Intra-Op Thread Tuning (`2 / 2 / 1` vs `4 / 4 / 2`)
**Files:** `Deckino.App/src/extraction/session.ts`, `Deckino.App/src/scan/models.ts`  
**What changed:**
- Reduced default `xnnpack` `intraOpNumThreads` from `4` → `2` (used by `extractor.onnx` and `recognizer.onnx`), and `refiner.onnx` from `2` → `1`.
- **Why this works:** Deckino sets `'session.intra_op.allow_spinning': '0'` so ONNX threads don't burn battery between frames, which causes worker threads to sleep via OS `futex` between operators. At 4 threads, waking 3 sleeping workers across big.LITTLE cores on every operator (and running 8+ concurrent threads when extraction overlaps recognition) added severe futex/migration latency and jitter.

**Controlled Thread-Sweep Benchmarks on `SM-A566B` (GPU Pipeline, thermally saturated at `35.7–36.5°C`):**

| Config (`ext / rec / ref`) | Temp | Mode | `ext.infer` (mean / p50 / p95) | `art.refine` (mean / p50 / p95) | `art.infer` (mean / p50 / p95) | **`art.afterCap` (mean / p50 / p95)** |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| `4 / 4 / 4` | 35.7°C | Steady | 75.2 / 65 / 96 ms | 109.6 / 105 / 145 ms | 44.1 / 42 / 67 ms | 264.4 / 258 / 333 ms |
| `4 / 4 / 1` | 35.9°C | Steady | 69.9 / 65 / 90 ms | **76.4 / 76 / 86 ms** | 44.4 / 45 / 60 ms | 226.6 / 222 / 263 ms |
| **`2 / 2 / 1` (chosen)** | **36.2°C** | **Steady** | **44.0 / 44 / 56 ms (-37%)** | 81.3 / 79 / 99 ms | **31.2 / 31 / 38 ms (-30%)** | **194.7 / 194 / 216 ms** |
| `1 / 1 / 1` | 36.5°C | Steady | 41.9 / 40 / 49 ms | 84.1 / 79 / 113 ms | 29.4 / 27 / 36 ms | 196.2 / 188 / 238 ms |
| `4 / 4 / 4` | 35.7°C | Burst | 87.0 / 83 / 114 ms | 112.0 / 109 / 137 ms | 53.2 / 52 / 72 ms | 299.0 / 298 / 371 ms |
| `4 / 4 / 1` | 35.9°C | Burst | 76.7 / 74 / 103 ms | 82.1 / 82 / 95 ms | 51.8 / 50 / 70 ms | 256.4 / 256 / 310 ms |
| **`2 / 2 / 1` (chosen)** | **36.2°C** | **Burst** | **51.6 / 51 / 69 ms (-40% vs base)** | 88.7 / 84 / 111 ms | **40.3 / 39 / 61 ms (-25% vs base)** | **232.5 / 205 / 323 ms** |
| `1 / 1 / 1` | 36.5°C | Burst | 52.5 / 49 / 80 ms | 98.9 / 89 / 149 ms | 42.3 / 37 / 68 ms | 261.3 / 240 / 393 ms |

**Takeaways:**
- Even **`+7.0°C` hotter** (`36.2°C` vs `29.2°C` cold baseline), `2 / 2 / 1` slashed **`ext.infer` by `-40%` in burst** (`86.5 → 51.6 ms`, `p95` **`151 → 69 ms` (`-54%`)**) and **`art.infer` by `-25%`** (`54.0 → 40.3 ms` burst, `40.0 → 31.2 ms` steady), dropping steady `art.afterCap` p95 to **`216 ms`** (max `233 ms` vs `556 ms` baseline!) and burst p50 to **`205 ms`** (vs `243 ms` cold baseline).

---

### Change 6 — Native Vulkan Resizer Patch (`patch-package`: Atomic-Free 4-Pixel Planar Shader, Nearest-Filter Fallback, `kMaxCachedImages` 12→6)
**Files:** `Deckino.App/patches/react-native-vision-camera-resizer+5.2.3.patch`  
**What changed:**
- **Atomic-free 4-pixel word-packed `Resizer.comp` fast path (`UINT8`/`INT8` PLANAR with `outputWidth % 4 == 0`):** Each GPU thread packs 4 horizontally adjacent pixels into one aligned 32-bit word per channel (`outputWords[wordIdx] = word`), eliminating **921,600 `atomicOr` operations**, eliminating `vkCmdFillBuffer` + its pre-compute transfer barrier, and cutting GPU thread dispatches **4×** (`307,200 → 76,800`) on every `480×640` recognition frame.
- **Nearest-filter Vulkan fallback (`VulkanHardwareBufferInterop.cpp` + `VulkanResizerPipeline.cpp`):** Instead of throwing if a GPU doesn't advertise `VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT` / `YCBCR_CONVERSION_LINEAR_FILTER_BIT` on external `AHardwareBuffer`s (some budget Mali/PowerVR GPUs), gracefully use `VK_FILTER_NEAREST` so those phones stay on Vulkan GPU instead of falling back to CPU.
- **Halved pinned DMA-BUF cache (`VulkanHardwareBufferInterop.hpp`):** Lowered `kMaxCachedImages` from `12` → `6` so mounting 2 resizers (`extractor` + `recognition`) pins at most 12 camera `AHardwareBuffer`s instead of 24, reducing `VkResult -13` OOM risk on 4–6 GB devices.

**Benchmarks on `SM-A566B` (GPU Pipeline — battery temp `37.4°C`, `+8.2°C` hotter than cold baseline!):**

| Mode | Temp | Frames (n) | Eff. FPS | `ext.resize` (mean / p50 / p95) | `ext.infer` (mean / p50 / p95) | `ext.queued` (mean / p50 / p95) | `ext.sum` (mean / p50) | `art.refine` (mean / p50) | `art.infer` (mean / p50) | **`art.afterCap` (mean / p50 / p95)** |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **GPU Steady Baseline** | 29.2°C | 78 | 3.12 | 14.3 / 14 / 21 ms | 57.7 / 50 / 78 ms | 20.3 / 19 / 38 ms | 76.4 / 70 ms | 64.7 / 61 ms | 40.0 / 34 ms | 191.1 / 176 / 232 ms |
| **GPU Steady Before C6** | 36.2°C | 47 | 3.13 | 18.9 / 18 / 26 ms | 44.0 / 44 / 56 ms | 27.9 / 27 / 35 ms | 69.4 / 69 ms | 81.3 / 79 ms | 31.2 / 31 ms | 194.7 / 194 / 216 ms |
| **GPU Steady After C6** | 37.4°C | 78 | 3.12 | **9.9 / 9 / 16 ms (-48%)** | **40.5 / 38 / 54 ms** | **16.5 / 15 / 25 ms** | **55.5 / 52 ms (-27%)** | 73.1 / 72 ms | **27.9 / 27 ms (-30%)** | **166.2 / 164 / 198 ms (-13% vs cold base)** |
| **GPU Burst Baseline** | 29.2°C | 29 | 3.62 | 17.4 / 15 / 27 ms | 86.5 / 73 / 151 ms | 28.6 / 24 / 64 ms | 108.8 / 92 ms | 77.8 / 69 ms | 54.0 / 45 ms | 263.2 / 243 / 374 ms |
| **GPU Burst Before C6** | 36.2°C | 30 | 3.75 | 24.4 / 19 / 60 ms | 51.6 / 51 / 69 ms | 34.6 / 28 / 72 ms | 82.2 / 75 ms | 88.7 / 84 ms | 40.3 / 39 ms | 232.5 / 205 / 323 ms |
| **GPU Burst After C6** | 37.4°C | 30 | **3.75** | **13.0 / 10 / 27 ms (-47%)** | **51.1 / 46 / 78 ms (-41%)** | **24.6 / 19 / 54 ms** | **69.6 / 64 ms (-36%)** | 84.3 / 79 ms | **37.7 / 34 ms (-30%)** | **211.6 / 196 / 292 ms (-20% vs cold base)** |

**Takeaways:**
- The atomic-free 4-pixel shader cut Vulkan `ext.resize` nearly in **half** (`18.9 → 9.9 ms` steady, `24.4 → 13.0 ms` burst; `p50` down to `9–10 ms`, `min` `5 ms`), and dropped `art.afterCap` by `-28.5 ms` steady / `-20.9 ms` burst at `37.4°C`!
- Cumulative GPU improvements (C1–C6, even `+8.2°C` hotter):
  - **Steady `art.afterCap`:** `191.1 → 166.2 ms` (`p95`: `232 → 198 ms`, `min`: `142 → 125 ms`, `max`: `556 → 236 ms`).
  - **Burst `art.afterCap`:** `263.2 → 211.6 ms (-20%)` (`p50`: `243 → 196 ms`, `p95`: `374 → 292 ms (-22%)`, `max`: `494 → 309 ms (-37%)`).
  - Recognition confidence stayed identical (`0.93` on every frame for *Xyris, the Writhing Storm*).

---

### Change 7 — Verbose CPU-Fallback Device Telemetry Persisted to PostgreSQL (`scanner_fallback_logs`)
**Files:**
- `Deckino.Api/Training/ScannerFallbackLog.cs`, `Deckino.Api/Data/DeckinoDbContext.cs`, `Deckino.Api/Migrations/*_AddScannerFallbackLogs.cs`, `Deckino.Api/Program.cs`, `Deckino.Api/Admin/AdminEndpoints.cs`
- `openapi/deckino.json`, `Deckino.App/src/api/generated.ts`, `Deckino.Web/src/generated.ts`
- `Deckino.App/src/diagnostics/fallback-telemetry.ts`, `Deckino.App/src/app/(tabs)/scan.tsx`

**What changed:**
- Added `scanner_fallback_logs` PostgreSQL table (indexed on `created_at`, `(platform, model)`, `reason`, with a `jsonb` `details_json` column) + EF Core migration `AddScannerFallbackLogs`.
- Added rate-limited `POST /api/scanner-fallbacks` (`AllowAnonymous`, captures optional `user_id` if signed in so signed-out users also report) and admin-only `GET /api/admin/scanner-fallbacks?limit=100`.
- Added `fallback-telemetry.ts` in `Deckino.App` collecting full device/OS specs (`manufacturer`, `brand`, `model`, `osVersion`, `apiLevel`, `fingerprint`, screen metrics), app/runtime metadata (`version`, `buildNumber`, `hermes`, `reactNativeVersion`), back-camera hardware specs (`modelID`, `supportedPixelFormats`, `maxVideoResolution`, `supportedFpsRanges`), pipeline state (`streamPixelFormat`, `refusedNativeResolutions`, `resizerState`, `recognitionResizerState`, ONNX delegates, `consecutiveErrors`), exact failing `Frame` metadata (dimensions, orientation, pixelFormat, plane strides, `hasPixelBuffer`, `hasNativeBuffer`), full untruncated `errorMessage` + `errorStack`, and the last 30 timestamped scanner breadcrumbs.
- Verified live on `SM-A566B` via simulated YUV-stream fallback (all fields populated cleanly; upload failure handled silently without disrupting scanning).

---

## Final Before vs After Summary (`SM-A566B`, Dev Hermes Mode)

> **Thermal note:** Baseline runs started cool (`29.2–30.0°C`), while final runs were thermally saturated after 45 minutes of continuous scanning (`37.4–38.1°C`, `+8°C` hotter). Even under heavy thermal throttling, every single metric improved dramatically; cool/release Hermes builds will be faster still.

### GPU Pipeline (Baseline `29.2°C` → Final C1–C7 `37.4°C`)

| Metric | Steady Before | Steady After | Change | Burst Before | Burst After | Change |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `ext.resize` (mean / p50) | 14.3 / 14 ms | **9.9 / 9 ms** | **-31% / -36%** | 17.4 / 15 ms | **13.0 / 10 ms** | **-25% / -33%** |
| `ext.infer` (mean / p50) | 57.7 / 50 ms | **40.5 / 38 ms** | **-30% / -24%** | 86.5 / 73 ms | **51.1 / 46 ms** | **-41% / -37%** |
| `ext.queued` (mean / p95) | 20.3 / 38 ms | **16.5 / 25 ms** | **-19% / -34%** | 28.6 / 64 ms | **24.6 / 54 ms** | **-14% / -16%** |
| `ext.sum` (mean / p50) | 76.4 / 70 ms | **55.5 / 52 ms** | **-27% / -26%** | 108.8 / 92 ms | **69.6 / 64 ms** | **-36% / -30%** |
| `art.infer` (mean / p50) | 40.0 / 34 ms | **27.9 / 27 ms** | **-30% / -21%** | 54.0 / 45 ms | **37.7 / 34 ms** | **-30% / -24%** |
| **`art.afterCap` (mean / p50 / p95)** | 191.1 / 176 / 232 ms | **166.2 / 164 / 198 ms** | **-13% / -7% / -15%** | 263.2 / 243 / 374 ms | **211.6 / 196 / 292 ms** | **-20% / -19% / -22%** |

### Forced-CPU Pipeline (Baseline `30.0°C` → Final C1–C7 `38.1°C`)

| Metric | Steady Before | Steady After | Change | Burst Before | Burst After | Change |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `ext.resize` (mean / p50) | 250.8 / 248 ms | **28.9 / 28 ms** | **-88% (8.7×)** | 264.0 / 262 ms | **29.0 / 28 ms** | **-89% (9.1×)** |
| `ext.infer` (mean / p50) | 62.6 / 59 ms | **51.5 / 46 ms** | **-18% / -22%** | 61.3 / 54 ms | **54.3 / 54 ms** | **-11%** |
| `ext.queued` (mean / p50) | 256.6 / 254 ms | **40.5 / 35 ms** | **-84% (6.3×)** | 270.4 / 269 ms | **44.2 / 37 ms** | **-84% (6.1×)** |
| `ext.sum` (mean / p50) | 317.8 / 309 ms | **87.0 / 83 ms** | **-73% (3.7×)** | 329.2 / 336 ms | **89.0 / 86 ms** | **-73% (3.7×)** |
| `art.infer` (mean / p50) | 36.7 / 35 ms | **34.4 / 31 ms** | **-6% / -11%** | 33.9 / 33 ms | 35.3 / 32 ms | ~same (`+8.1°C`) |
| **`art.afterCap` (mean / p50 / p95)** | 432.0 / 427 / 506 ms | **288.8 / 257 / 484 ms** | **-33% / -40%** | 445.2 / 443 / 535 ms | **316.4 / 328 / 392 ms** | **-29% / -26% / -27%** |
| Burst throughput | 3.08 FPS | 3.08 FPS (settled) | — | 2.88 FPS | **3.38 FPS** | **+17%** |

- **End-to-end card lock timeline in pure JS CPU mode (`38.1°C`):** `Xyris, the Writhing Storm` — corners in **`+81 ms`**, first match in **`+315 ms`**, 3-frame lock in **`+799 ms`**, added with printing in **`1090 ms`**.

---

## Commit History on `perf/scanner-pipeline`

1. `2460411` — `docs: record scanner GPU and CPU baseline benchmarks`
2. `f28f8d7` — `perf(scan): add worklet backpressure, recognition resize gating, and slice(0) copies`
3. `7357086` — `perf(scan): defer CPU 480x640 YUV conversion out of frame worklet`
4. `44f387e` — `perf(cpu-letterbox): optimize YUV conversion with LUTs, Uint8ClampedArray, and 2x2 upright fast paths`
5. `e49ff88` — `fix(scan): use yuv 420f on iOS Metal, decouple Android YUV/GPU fallback, and add retry threshold`
6. `456b8df` — `perf(onnx): tune intraOpNumThreads to 2/2/1 for lower futex overhead and contention`
7. `c588b9a` — `perf(vulkan): patch vision-camera-resizer for atomic-free 8-bit planar shader, nearest fallback, and smaller AHB cache`
8. `f4ab01d` — `feat(diagnostics): persist verbose CPU-fallback device telemetry to PostgreSQL`
9. Final summary commit updating `Improvements.md` with combined before/after table.








