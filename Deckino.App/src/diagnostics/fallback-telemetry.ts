import Constants from 'expo-constants';
import { Dimensions, Platform } from 'react-native';
import { getDefaultCameraDevice, type Frame } from 'react-native-vision-camera';

import { send } from '@/api/client';
import type * as Api from '@/api/generated';

export type FallbackStage =
  | 'resizer_init'
  | 'recognition_resizer_init'
  | 'extractor_resize'
  | 'recognition_resize'
  | 'camera_error';

export interface FailingFrameInfo {
  width: number;
  height: number;
  orientation: Frame['orientation'];
  isMirrored: boolean;
  pixelFormat: string;
  isPlanar: boolean;
  hasPixelBuffer: boolean;
  hasNativeBuffer: boolean;
  bytesPerRow: number;
  planes: { width: number; height: number; bytesPerRow: number }[];
}

export interface FallbackContext {
  stage: FallbackStage;
  errorMessage?: string;
  errorStack?: string;
  streamPixelFormat: 'native' | 'yuv';
  nativeResolutionIndex: number;
  nativeResolutionAttempted: string;
  refusedNativeResolutions: string[];
  resizerState: string;
  resizerError?: string;
  recognitionResizerState: string;
  recognitionResizerError?: string;
  extractorDelegate?: string;
  recognizerDelegate?: string;
  consecutiveErrors?: number;
  frame?: FailingFrameInfo | null;
}

interface Breadcrumb {
  at: string;
  message: string;
}

const MAX_BREADCRUMBS = 30;
const breadcrumbs: Breadcrumb[] = [];
const reportedStages = new Set<string>();

/** Record a timestamped scanner lifecycle event for inclusion if CPU fallback triggers. */
export function recordFallbackBreadcrumb(message: string): void {
  breadcrumbs.push({ at: new Date().toISOString(), message });
  if (breadcrumbs.length > MAX_BREADCRUMBS) {
    breadcrumbs.splice(0, breadcrumbs.length - MAX_BREADCRUMBS);
  }
}

/** Extract primitive metadata from a failing VisionCamera Frame inside the worklet before dispose(). */
export function captureFailingFrameInfo(frame: Frame): FailingFrameInfo {
  'worklet';
  const planes: { width: number; height: number; bytesPerRow: number }[] = [];
  if (frame.isPlanar) {
    try {
      const rawPlanes = frame.getPlanes();
      for (let i = 0; i < rawPlanes.length; i += 1) {
        planes.push({
          width: rawPlanes[i].width,
          height: rawPlanes[i].height,
          bytesPerRow: rawPlanes[i].bytesPerRow,
        });
      }
    } catch {
      // Ignore plane inspection errors on failing frames.
    }
  }
  return {
    width: frame.width,
    height: frame.height,
    orientation: frame.orientation,
    isMirrored: frame.isMirrored,
    pixelFormat: frame.pixelFormat,
    isPlanar: frame.isPlanar,
    hasPixelBuffer: frame.hasPixelBuffer,
    hasNativeBuffer: frame.hasNativeBuffer,
    bytesPerRow: frame.bytesPerRow,
    planes,
  };
}

function asString(value: unknown): string | null {
  return typeof value === 'string' && value.length > 0 ? value : null;
}

async function collectCameraSpecs(): Promise<Record<string, unknown> | null> {
  try {
    const device = await getDefaultCameraDevice('back');
    if (device === undefined) return null;
    let videoResolutions: { width: number; height: number }[] = [];
    try {
      videoResolutions = device.getSupportedResolutions('video');
    } catch {
      // Optional depending on platform/permissions.
    }
    const maxVideo = videoResolutions.reduce<{ width: number; height: number } | null>(
      (best, next) =>
        best === null || next.width * next.height > best.width * best.height ? next : best,
      null,
    );
    return {
      id: device.id,
      modelID: device.modelID,
      localizedName: device.localizedName,
      manufacturer: device.manufacturer,
      type: device.type,
      position: device.position,
      isVirtualDevice: device.isVirtualDevice,
      physicalDeviceCount: device.physicalDevices.length,
      supportedPixelFormats: device.supportedPixelFormats,
      videoResolutionsCount: videoResolutions.length,
      maxVideoResolution: maxVideo ? `${maxVideo.width}x${maxVideo.height}` : null,
      supportedFpsRanges: device.supportedFPSRanges.map((r) => `${r.min}-${r.max}`),
    };
  } catch (error) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
}

