package com.deckino.scanrefresh

import android.content.pm.ApplicationInfo
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Window
import expo.modules.kotlin.functions.Queues
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition

// Only the current activity's window gets a hint. Android still decides the actual rate.
class ScanRefreshModule : Module() {
  private var scannerWindow: Window? = null
  private var previousRate = 0f
  private var requestedRate = 0f
  private var measurement: ScanFrameSample? = null

  override fun definition() = ModuleDefinition {
    Name("DeckinoScanRefresh")

    AsyncFunction("setActive") { active: Boolean ->
      if (active) requestRefresh(highest = true) else restore()
    }.runOnQueue(Queues.MAIN)

    AsyncFunction("setScannerActive") { active: Boolean ->
      if (active) requestRefresh(highest = false) else restore()
    }.runOnQueue(Queues.MAIN)

    // A production JS bundle cannot rely on console.debug reaching logcat.
    // Expose the local timing sink only in explicitly instrumented builds.
    if (BuildConfig.SCAN_PERF) {
      // Cold-start switches for isolated measurements on a physical device.
      Function("getScanOptions") {
        val intent = appContext.currentActivity?.intent
        listOf("highRefresh", "noFlightCache", "noSheen", "noBurst").filter {
          intent?.getBooleanExtra("deckino.$it", false) == true
        }
      }
      Function("recordMetric") { message: String ->
        Log.i("DeckinoFPS", message)
        Unit
      }
    }

    AsyncFunction("profileScan") { tier: Int, durationMs: Int ->
      val activity = appContext.currentActivity
      if (activity != null && Build.VERSION.SDK_INT >= 26 &&
        (BuildConfig.SCAN_PERF || activity.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0) &&
        tier in 0..3 && durationMs in 100..3000) {
        measurement?.finish(interrupted = true)
        measurement = ScanFrameSample(activity.window, tier, durationMs) { measurement = null }
      }
    }.runOnQueue(Queues.MAIN)

    OnActivityEntersBackground { stop() }
    OnActivityDestroys { stop() }
    OnDestroy { Handler(Looper.getMainLooper()).post { stop() } }
  }

  private fun stop() {
    measurement?.finish(interrupted = true)
    restore()
  }

  private fun requestRefresh(highest: Boolean) {
    val window = appContext.currentActivity?.window ?: return
    if (scannerWindow === window) return
    restore()
    val display = window.decorView.display ?: return
    val current = display.mode
    val modes = display.supportedModes
      .filter { it.physicalWidth == current.physicalWidth && it.physicalHeight == current.physicalHeight }
      .map { it.refreshRate }
    val rate = if (highest) modes.maxOrNull() else modes.firstOrNull { it in 59.0f..61.0f }
    if (rate == null || (highest && rate <= 60f)) return
    val attributes = window.attributes
    if (attributes.preferredDisplayModeId != 0 || attributes.preferredRefreshRate != 0f) return
    previousRate = attributes.preferredRefreshRate
    requestedRate = rate
    scannerWindow = window
    attributes.preferredRefreshRate = rate
    window.attributes = attributes
  }

  private fun restore() {
    val window = scannerWindow ?: return
    scannerWindow = null
    val attributes = window.attributes
    // Leave a newer request from another screen alone.
    if (attributes.preferredRefreshRate == requestedRate) {
      attributes.preferredRefreshRate = previousRate
      window.attributes = attributes
    }
  }
}
