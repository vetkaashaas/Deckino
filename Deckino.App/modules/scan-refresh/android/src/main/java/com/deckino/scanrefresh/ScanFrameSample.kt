package com.deckino.scanrefresh

import android.annotation.TargetApi
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.FrameMetrics
import android.view.Window
import kotlin.math.ceil

// A short, opt-in recording of application window frames. Camera frames
// are reported separately. No per-frame JS calls, logging or screen updates.
@TargetApi(26)
internal class ScanFrameSample(
  private val window: Window,
  private val tier: Int,
  private val durationMs: Int,
  private val onDone: () -> Unit
) : Window.OnFrameMetricsAvailableListener {
  private val handler = Handler(Looper.getMainLooper())
  private val timeout = Runnable { finish(interrupted = false) }
  private var midEffectHz: Float? = null
  private val sampleRate = Runnable { midEffectHz = window.decorView.display?.refreshRate }
  private val start = System.nanoTime()
  private val end = start + durationMs * 1_000_000L
  private val intervals = LongArray(720)
  private var previous = 0L
  private var frames = 0
  private var missingReports = 0
  private var missed = 0
  private var deadlines = 0
  private val bootStart = SystemClock.elapsedRealtimeNanos()
  private var flightFrames = 0
  private var flightGpuTime = 0L
  private var flightGpuFrames = 0
  private var overBudget = 0
  private var gpuTime = 0L
  private var gpuFrames = 0
  private var closed = false

  init {
    window.addOnFrameMetricsAvailableListener(this, handler)
    handler.postDelayed(sampleRate, durationMs / 2L)
    Log.i(TAG, "begin tier=$tier durationMs=$durationMs bootNs=$bootStart displayHz=${window.decorView.display?.refreshRate} requestedHz=${window.attributes.preferredRefreshRate}")
    // Allow the render thread to report the last frames. Timestamps gate the sample.
    handler.postDelayed(timeout, durationMs + 100L)
  }

  override fun onFrameMetricsAvailable(window: Window, metrics: FrameMetrics, dropped: Int) {
    if (closed) return
    val vsync = metrics.getMetric(FrameMetrics.VSYNC_TIMESTAMP)
    if (vsync < start || vsync >= end || vsync <= previous || frames > intervals.size) return
    val inFlight = vsync - start < 500_000_000L
    if (inFlight) flightFrames++
    if (frames > 0) {
      intervals[frames - 1] = vsync - previous
      // Allow for timestamp jitter near the 16.67 ms target on both display modes.
      if (vsync - previous > 18_000_000L) overBudget++
    }
    previous = vsync
    frames++
    missingReports += dropped
    if (Build.VERSION.SDK_INT >= 31) {
      val deadline = metrics.getMetric(FrameMetrics.DEADLINE)
      if (deadline > 0) {
        deadlines++
        if (metrics.getMetric(FrameMetrics.TOTAL_DURATION) >= deadline) missed++
      }
      val gpu = metrics.getMetric(FrameMetrics.GPU_DURATION)
      if (gpu >= 0) {
        if (inFlight) {
          flightGpuTime += gpu
          flightGpuFrames++
        }
        gpuTime += gpu
        gpuFrames++
      }
    }
  }

  fun finish(interrupted: Boolean) {
    if (closed) return
    closed = true
    handler.removeCallbacks(timeout)
    handler.removeCallbacks(sampleRate)
    window.removeOnFrameMetricsAvailableListener(this)
    val elapsedMs = (minOf(System.nanoTime(), end) - start) / 1e6
    val gaps = (frames - 1).coerceAtLeast(0)
    intervals.sort(0, gaps)
    fun percentile(p: Double) = if (gaps == 0) -1.0 else intervals[ceil(p * gaps).toInt() - 1] / 1e6
    val gpuMs = if (gpuFrames == 0) -1.0 else gpuTime / 1e6 / gpuFrames
    val flightGpuMs = if (flightGpuFrames == 0) -1.0 else flightGpuTime / 1e6 / flightGpuFrames
    val tailGpuMs = if (gpuFrames == flightGpuFrames) -1.0 else
      (gpuTime - flightGpuTime) / 1e6 / (gpuFrames - flightGpuFrames)
    Log.i(TAG, "end tier=$tier interrupted=$interrupted frames=$frames elapsedMs=$elapsedMs " +
      "windowFps=${frames * 1000 / elapsedMs} medianGapMs=${percentile(.5)} p95GapMs=${percentile(.95)} " +
      "maxGapMs=${percentile(1.0)} missed=$missed deadlines=$deadlines meanGpuMs=$gpuMs " +
      "flightFrames=$flightFrames flightGpuMs=$flightGpuMs tailGpuMs=$tailGpuMs gapsOver18Ms=$overBudget " +
      "missingReports=$missingReports midEffectHz=$midEffectHz displayHz=${window.decorView.display?.refreshRate}")
    onDone()
  }

  companion object {
    private const val TAG = "DeckinoFPS"
  }
}