/**
 * Dump verbose device/camera/frame diagnostics to console and persist them to POST /api/scanner-fallbacks
 * (stored in PostgreSQL `scanner_fallback_logs`). Deduplicated once per stage per app session; fire-and-forget.
 */
export function reportCpuFallback(reason: string, context: FallbackContext): void {
  const dedupeKey = `${context.stage}:${reason}`;
  if (reportedStages.has(dedupeKey)) return;
  reportedStages.add(dedupeKey);

  void (async () => {
    const constants = Platform.constants as Record<string, unknown>;
    const window = Dimensions.get('window');
    const isAndroid = Platform.OS === 'android';

    const manufacturer = isAndroid ? asString(constants.Manufacturer) : 'Apple';
    const brand = isAndroid ? asString(constants.Brand) : 'Apple';
    const model = isAndroid
      ? asString(constants.Model)
      : asString(constants.interfaceIdiom) ?? 'iOS';
    const osRelease = isAndroid ? asString(constants.Release) : asString(constants.osVersion);
    const osVersion = isAndroid
      ? `${osRelease ?? '?'} (API ${String(Platform.Version)})`
      : `${asString(constants.systemName) ?? 'iOS'} ${String(Platform.Version)}`;

    const version = Constants.expoConfig?.version ?? '?';
    const buildNumber = isAndroid
      ? String(Constants.expoConfig?.android?.versionCode ?? '?')
      : String(Constants.expoConfig?.ios?.buildNumber ?? '?');
    const appVersion = `${version} (${buildNumber})${__DEV__ ? ' dev' : ''}`;

    const cameraSpecs = await collectCameraSpecs();
    const details = {
      errorStack: context.errorStack ?? null,
      device: {
        platform: Platform.OS,
        osVersion,
        osRelease,
        apiLevel: isAndroid ? Platform.Version : null,
        manufacturer,
        brand,
        model,
        fingerprint: isAndroid ? asString(constants.Fingerprint) : null,
        uiMode: isAndroid ? asString(constants.uiMode) : null,
        interfaceIdiom: !isAndroid ? asString(constants.interfaceIdiom) : null,
        screen: {
          width: Math.round(window.width),
          height: Math.round(window.height),
          scale: window.scale,
          fontScale: window.fontScale,
        },
      },
      app: {
        version,
        buildNumber,
        isDev: __DEV__,
        hermes: Boolean((globalThis as Record<string, unknown>).HermesInternal),
        reactNativeVersion: constants.reactNativeVersion ?? null,
      },
      camera: cameraSpecs,
      pipeline: {
        streamPixelFormat: context.streamPixelFormat,
        nativeResolutionIndex: context.nativeResolutionIndex,
        nativeResolutionAttempted: context.nativeResolutionAttempted,
        refusedNativeResolutions: context.refusedNativeResolutions,
        resizerState: context.resizerState,
        resizerError: context.resizerError ?? null,
        recognitionResizerState: context.recognitionResizerState,
        recognitionResizerError: context.recognitionResizerError ?? null,
        extractorDelegate: context.extractorDelegate ?? null,
        recognizerDelegate: context.recognizerDelegate ?? null,
        consecutiveErrors: context.consecutiveErrors ?? null,
      },
      frame: context.frame ?? null,
      breadcrumbs: [...breadcrumbs],
    };

    const body: Api.ScannerFallbackReport = {
      platform: Platform.OS,
      stage: context.stage,
      reason,
      manufacturer,
      brand,
      model,
      osVersion,
      appVersion,
      errorMessage: context.errorMessage ?? null,
      details,
    };

    console.warn('Deckino CPU fallback report:', JSON.stringify(body));

    try {
      await send('POST', '/api/scanner-fallbacks', { body });
    } catch (error) {
      // Telemetry must never interrupt scanning.
      console.debug(
        'scanner fallback telemetry upload skipped:',
        error instanceof Error ? error.message : String(error),
      );
    }
  })();
}
