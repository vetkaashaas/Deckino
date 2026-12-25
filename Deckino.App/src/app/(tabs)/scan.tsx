import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ComponentRef,
} from 'react';
import {
  AppState,
  Platform,
  Pressable,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { useFocusEffect, useRouter } from 'expo-router';
import { useAudioPlayer } from 'expo-audio';
import * as Haptics from 'expo-haptics';
import { activateKeepAwakeAsync, deactivateKeepAwake } from 'expo-keep-awake';
import { Image } from 'expo-image';
import {
  Camera,
  CommonResolutions,
  useCameraPermission,
  useFrameOutput,
  type Frame,
} from 'react-native-vision-camera';
import { useResizer } from 'react-native-vision-camera-resizer';
import { createSynchronizable, runOnJS } from 'react-native-worklets';
import { profileScans, profileWindow, recordScanMetric, useScannerRefresh } from '../../../modules/scan-refresh';

import { DebugHud, type HudStats } from '@/components/debug-hud';
import {
  ExtractionOverlay,
  type OverlayPoint,
} from '@/components/extraction-overlay';
import { Icon } from '@/components/icon';
import { type CardSpot, FlyingCard, ScanHint, ScanToast } from '@/components/scan-feedback';
import { guideWidth, type GuideArea, type ScanTone } from '@/components/scan-frame';
import { ScannerSettingsSheet } from '@/components/scanner-settings-sheet';
import { ScanCelebration, type ScanFlash } from '@/components/scan-celebration';
import { HeaderUndo, useHeaderUndo } from '@/components/toast';
import { alertTier, type AlertTier } from '@/scan/feedback';
import { TRAY_THUMB, TrayBar } from '@/components/tray-bar';
import { setE2ELock, useE2ELock } from '@/scan/e2e-lock';
import { formatPrice } from '@/components/card-visuals';
import { Avatar } from '@/components/ui';
import { preloadScan, scanToTray, takePreview, trayPrice, useTray, type TrayCard } from '@/scan/tray';
import { createVisitTracker } from '@/scan/visit-tracker';
import { colors, gradients, radius } from '@/theme';
import {
  captureFrameSnapshot,
  letterboxFrameToPlanarRgb,
  orientedFrameSize,
  stretchSnapshotToPlanarRgbU8,
  uprightToBufferUv,
  type RawFrameSnapshot,
} from '@/extraction/cpu-letterbox';
import { coverMap } from '@/extraction/letterbox';
import type {
  ExtractionResult,
  NormalizedPoint,
} from '@/extraction/types';
import {
  createTemporalVoter,
  type CardGuess,
  type LockState,
  type TemporalVoterConfig,
} from '@/recognition';
import {
  type ArtworkRecognition,
  type ArtworkRecognizer,
} from '@/recognition/artwork/artwork-recognizer';
import type { RgbImage } from '@/recognition/artwork/recognition-crop';
import { identify, type TitleFallback } from '@/recognition/identify';
import { useTrainingUploadSettings } from '@/api/app-config';
import { useSignedIn } from '@/api/session';
import { debugTools, setPreferences, usePreferences } from '@/preferences';
import { downloadedModel, useModelUpdateStatus } from '@/scan/model-store';
import {
  captureFailingFrameInfo,
  recordFallbackBreadcrumb,
  reportCpuFallback,
  type FailingFrameInfo,
  type FallbackStage,
} from '@/diagnostics/fallback-telemetry';
import { createTrainingUploader, useTrainingUploads } from '@/training/training-upload';
import {
  EXTRACTOR_INPUT_SIZE as INPUT_SIZE,
  getArtworkRecognizer,
  getExtractor,
  getTitleFallback,
  type LoadedExtractor,
  refineFrameCorners,
  runExtractor,
} from '@/scan/models';

// The upright VGA frame the recognition crop is cut from (an identity stretch of a
// 480x640 portrait frame, on the GPU or the CPU fallback). It is also the training upload.
const RECOGNITION_FRAME = { width: 480, height: 640 };
// The GPU path's PRIVATE frames need a HardwareBuffer the phone's allocator accepts at that size;
// CameraX checks it up front (the Galaxy S24 Ultra refuses 640x480). Try these 4:3 sizes, then CPU.
const NATIVE_RESOLUTIONS = [
  CommonResolutions.VGA_4_3,
  CommonResolutions.HD_4_3,
  CommonResolutions.FHD_4_3,
];
// Lock once 3 of the last 6 recognized frames agree (4 cost ~0.2 s and never changed the answer in field scans,
// 2026-10-17). Score means over a handful of frames are too noisy to compare, so no margin.
const VOTER_CONFIG: TemporalVoterConfig = {
  windowSize: 6,
  lockThreshold: 3,
  releaseThreshold: 2,
  marginThreshold: Number.NEGATIVE_INFINITY,
  voteMaxAgeMs: 1500,
};

// Battery: frames are analysed 10 times a second while something is happening, and about 3 times a second once
// nothing has changed for SETTLE_MS (no card in view, or the locked card still in view). A card showing up, leaving,
// or recognized as anything but the locked card speeds it up again at once; a new card waits at most one slow frame.
const FAST_INTERVAL_MS = 100;
const SLOW_INTERVAL_MS = 300;
const SETTLE_MS = 2000;
const IS_IOS = Platform.OS === 'ios';
const analysisInterval = createSynchronizable(FAST_INTERVAL_MS);
// Shared with the camera worklet so it avoids resizing/copying frames while JS extraction
// is busy or recognition is saturated, and skips the 480x640 recognition copy on empty tables.
const skipFrameResize = createSynchronizable(false);
const needRecognitionFrame = createSynchronizable(true);
/** One scanner screen at a time, like `timeline`. */
const pace = { activeAt: 0, empty: false, settled: false };
function keepPace(active: boolean) {
  const now = Date.now();
  if (active) pace.activeAt = now;
  const interval = now - pace.activeAt < SETTLE_MS ? FAST_INTERVAL_MS : SLOW_INTERVAL_MS;
  if (analysisInterval.getDirty() !== interval) analysisInterval.setBlocking(interval);
}

/** What the frame shows, as far as the scan frame's colour and hint care (a string, so React skips repeats). */
type FrameLook = 'none' | 'card' | 'invalid_quadrilateral' | 'ambiguous_card_geometry';
/** The same lock (status and card) keeps the old state, so a locked card doesn't re-render the screen every frame. */
const sameLock = (a: LockState, b: LockState) =>
  a.status === 'locked' ? b.status === 'locked' && a.guess.oracleId === b.guess.oracleId : b.status !== 'locked';

interface FrameRuntimeState {
  lastAnalyzedAt: number;
  received: number;
  analyzed: number;
  latencySumMs: number;
  batchStartedAt: number;
  consecutiveGpuErrors: number;
  consecutiveRecErrors: number;
}

interface CameraAxes {
  originX: number;
  originY: number;
  xAxisX: number;
  xAxisY: number;
  yAxisX: number;
  yAxisY: number;
}

type ResizeBackend = 'native' | 'cpu';

interface ExtractorJob {
  pixels: Float32Array;
  width: number;
  height: number;
  bufferWidth: number;
  bufferHeight: number;
  orientation: Frame['orientation'];
  isMirrored: boolean;
  cameraAxes: CameraAxes;
  resizeMs: number;
  resizeBackend: ResizeBackend;
  /** Upright frame copy for the artwork crop; null when it could not be captured. */
  recognitionImage: RgbImage | null;
  /** Compact raw plane snapshot for CPU fallback, converted only when extraction accepts a card. */
  recognitionSnapshot: RawFrameSnapshot | null;
  /** Date.now() when the camera frame arrived. */
  capturedAt: number;
}

interface RecognitionJob {
  artworkRetry: boolean;
  image: RgbImage | null;
  snapshot: RawFrameSnapshot | null;
  corners: NormalizedPoint[];
  /** The frame is upside down (see TrainingCapture.upsideDown). */
  upsideDown: boolean;
  capturedAt: number;
}

/**
 * Debug log of one scan: when each step happened, from the camera frame where the card first showed up to its pill,
 * and what the frames in between cost. Logged (console.debug, not sent by the remote log) when the card is added.
 */
interface ScanTimeline {
  start: number;
  /** Capture time of the first frame without a card since one was seen; CARD_GONE_MS of that starts a new scan. */
  gone?: number;
  corners?: number;
  match?: number;
  lock?: number;
  /** How the frame that locked found the card. */
  lockMethod?: string;
  named?: number;
  printing?: number;
  /** Set once the card is added: a match for another card after that starts a new scan. */
  added?: string;
  extractions: number;
  extractMs: number;
  waitMs: number;
  recognitions: number;
  rejected: number;
  recognizeMs: number;
  /** Frames the artwork model was unsure of, whose title was read. */
  titleReads: number;
  titleMs: number;
}
const CARD_GONE_MS = 300;
const newTimeline = (start: number): ScanTimeline => ({
  start,
  extractions: 0,
  extractMs: 0,
  waitMs: 0,
  recognitions: 0,
  rejected: 0,
  recognizeMs: 0,
  titleReads: 0,
  titleMs: 0,
});
const mean = (total: number, count: number) => Math.round(total / Math.max(1, count));
/** The scan in view (one scanner screen at a time). */
let timeline: ScanTimeline | null = null;

let askedThisRun = false;

/** How wide the waiting logo is, for the guide's width. */
const LOGO_IN_GUIDE = 0.34;
/** How long the pill naming an added card stays once the card is out of view. */
const ADDED_PILL_MS = 1500;
/** A card in view that isn't recognized after this long gets a refocus on it, at most once per REFOCUS_EVERY_MS. */
const REFOCUS_AFTER_MS = 1000;
const REFOCUS_EVERY_MS = 2000;
/** Camera errors restarted by themselves before the hint shows (per visit and per return to the app). */
const CAMERA_RETRIES = 2;
const subscribeAppState = (onChange: () => void) => {
  const subscription = AppState.addEventListener('change', onChange);
  return () => subscription.remove();
};
export default function ScanScreen() {
  const [isFocused, setIsFocused] = useState(false);
  useFocusEffect(
    useCallback(() => {
      setIsFocused(true);
      // The screen stays on while scanning (hands on the cards, not the phone); other screens dim as usual.
      activateKeepAwakeAsync('scan').catch(() => {}); // no activity yet: it just dims as usual
      return () => {
        setIsFocused(false);
        setE2ELock(null);
        deactivateKeepAwake('scan').catch(() => {});
      };
    }, []),
  );
  // Signed in, the first visit asks whether scan photos may help train the scanner. Once per run: backing out of
  // the question without an answer leaves it for the next start, and nothing uploads meanwhile.
  const router = useRouter();
  const signedIn = useSignedIn();
  const preferences = usePreferences();
  const { trainingPhotosAsked, scanSound, haptics, currency } = preferences;
  useEffect(() => {
    if (!isFocused || !signedIn || trainingPhotosAsked || askedThisRun) return;
    askedThisRun = true;
    router.push('/help-improve');
  }, [isFocused, signedIn, trainingPhotosAsked, router]);
  const { hasPermission, canRequestPermission, requestPermission } =
    useCameraPermission();
  // Ask on first open instead of waiting for a tap; the button below covers a dismissed dialog. Only once the tab is
  // shown: the tabs mount together at launch, and the dialog would otherwise land on the welcome screen.
  useEffect(() => {
    console.log(`camera: permission ${hasPermission ? 'granted' : 'missing'}, can request ${canRequestPermission}`);
    if (isFocused && !hasPermission && canRequestPermission) void requestPermission().catch(() => {});
  }, [isFocused, hasPermission, canRequestPermission, requestPermission]);
  useEffect(() => {
    console.log(`camera: screen ${isFocused ? 'focused' : 'blurred'}`);
  }, [isFocused]);
  // The camera stops while the app is in the background (the phone locked) and starts afresh when it is back: after a
  // long lock Android may have closed it, and resuming the old session left an error until the tab was left and
  // reopened.
  // Not 'background' rather than 'active': iOS goes 'inactive' for Control Center or a banner, and the camera can stay.
  const appActive = useSyncExternalStore(subscribeAppState, () => AppState.currentState !== 'background');
  // A camera error restarts the camera (off, then on) a couple of times before the hint asks the user to do anything.
  const [restarting, setRestarting] = useState(false);
  // Set at once, not on the next render: errors of one burst can all arrive before `restarting` is.
  const restartingNow = useRef(false);
  const retries = useRef(0);
  useEffect(() => {
    retries.current = 0;
  }, [isFocused, appActive]);
  useEffect(() => {
    // Cleared once the camera is back on, not when the timer fires: an error before that render would set
    // `restarting` again in the same batch, the effect wouldn't re-run, and the camera would stay off.
    if (!restarting) {
      restartingNow.current = false;
      return;
    }
    const timer = setTimeout(() => setRestarting(false), 500);
    return () => clearTimeout(timer);
  }, [restarting]);
  const cameraOn = isFocused && appActive && !restarting;
  const cameraRef = useRef<ComponentRef<typeof Camera>>(null);
  const [viewSize, setViewSize] = useState({ width: 0, height: 0 });
  const [guideArea, setGuideArea] = useState<GuideArea | null>(null);
  const [bottomEdge, setBottomEdge] = useState<number | null>(null);
  // The scanner sheet's settings, kept across starts (preferences.ts); release builds have no sheet.
  const showHud = debugTools && preferences.debugHud;
  // Timings and scores are kept in state only while the HUD shows them: otherwise each frame would re-render the screen.
  const showHudRef = useRef(showHud);
  useEffect(() => { showHudRef.current = showHud; }, [showHud]);
  const showCornerLabels = debugTools && preferences.debugCornerLabels;
  // High accuracy: the corner refiner runs on each frame sent to recognition (two small
  // model runs). Off, recognition uses the extractor's corners as they are.
  const highAccuracy = !debugTools || preferences.highAccuracy;
  const modelUpdateStatus = useModelUpdateStatus();
  const highAccuracyRef = useRef(highAccuracy);
  useEffect(() => { highAccuracyRef.current = highAccuracy; }, [highAccuracy]);
  const [refineMs, setRefineMs] = useState<number | null>(null);
  const [refinerError, setRefinerError] = useState<string | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [hud, setHud] = useState<HudStats | null>(null);
  const [extraction, setExtraction] = useState<ExtractionResult | null>(null);
  const [look, setLook] = useState<FrameLook>('none');
  const [overlayPoints, setOverlayPoints] = useState<OverlayPoint[] | null>(
    null,
  );
  const [modelStatus, setModelStatus] = useState('loading extractor');
  // iOS MetalResizerInputTextures requires 420f full-range bi-planar YUV, which VisionCamera only sets for
  // pixelFormat='yuv' (pixelFormat='native' leaves videoSettings empty and lets AVFoundation deliver 420v/HDR).
  // Android tries 'native' (PRIVATE AHardwareBuffer) first, then falls back to 'yuv' while keeping Vulkan active
  // so devices whose YUV ImageReader exposes GPU-sampleable AHardwareBuffers stay on GPU.
  const [useYuvStream, setUseYuvStream] = useState(IS_IOS);
  const [useCpuResize, setUseCpuResize] = useState(false);
  const [nativeResolution, setNativeResolution] = useState(0);
  const useYuvStreamRef = useRef(useYuvStream);
  const nativeResolutionRef = useRef(nativeResolution);
  const refusedNativeResolutionsRef = useRef<string[]>([]);
  useEffect(() => {
    useYuvStreamRef.current = useYuvStream;
    nativeResolutionRef.current = nativeResolution;
  }, [nativeResolution, useYuvStream]);
  // The default handler only console.errors, which a release build hides behind a black preview.
  const [cameraError, setCameraError] = useState<string | null>(null);
  const [resizeNote, setResizeNote] = useState<string | null>(null);
  const [recognizerStatus, setRecognizerStatus] = useState('loading artwork');
  const [recognition, setRecognition] = useState<ArtworkRecognition | null>(
    null,
  );
  const [lock, setLock] = useState<LockState>({ status: 'searching' });
  // A chime and a buzz for each card added.
  // expo-audio's default mode mixes with other apps' audio and respects iOS silent mode.
  const chime = useAudioPlayer(require('../../../assets/sounds/card-identified.wav'));
  const gold = useAudioPlayer(require('../../../assets/sounds/card-valuable.wav'));
  const burst = useAudioPlayer(require('../../../assets/sounds/card-starburst.wav'));
  const nova = useAudioPlayer(require('../../../assets/sounds/card-supernova.wav'));
  const [flying, setFlying] = useState<{ key: string; uri: string | null; preview: string | null; spot: CardSpot } | null>(null);
  const [flash, setFlash] = useState<ScanFlash | null>(null);
  useScannerRefresh(cameraOn, flash !== null);
  useEffect(() => {
    if (profileScans && flash && cameraOn) profileWindow(flash.tier, flash.tier === 3 ? 1670 : flash.tier === 2 ? 1280 : 1200);
  }, [cameraOn, flash]);
  useEffect(() => {
    if (!flash || !cameraOn) return;
    const player = flash.tier === 3 ? nova : flash.tier === 2 ? burst : gold;
    let active = true;
    if (scanSound) {
      chime.pause();
      void player.seekTo(0).then(() => { if (active) player.play(); }).catch(error => console.warn('scan sound', error));
    }
    const beats = flash.tier === 3 ? [0, 100, 260] : flash.tier === 2 ? [0, 140] : [0];
    const timers = haptics ? beats.map(delay => setTimeout(() => {
      void Haptics.impactAsync(flash.tier === 1 ? Haptics.ImpactFeedbackStyle.Medium : Haptics.ImpactFeedbackStyle.Heavy);
    }, delay)) : [];
    // Reduced Motion can finish animations immediately. Let the sound and haptics finish independently.
    const end = setTimeout(() => setFlash(current => current === flash ? null : current),
      flash.tier === 3 ? 1850 : flash.tier === 2 ? 1400 : 1200);
    return () => {
      active = false;
      clearTimeout(end);
      timers.forEach(clearTimeout);
      if (scanSound) player.pause();
    };
  }, [flash, cameraOn, haptics, scanSound, chime, gold, burst, nova]);
  useEffect(() => {
    if (cameraOn) return () => { setFlash(null); setFlying(null); };
  }, [cameraOn]);
  // Each card goes in the tray once per visit (src/scan/visit-tracker.ts). It is named (pill, chime) as soon as it is
  // recognized, which needs no signal, and joins the tray once the API has sent its printing: the price, picture and
  // set. Offline it waits for the connection to come back (src/scan/tray.ts).
  const [visit] = useState(createVisitTracker);
  const [visitNote, setVisitNote] = useState(visit.note);
  const [named, setNamed] = useState<{ oracleId: string; name: string } | null>(null);
  // Never retain the recognition frame in React state. It belongs only to this lookup.
  const announce = useCallback(() => {
    if (!cameraOn) return;
    if (scanSound) {
      chime.seekTo(0);
      chime.play();
    }
    if (haptics) void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
  }, [cameraOn, scanSound, chime, haptics]);
  // A card joining the tray (from the camera, or deckino://e2e-scan) flies into it. Only a new card: + and an undone
  // removal don't (tray keys only grow), nor one that joined once the signal came back.
  const tray = useTray();
  // The card in view: the camera's lock, or in dev and E2E builds the one deckino://e2e-scan sent.
  const e2eLock = useE2ELock();
  const [added, setAdded] = useState<TrayCard | null>(null);
  const [tier, setTier] = useState<AlertTier>(0);
  const newestKey = useRef(Number(tray.at(-1)?.key ?? -1));
  useEffect(() => {
    const newest = tray.at(-1);
    if (!newest || Number(newest.key) <= newestKey.current) return;
    const previous = newestKey.current;
    newestKey.current = Number(newest.key);
    let i = tray.length - 1;
    while (i >= 0 && tray[i].late && Number(tray[i].key) > previous) i--;
    const last = tray[i];
    if (!last || Number(last.key) <= previous) return;
    setAdded(last);
    const preview = takePreview(last.key);
    const level = alertTier(trayPrice(last, preferences), preferences.alertsEnabled ? preferences.alertPrices : null);
    setTier(level);
    if (cameraOn) {
      if (profileScans) {
        const now = Date.now();
        recordScanMetric(`scan tier=${level} lookupMs=${timeline?.named ? now - timeline.named : 'unknown'} toTrayMs=${timeline ? now - timeline.start : 'unknown'}`);
        if (level === 0) profileWindow(0, 500);
      }
      const detected = overlayPoints && overlayPoints.length === 4 && overlayPoints.every(p => Number.isFinite(p.x) && Number.isFinite(p.y))
        ? {
            x: overlayPoints.reduce((sum, p) => sum + p.x, 0) / 4,
            y: overlayPoints.reduce((sum, p) => sum + p.y, 0) / 4,
            width: Math.hypot(overlayPoints[1].x - overlayPoints[0].x, overlayPoints[1].y - overlayPoints[0].y),
            angle: Math.atan2(overlayPoints[1].y - overlayPoints[0].y, overlayPoints[1].x - overlayPoints[0].x),
          }
        : null;
      const spot = detected && detected.width > 30 ? detected : {
        x: viewSize.width / 2,
        y: guideArea ? guideArea.y + guideArea.height / 2 : viewSize.height / 2,
        width: Math.max(1, guideArea ? guideWidth(guideArea) : viewSize.width * .72),
      };
      setFlying({ key: last.key, uri: last.printing.smallImage ?? last.printing.image, preview, spot });
      setFlash(level ? { key: last.key, tier: level, spot } : null);
    }
    const t = timeline;
    if (t && t.added === undefined) {
      t.added = last.printing.oracleId;
      t.printing ??= Date.now();
      const at = (time?: number) => (time === undefined ? '-' : `+${time - t.start}`);
      console.debug(
        `scan: ${last.printing.name} added ${Date.now() - t.start} ms after it showed · corners ${at(t.corners)} · first match ${at(t.match)} · lock ${at(t.lock)}${t.lockMethod === undefined ? '' : ` via ${t.lockMethod}`} · named ${at(t.named)} · printing ${at(t.printing)} | ${t.extractions} extractions, ${mean(t.extractMs, t.extractions)} ms each + ${mean(t.waitMs, t.extractions)} ms queued · ${t.recognitions} recognitions (${t.rejected} no match), ${mean(t.recognizeMs, t.recognitions)} ms each · ${t.titleReads} title reads, ${mean(t.titleMs, t.titleReads)} ms each`,
      );
    }
    // Once per new card; it reads this render's settings and whether the camera is showing.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tray]);
  const seenOracleId = lock.status === 'locked' ? lock.guess.oracleId : e2eLock?.oracleId;
  // The pill names the card just recognized (or added by deckino://e2e-scan), with its price once it is in the tray,
  // and stays while the card is in view and a moment after.
  const pill = named ?? (added && { oracleId: added.printing.oracleId, name: added.printing.name });
  const pillCard = added !== null && added.printing.oracleId === pill?.oracleId ? added : null;
  const pillShown = pill !== null;
  const pillInView = pillShown && pill.oracleId === seenOracleId;
  useEffect(() => {
    if (!pillShown || pillInView) return;
    const timer = setTimeout(() => {
      setNamed(null);
      setAdded(null);
    }, ADDED_PILL_MS);
    return () => clearTimeout(timer);
  }, [pillShown, pillInView]);
  // A card in view that the scanner can't name for a while may be out of focus: focus on it (back to continuous
  // autofocus by itself a few seconds later). Tap to focus still works too.
  const refocus = useRef({ since: 0, seen: 0, last: 0 });
  useEffect(() => {
    const state = refocus.current;
    if (!cameraOn || seenOracleId) {
      state.since = 0;
      state.seen = 0;
      return;
    }
    if (overlayPoints === null) return;
    const now = Date.now();
    // A frame or two without corners (common for a blurry card) doesn't restart the wait; a longer gap does.
    if (now - state.seen > REFOCUS_AFTER_MS) state.since = now;
    state.seen = now;
    if (now - state.since < REFOCUS_AFTER_MS || now - state.last < REFOCUS_EVERY_MS) return;
    state.last = now;
    // Kept on the preview: the corners may lie a little past its edges (mapCornersToView), where no point can focus.
    const centre = (axis: 'x' | 'y', size: number) =>
      Math.min(size, Math.max(0, overlayPoints.reduce((sum, point) => sum + point[axis], 0) / overlayPoints.length));
    cameraRef.current
      ?.focusTo({ x: centre('x', viewSize.width), y: centre('y', viewSize.height) }, { responsiveness: 'snappy', autoResetAfter: 3 })
      .catch((error: unknown) => console.debug('camera: refocus failed', error));
  }, [cameraOn, overlayPoints, seenOracleId, viewSize.width, viewSize.height]);
  const uploadEnabled = useTrainingUploads();
  const trainingSettings = useTrainingUploadSettings();
  const [uploadStatus, setUploadStatus] = useState('training uploads: none yet');
  const trainingSettingsRef = useRef(trainingSettings);
  useEffect(() => { trainingSettingsRef.current = trainingSettings; }, [trainingSettings]);
  const uploader = useRef<ReturnType<typeof createTrainingUploader> | null>(null);
  useEffect(() => {
    if (!uploadEnabled || !trainingSettings.enabled) return;
    const active = createTrainingUploader(setUploadStatus, () => trainingSettingsRef.current);
    uploader.current = active;
    return () => {
      uploader.current = null;
      active.dispose();
    };
  }, [uploadEnabled, trainingSettings.enabled]);
  useEffect(() => {
    uploader.current?.setActive(appActive);
  }, [appActive, uploadEnabled, trainingSettings.enabled]);
  useEffect(() => { uploader.current?.trayChanged(tray); }, [tray]);
  const recognizerRef = useRef<ArtworkRecognizer | null>(null);
  // The card-name reader for frames the artwork model is unsure of; scanning works without it.
  const titleRef = useRef<TitleFallback | null>(null);
  const voterRef = useRef(createTemporalVoter(VOTER_CONFIG));
  const extractorRef = useRef<LoadedExtractor | null>(null);
  const busyRef = useRef(false);
  const latestJob = useRef<ExtractorJob | null>(null);
  // Recognition has its own queue so it runs natively alongside the next extraction.
  const recognitionBusyRef = useRef(false);
  const latestRecognition = useRef<RecognitionJob | null>(null);
  const syncWorkletGates = useCallback(() => {
    const recSaturated = recognitionBusyRef.current && latestRecognition.current !== null;
    const skip = busyRef.current || recSaturated;
    if (skipFrameResize.getDirty() !== skip) skipFrameResize.setBlocking(skip);
    const needRec = !pace.empty && !recSaturated;
    if (needRecognitionFrame.getDirty() !== needRec) needRecognitionFrame.setBlocking(needRec);
  }, []);
  // Back on the tab (or in the app), the first card is looked for at full speed.
  useEffect(() => {
    if (cameraOn) {
      pace.empty = false;
      keepPace(true);
      syncWorkletGates();
    }
  }, [cameraOn, syncWorkletGates]);

  const resizerState = useResizer({
    width: INPUT_SIZE,
    height: INPUT_SIZE,
    channelOrder: 'rgb',
    dataType: 'float32',
    scaleMode: 'contain',
    pixelLayout: 'planar',
  });
  const resizer =
    resizerState.state === 'ready' ? resizerState.resizer : null;
  const recognitionResizerState = useResizer({
    width: RECOGNITION_FRAME.width,
    height: RECOGNITION_FRAME.height,
    channelOrder: 'rgb',
    dataType: 'uint8',
    scaleMode: 'stretch',
    pixelLayout: 'planar',
  });
  const recognitionResizer =
    recognitionResizerState.state === 'ready'
      ? recognitionResizerState.resizer
      : null;
  const resizerStateRef = useRef(resizerState);
  const recognitionResizerStateRef = useRef(recognitionResizerState);
  useEffect(() => {
    resizerStateRef.current = resizerState;
    recognitionResizerStateRef.current = recognitionResizerState;
  }, [recognitionResizerState, resizerState]);
  useEffect(() => {
    const errMsg = recognitionResizerState.state === 'error' ? recognitionResizerState.error.message : '';
    console.log(`recognition resizer: ${recognitionResizerState.state}`, errMsg);
    recordFallbackBreadcrumb(`recognition resizer: ${recognitionResizerState.state}${errMsg ? ` (${errMsg})` : ''}`);
    if (recognitionResizerState.state === 'error') {
      const target = NATIVE_RESOLUTIONS[nativeResolutionRef.current] ?? CommonResolutions.VGA_4_3;
      reportCpuFallback(errMsg.split(/\.\s/)[0] || 'recognition resizer init failed', {
        stage: 'recognition_resizer_init',
        errorMessage: errMsg,
        errorStack: recognitionResizerState.error.stack,
        streamPixelFormat: useYuvStreamRef.current ? 'yuv' : 'native',
        nativeResolutionIndex: nativeResolutionRef.current,
        nativeResolutionAttempted: `${target.width}x${target.height}`,
        refusedNativeResolutions: [...refusedNativeResolutionsRef.current],
        resizerState: resizerStateRef.current.state,
        resizerError:
          resizerStateRef.current.state === 'error' ? resizerStateRef.current.error.message : undefined,
        recognitionResizerState: recognitionResizerState.state,
        recognitionResizerError: errMsg,
        extractorDelegate: extractorRef.current?.delegate,
        recognizerDelegate: recognizerRef.current?.delegate,
      });
    }
  }, [recognitionResizerState]);

  const firstFrameLogged = useRef(false);
  const applyHud = useCallback((stats: HudStats) => {
    if (profileScans) {
      recordScanMetric(`cameraFps=${stats.cameraFps.toFixed(1)} analysisFps=${stats.analysisFps.toFixed(1)} resizeMs=${stats.latencyMs.toFixed(1)}`);
    }
    if (!firstFrameLogged.current) {
      firstFrameLogged.current = true;
      console.log(`camera: first analysed frame ${stats.width}x${stats.height}`);
    }
    if (showHudRef.current) setHud(stats);
  }, []);
  const logGpuRetry = useCallback((message: string) => {
    console.warn(`Deckino: transient GPU resize error (${message})`);
    recordFallbackBreadcrumb(`transient GPU error: ${message}`);
  }, []);
  const applyExtraction = useCallback(
    (result: ExtractionResult) => {
      if (showHudRef.current) setExtraction(result);
      const reason = result.rejectionReason;
      setLook(
        result.accepted
          ? 'card'
          : reason === 'invalid_quadrilateral' || reason === 'ambiguous_card_geometry'
            ? reason
            : 'none',
      );
      const empty = reason === 'presence_below_threshold';
      visit.frame(empty, Date.now());
      setVisitNote(visit.note);
      const changed = empty !== pace.empty;
      pace.empty = empty;
      if (empty) pace.settled = false;
      keepPace(changed || (result.accepted && !pace.settled));
      syncWorkletGates();
    },
    [syncWorkletGates, visit],
  );
  const cpuFallbackRef = useRef(false);
  const enableCpuResize = useCallback(
    (
      reason: string,
      diagnostic?: {
        stage: FallbackStage;
        errorMessage?: string;
        errorStack?: string;
        consecutiveErrors?: number;
        frame?: FailingFrameInfo | null;
      },
    ) => {
      if (cpuFallbackRef.current) return;
      cpuFallbackRef.current = true;
      console.warn(`Deckino: falling back to CPU resize (${reason})`);
      recordFallbackBreadcrumb(`fallback to CPU: ${reason}`);
      const target = NATIVE_RESOLUTIONS[nativeResolutionRef.current] ?? CommonResolutions.VGA_4_3;
      reportCpuFallback(reason, {
        stage: diagnostic?.stage ?? 'extractor_resize',
        errorMessage: diagnostic?.errorMessage ?? reason,
        errorStack: diagnostic?.errorStack,
        streamPixelFormat: useYuvStreamRef.current ? 'yuv' : 'native',
        nativeResolutionIndex: nativeResolutionRef.current,
        nativeResolutionAttempted: `${target.width}x${target.height}`,
        refusedNativeResolutions: [...refusedNativeResolutionsRef.current],
        resizerState: resizerStateRef.current.state,
        resizerError:
          resizerStateRef.current.state === 'error' ? resizerStateRef.current.error.message : undefined,
        recognitionResizerState: recognitionResizerStateRef.current.state,
        recognitionResizerError:
          recognitionResizerStateRef.current.state === 'error'
            ? recognitionResizerStateRef.current.error.message
            : undefined,
        extractorDelegate: extractorRef.current?.delegate,
        recognizerDelegate: recognizerRef.current?.delegate,
        consecutiveErrors: diagnostic?.consecutiveErrors,
        frame: diagnostic?.frame ?? null,
      });
      setUseYuvStream(true);
      setUseCpuResize(true);
      setResizeNote(`cpu resize: ${reason}`);
    },
    [],
  );

  useEffect(() => {
    const errMsg = resizerState.state === 'error' ? resizerState.error.message : '';
    console.log(`gpu resizer: ${resizerState.state}`, errMsg);
    recordFallbackBreadcrumb(`gpu resizer: ${resizerState.state}${errMsg ? ` (${errMsg})` : ''}`);
    if (resizerState.state === 'error') {
      enableCpuResize(
        errMsg.split(/\.\s/)[0] || 'vulkan unavailable',
        {
          stage: 'resizer_init',
          errorMessage: errMsg,
          errorStack: resizerState.error.stack,
        },
      );
    }
  }, [enableCpuResize, resizerState]);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const loaded = await getExtractor();
        if (cancelled) {
          return;
        }
        extractorRef.current = loaded;
        setModelStatus(`extractor: ${loaded.manifest.model_version}${loaded.files ? ' (downloaded)' : ''}`);
        console.log(`Deckino extractor session: ${loaded.delegate}`);
      } catch (error) {
        console.error('extractor failed to load', error);
        setModelStatus(
          `extractor failed: ${error instanceof Error ? error.message : String(error)}`,
        );
      }
    })();
    return () => {
      cancelled = true;
      extractorRef.current = null;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const loaded = await getArtworkRecognizer();
        if (cancelled) {
          return;
        }
        recognizerRef.current = loaded;
        setRecognizerStatus(
          `artwork: ${loaded.modelVersion}${downloadedModel('artwork') ? ' (downloaded)' : ''} · ${loaded.delegate}`,
        );
        console.log(`Deckino artwork recognizer session: ${loaded.delegate}`);
        try {
          const title = await getTitleFallback();
          if (!cancelled) titleRef.current = title;
        } catch (error) {
          console.error('title reader failed to load', error);
        }
      } catch (error) {
        console.error('artwork recognizer failed to load', error);
        setRecognizerStatus(
          `artwork failed: ${error instanceof Error ? error.message : String(error)}`,
        );
      }
    })();
    return () => {
      cancelled = true;
      recognizerRef.current = null;
      titleRef.current = null;
    };
  }, []);

  const lastMappedRef = useRef<{
    corners: NonNullable<ExtractionResult['corners']>;
    job: ExtractorJob;
  } | null>(null);

  const mapCornersToView = useCallback(
    (
      corners: NonNullable<ExtractionResult['corners']>,
      job: ExtractorJob,
    ): OverlayPoint[] | null => {
      if (viewSize.width < 2 || viewSize.height < 2) {
        return null;
      }
      const covered = corners.map((corner) => {
        const mapped = coverMap(
          corner.x,
          corner.y,
          job.width,
          job.height,
          viewSize.width,
          viewSize.height,
        );
        return { ...mapped, name: corner.name };
      });
      const preview = cameraRef.current;
      // On iOS with enablePhysicalBufferRotation, VisionCamera's convertFramePointToCameraPoint returns upright
      // normalized buffer coords while AVCaptureVideoPreviewLayer.layerPointConverted(fromCaptureDevicePoint:) expects
      // landscape-sensor coords, rotating the overlay 90° CW. Preview and frame output share the same activeFormat
      // FOV with resizeAspectFill, so coverMap matches the preview directly.
      if (Platform.OS === 'ios' || preview == null) {
        return covered;
      }
      try {
        const converted = corners.map((corner) => {
          const buffer = uprightToBufferUv(
            corner.x,
            corner.y,
            job.orientation,
            job.isMirrored,
          );
          const axes = job.cameraAxes;
          const cameraPoint = {
            x:
              axes.originX +
              (axes.xAxisX - axes.originX) * buffer.u +
              (axes.yAxisX - axes.originX) * buffer.v,
            y:
              axes.originY +
              (axes.xAxisY - axes.originY) * buffer.u +
              (axes.yAxisY - axes.originY) * buffer.v,
          };
          const view = preview.convertCameraPointToViewPoint(cameraPoint);
          return { x: view.x, y: view.y, name: corner.name };
        });
        const inView = converted.every(
          (point) =>
            Number.isFinite(point.x) &&
            Number.isFinite(point.y) &&
            point.x >= -viewSize.width * 0.2 &&
            point.x <= viewSize.width * 1.2 &&
            point.y >= -viewSize.height * 0.2 &&
            point.y <= viewSize.height * 1.2 &&
            (Math.abs(point.x) > 4 || Math.abs(point.y) > 4),
        );
        return inView ? converted : covered;
      } catch {
        return covered;
      }
    },
    [viewSize.height, viewSize.width],
  );

  useEffect(() => {
    const pending = lastMappedRef.current;
    if (pending === null || viewSize.width < 2) {
      return;
    }
    setOverlayPoints(mapCornersToView(pending.corners, pending.job));
  }, [mapCornersToView, viewSize.height, viewSize.width]);

  const drainRecognition = useCallback(async function drainRecognition() {
    if (recognitionBusyRef.current) {
      return;
    }
    recognitionBusyRef.current = true;
    syncWorkletGates();
    try {
      while (latestRecognition.current !== null) {
        const job = latestRecognition.current;
        latestRecognition.current = null;
        syncWorkletGates();
        const recognizer = recognizerRef.current;
        if (recognizer === null) {
          continue;
        }
        const started = Date.now();
        const image: RgbImage | null =
          job.image ??
          (job.snapshot !== null
            ? {
                data: stretchSnapshotToPlanarRgbU8(
                  job.snapshot,
                  RECOGNITION_FRAME.width,
                  RECOGNITION_FRAME.height,
                ),
                width: RECOGNITION_FRAME.width,
                height: RECOGNITION_FRAME.height,
                layout: 'planar',
              }
            : null);
        if (image === null) {
          continue;
        }
        let corners = job.corners;
        let refinedIn: number | null = null;
        if (job.artworkRetry || highAccuracyRef.current) {
          const refineStarted = Date.now();
          try {
            corners = (await refineFrameCorners(image, job.corners)).corners;
            refinedIn = Date.now() - refineStarted;
            setRefinerError(null);
          } catch (error) {
            // Recognition still runs on the extractor's corners.
            setRefinerError(`refiner failed: ${error instanceof Error ? error.message : String(error)}`);
          }
        }
        // A competing outline may name a card, but must never trigger OCR or a set override.
        if (job.artworkRetry && refinedIn === null) {
          const miss = voterRef.current(null, Date.now());
          setLock((current) => (sameLock(current, miss) ? current : miss));
          continue;
        }
        const identified = await identify(recognizer, job.artworkRetry ? null : titleRef.current, image, corners);
        const recognized = identified.recognition;
        const decision = recognized.decision;
        if (showHudRef.current) {
          setRecognition(recognized);
          setRefineMs(refinedIn);
        }
        const guess: CardGuess | null =
          identified.oracleId === null
            ? null
            : {
                oracleId: identified.oracleId,
                cardName: identified.name,
                confidence: identified.confidence,
                illustrationId: identified.illustrationId,
                method: identified.method,
              };
        if (guess !== null) preloadScan(guess);
        const lockState = voterRef.current(guess, Date.now());
        setLock((current) => (sameLock(current, lockState) ? current : lockState));
        if (lockState.status === 'locked') {
          const { oracleId, cardName: name, illustrationId } = lockState.guess;
          if (visit.locked(oracleId, Date.now())) {
            setNamed({ oracleId, name });
            setFlash(null);
            announce();
            if (timeline) timeline.named ??= Date.now();
            const card = { oracleId, name, illustrationId };
            const lookup = scanToTray(card, !job.artworkRetry && guess?.oracleId === oracleId ? { image, corners } : undefined);
            uploader.current?.begin(card, lookup);
          }
          setVisitNote(visit.note);
        }
        pace.settled = lockState.status === 'locked' && guess !== null && guess.oracleId === lockState.guess.oracleId;
        keepPace(!pace.settled);
        const done = Date.now();
        const previous = timeline;
        if (previous?.added !== undefined && guess !== null && guess.oracleId !== previous.added) {
          timeline = newTimeline(job.capturedAt); // the next card slid in without a gap
        }
        const t = timeline;
        if (t) {
          t.recognitions += 1;
          t.recognizeMs += done - started;
          if (guess === null) t.rejected += 1;
          else t.match ??= done;
          if (lockState.status === 'locked' && t.lock === undefined) {
            t.lock = done;
            t.lockMethod = lockState.guess.method;
          }
          if (identified.titleMs !== null) {
            t.titleReads += 1;
            t.titleMs += identified.titleMs;
          }
        }
        if (showHudRef.current) console.debug(
          `artwork ${decision.candidate.name} ${decision.score.toFixed(2)}${decision.rejected ? ' no match' : ''}${identified.titleText === null ? '' : ` · title "${identified.titleText}" ${identified.titleMs} ms → ${guess === null ? 'no match' : `${guess.cardName} (${identified.method})`}`} · ${refinedIn === null ? 'no refine' : `${refinedIn} refine`} / ${recognized.timings.prepareMs} prepare / ${recognized.timings.inferMs} infer ms · ${done - job.capturedAt} ms after capture · ${lockState.status}`,
        );
        // Locked cards and unidentified card-shaped frames feed the Toolbox review queues.
        // A locked frame counts only when this frame itself names the locked card: the
        // lock outlives a card swap by a few frames, and those must not be labelled with it.
        if (!job.artworkRetry && uploader.current !== null) {
          const locked =
            lockState.status === 'locked' && guess !== null && guess.oracleId === lockState.guess.oracleId
              ? lockState.guess.oracleId
              : null;
          uploader.current.offer(
            job.corners,
            // Every frame the artwork model was unsure of is worth sending, title match or not, as before the reader:
            // a flickering title match must not reset the uploader's still-frame streak.
            locked !== null || decision.rejected
              ? {
                  image,
                  corners,
                  kind: locked !== null ? 'locked' : 'unidentified',
                  subject: locked ?? 'unidentified',
                  candidates: decision.candidates,
                  predictedOracleId: locked,
                  recognitionMethod: identified.method,
                  titleText: identified.titleText,
                  upsideDown: job.upsideDown,
                  modelVersion: recognizer.modelVersion,
                  extractorVersion: extractorRef.current?.manifest.model_version ?? '',
                }
              : null,
          );
        }
      }
    } catch (error) {
      setRecognizerStatus(
        `recognize failed: ${error instanceof Error ? error.message : String(error)}`,
      );
    } finally {
      recognitionBusyRef.current = false;
      syncWorkletGates();
      if (latestRecognition.current !== null) {
        void drainRecognition();
      }
    }
  }, [syncWorkletGates, visit, announce]);

  const drainJobs = useCallback(async function drainJobs() {
    if (busyRef.current) {
      return;
    }
    busyRef.current = true;
    syncWorkletGates();
    try {
      while (latestJob.current !== null) {
        const job = latestJob.current;
        latestJob.current = null;
        const loadedExtractor = extractorRef.current;
        if (loadedExtractor === null) {
          continue;
        }
        // While a card is being recognized and the next frame for it is ready, finding corners on more frames would
        // only slow both models down: they share the CPU.
        if (recognitionBusyRef.current && latestRecognition.current !== null) {
          continue;
        }
        const started = Date.now();
        const result = await runExtractor(
          loadedExtractor,
          job.pixels,
          job.width,
          job.height,
          job.resizeMs,
        );
        applyExtraction(result);
        const done = Date.now();
        if (timeline && result.rejectionReason === 'presence_below_threshold') timeline.gone ??= job.capturedAt;
        if (result.accepted) {
          if (timeline === null || (timeline.gone !== undefined && job.capturedAt - timeline.gone > CARD_GONE_MS)) {
            timeline = newTimeline(job.capturedAt);
          }
          const t = timeline;
          t.gone = undefined;
          t.corners ??= done;
          t.extractions += 1;
          t.extractMs += done - started;
          t.waitMs += started - job.capturedAt;
        }
        if (showHudRef.current) console.debug(
          `extract ${result.timings.resizeMs.toFixed(0)} resize / ${result.timings.inferMs} infer / ${result.timings.decodeMs.toFixed(0)} decode ms · queued ${started - job.capturedAt} ms · ${result.accepted ? 'card' : (result.rejectionReason ?? 'no card')}`,
        );
        if (result.corners === null) {
          lastMappedRef.current = null;
          setOverlayPoints(null);
        } else {
          lastMappedRef.current = { corners: result.corners, job };
          setOverlayPoints(mapCornersToView(result.corners, job));
        }

        // Keep only the newest frame. Retry a competing outline once through the
        // refiner and artwork model, under the same temporal vote requirement.
        if ((result.accepted || result.artworkRetry) && result.corners !== null) {
          if (job.recognitionImage !== null || job.recognitionSnapshot !== null) {
            latestRecognition.current = {
              artworkRetry: result.artworkRetry,
              image: job.recognitionImage,
              snapshot: job.recognitionSnapshot,
              corners: result.corners,
              capturedAt: job.capturedAt,
              // The GPU resizer turns a sideways sensor frame the opposite way to the
              // phone's real up, so its "upright" frame is upside down (seen on Android,
              // 2026-10). The models don't mind; training photos should be upright.
              upsideDown:
                job.resizeBackend === 'native' &&
                (job.orientation === 'left' || job.orientation === 'right'),
            };
            syncWorkletGates();
            void drainRecognition();
          }
        } else {
          latestRecognition.current = null;
          syncWorkletGates();
          setRecognition(null);
          const lockState = voterRef.current(null, Date.now());
          setLock((current) => (sameLock(current, lockState) ? current : lockState));
        }
      }
    } catch (error) {
      setModelStatus(
        `infer failed: ${error instanceof Error ? error.message : String(error)}`,
      );
    } finally {
      busyRef.current = false;
      syncWorkletGates();
      if (latestJob.current !== null) {
        void drainJobs();
      }
    }
  }, [applyExtraction, drainRecognition, mapCornersToView, syncWorkletGates]);

  const enqueueJob = useCallback(
    (job: ExtractorJob) => {
      latestJob.current = job;
      void drainJobs();
    },
    [drainJobs],
  );

  const onFrame = useCallback(
    (frame: Frame) => {
      'worklet';
      const analysisIntervalMs = analysisInterval.getDirty();
      const hudIntervalMs = 500;
      const runtime = globalThis as typeof globalThis & {
        __deckinoPipeline?: FrameRuntimeState;
      };
      if (runtime.__deckinoPipeline === undefined) {
        runtime.__deckinoPipeline = {
          lastAnalyzedAt: 0,
          received: 0,
          analyzed: 0,
          latencySumMs: 0,
          batchStartedAt: 0,
          consecutiveGpuErrors: 0,
          consecutiveRecErrors: 0,
        };
      }
      const pipeline = runtime.__deckinoPipeline;
      const now = Date.now();
      pipeline.received += 1;
      if (now - pipeline.lastAnalyzedAt < analysisIntervalMs || skipFrameResize.getDirty()) {
        frame.dispose();
        return;
      }

      const cpuResize = useCpuResize;
      const resizeBackend: ResizeBackend = cpuResize ? 'cpu' : 'native';
      if (!cpuResize && resizer == null) {
        frame.dispose();
        return;
      }

      pipeline.lastAnalyzedAt = now;
      const resizeStarted = Date.now();
      let pixels: Float32Array | null = null;
      const oriented = orientedFrameSize(
        frame.width,
        frame.height,
        frame.orientation,
      );
      let width = oriented.width;
      let height = oriented.height;
      let cameraAxes: CameraAxes = {
        originX: 0,
        originY: 0,
        xAxisX: 1,
        xAxisY: 0,
        yAxisX: 0,
        yAxisY: 1,
      };
      if (!IS_IOS) {
        try {
          const origin = frame.convertFramePointToCameraPoint({ x: 0, y: 0 });
          const xAxis = frame.convertFramePointToCameraPoint({
            x: frame.width,
            y: 0,
          });
          const yAxis = frame.convertFramePointToCameraPoint({
            x: 0,
            y: frame.height,
          });
          cameraAxes = {
            originX: origin.x,
            originY: origin.y,
            xAxisX: xAxis.x,
            xAxisY: xAxis.y,
            yAxisX: yAxis.x,
            yAxisY: yAxis.y,
          };
        } catch {
          // Keep a 0-1 identity mapping if the Frame cannot convert points.
        }
      }
      const bufferWidth = frame.width;
      const bufferHeight = frame.height;
      const orientation = frame.orientation;
      const isMirrored = frame.isMirrored;
      const captureRecognition = needRecognitionFrame.getDirty();
      let recognitionImage: RgbImage | null = null;
      let recognitionSnapshot: RawFrameSnapshot | null = null;
      if (captureRecognition) {
        try {
          if (!cpuResize && recognitionResizer != null) {
            const resized = recognitionResizer.resize(frame);
            try {
              recognitionImage = {
                data: new Uint8Array(resized.getPixelBuffer().slice(0)),
                width: resized.width,
                height: resized.height,
                layout: 'planar',
              };
            } finally {
              resized.dispose();
            }
            pipeline.consecutiveRecErrors = 0;
          } else if (cpuResize && (frame.hasPixelBuffer || frame.isPlanar)) {
            recognitionSnapshot = captureFrameSnapshot(frame);
          }
        } catch (error) {
          recognitionImage = null;
          recognitionSnapshot = null;
          if (!cpuResize) {
            pipeline.consecutiveRecErrors += 1;
            const message = error instanceof Error ? error.message : String(error);
            if (frame.hasPixelBuffer || frame.isPlanar) {
              try {
                recognitionSnapshot = captureFrameSnapshot(frame);
              } catch {
                // Keep null if snapshot fails too.
              }
            } else if (pipeline.consecutiveRecErrors >= 3 || message.includes('VkResult -13')) {
              const reason = message.includes('VkResult -13')
                ? 'recognition vulkan oom'
                : `recognition ${message.slice(0, 36)}`;
              const frameInfo = captureFailingFrameInfo(frame);
              runOnJS(enableCpuResize)(reason, {
                stage: 'recognition_resize',
                errorMessage: message,
                errorStack: error instanceof Error ? error.stack : undefined,
                consecutiveErrors: pipeline.consecutiveRecErrors,
                frame: frameInfo,
              });
              frame.dispose();
              return;
            }
          }
        }
      }
      try {
        if (!cpuResize && resizer != null) {
          const resized = resizer.resize(frame);
          try {
            pixels = new Float32Array(resized.getPixelBuffer().slice(0));
          } finally {
            resized.dispose();
          }
          pipeline.consecutiveGpuErrors = 0;
        } else if (frame.hasPixelBuffer || frame.isPlanar) {
          const letterboxed = letterboxFrameToPlanarRgb(frame, INPUT_SIZE);
          pixels = letterboxed.pixels;
          width = letterboxed.width;
          height = letterboxed.height;
        }
      } catch (error) {
        const message =
          error instanceof Error ? error.message : String(error);
        const reason = message.includes('VkResult -13')
          ? 'vulkan oom'
          : message.slice(0, 48);
        pipeline.consecutiveGpuErrors += 1;
        // Deterministic HAL/format errors fall back immediately; transient errors require 3 consecutive failures.
        const fatal =
          message.includes('VkResult -13') ||
          message.includes('not sampleable') ||
          message.includes('unsupported') ||
          pipeline.consecutiveGpuErrors >= 3;
        if (fatal) {
          const frameInfo = captureFailingFrameInfo(frame);
          runOnJS(enableCpuResize)(reason, {
            stage: 'extractor_resize',
            errorMessage: message,
            errorStack: error instanceof Error ? error.stack : undefined,
            consecutiveErrors: pipeline.consecutiveGpuErrors,
            frame: frameInfo,
          });
        } else {
          runOnJS(logGpuRetry)(`${pipeline.consecutiveGpuErrors}/3: ${reason}`);
        }
        frame.dispose();
        return;
      }
      frame.dispose();
      if (pixels === null) {
        return;
      }
      const resizeMs = Date.now() - resizeStarted;
      runOnJS(enqueueJob)({
        pixels,
        width,
        height,
        bufferWidth,
        bufferHeight,
        orientation,
        isMirrored,
        cameraAxes,
        resizeMs,
        resizeBackend,
        recognitionImage,
        recognitionSnapshot,
        capturedAt: now,
      });

      pipeline.analyzed += 1;
      pipeline.latencySumMs += resizeMs;
      if (pipeline.batchStartedAt === 0) {
        pipeline.batchStartedAt = now;
      }
      if (now - pipeline.batchStartedAt >= hudIntervalMs) {
        const elapsedS = (now - pipeline.batchStartedAt) / 1000;
        runOnJS(applyHud)({
          cameraFps: pipeline.received / elapsedS,
          analysisFps: pipeline.analyzed / elapsedS,
          latencyMs: pipeline.latencySumMs / Math.max(1, pipeline.analyzed),
          width,
          height,
          recognizerName: '',
          extractorName: '', // hudStats names the extractor
        });
        pipeline.received = 0;
        pipeline.analyzed = 0;
        pipeline.latencySumMs = 0;
        pipeline.batchStartedAt = now;
      }
    },
    [
      applyHud,
      enableCpuResize,
      enqueueJob,
      logGpuRetry,
      recognitionResizer,
      resizer,
      useCpuResize,
    ],
  );

  const frameOutput = useFrameOutput({
    targetResolution: useYuvStream ? CommonResolutions.VGA_4_3 : NATIVE_RESOLUTIONS[nativeResolution],
    pixelFormat: useYuvStream ? 'yuv' : 'native',
    dropFramesWhileBusy: true,
    enablePhysicalBufferRotation: IS_IOS || useYuvStream,
    onFrame,
  });

  const hudStats = useMemo(() => {
    if (hud === null) {
      return {
        cameraFps: 0,
        analysisFps: 0,
        latencyMs: 0,
        width: 0,
        height: 0,
        recognizerName: recognizerStatus,
        extractorName: resizeNote
          ? `${modelStatus} · ${resizeNote}`
          : modelStatus,
        visitLine: visitNote,
      } satisfies HudStats;
    }
    return {
      ...hud,
      recognizerName: recognizerStatus,
      artworkLine:
        recognition === null
          ? undefined
          : `art ${recognition.decision.score.toFixed(2)} ${recognition.decision.candidate.name} · ${refineMs === null ? '' : `refine ${refineMs} + `}${recognition.timings.prepareMs}+${recognition.timings.inferMs} ms`,
      extractorName: resizeNote
        ? `${modelStatus} · ${resizeNote}`
        : modelStatus,
      resizeMs: extraction?.timings.resizeMs,
      inferMs: extraction?.timings.inferMs,
      decodeMs: extraction?.timings.decodeMs,
      presence: extraction?.presence,
      accepted: extraction?.accepted,
      rejectionReason: extraction?.rejectionReason,
      delegate: extraction?.delegate,
      visitLine: visitNote,
    };
  }, [extraction, hud, modelStatus, recognition, recognizerStatus, refineMs, resizeNote, visitNote]);

  // The frame's colour shows how the scan is going; words only when something needs fixing.
  let tone: ScanTone = 'idle';
  let hint: string | null = null;
  if (cameraError !== null) hint = "Camera didn't start. Close other apps using it.";
  else if (look === 'invalid_quadrilateral') hint = 'Fit the whole card in the frame';
  else if (look === 'ambiguous_card_geometry') hint = 'One card at a time';
  if (seenOracleId) tone = 'locked';
  else if (hint !== null) tone = 'rejected';
  else if (look === 'card') tone = 'detecting';
  if (!hasPermission && !canRequestPermission) {
    return (
      <SafeAreaView style={styles.center}>
        <View style={styles.permissionIcon}>
          <Icon
            name="videocam_off"
            size={34}
            tintColor={colors.text}
          />
        </View>
        <Text style={styles.heading}>Camera access blocked</Text>
        <Text style={styles.body}>
          Deckino needs the camera to recognize cards. Enable it in system
          settings and come back.
        </Text>
      </SafeAreaView>
    );
  }

  if (!hasPermission) {
    return (
      <SafeAreaView style={styles.center}>
        <View style={styles.permissionIcon}>
          <Icon
            name="photo_camera"
            size={34}
            tintColor={colors.text}
          />
        </View>
        <Text style={styles.heading}>Let Deckino see your cards</Text>
        <Text style={styles.body}>
          Point your camera at Magic: The Gathering cards to identify them in
          real time.
        </Text>
        {/* A plain Pressable: the @expo/ui Host laid out zero-wide here, so the drawn button took no taps. */}
        <Pressable
          accessibilityRole="button"
          onPress={() => void requestPermission().catch(() => {})}
          style={({ pressed }) => [styles.permissionButton, pressed && { opacity: 0.8 }]}
        >
          <Text style={styles.permissionButtonLabel}>Grant camera access</Text>
        </Pressable>
      </SafeAreaView>
    );
  }

  return (
    <View
      style={styles.flex}
      onLayout={(event) => {
        const { width, height } = event.nativeEvent.layout;
        setViewSize((current) =>
          current.width === width && current.height === height
            ? current
            : { width, height },
        );
      }}
    >
      <Camera
        ref={cameraRef}
        style={StyleSheet.absoluteFill}
        isActive={cameraOn}
        device="back"
        // The app is portrait-only. 'device' reads the phone's tilt, which is ambiguous when the
        // phone points down at a card on a table, and turned frames by a random 90°/180°.
        orientationSource="interface"
        outputs={[frameOutput]}
        resizeMode="cover"
        implementationMode="compatible"
        enableNativeTapToFocusGesture
        onSessionConfigSelected={(config) => {
          const line = `camera: session config ${config.selectedFPS ?? '?'} fps`;
          console.log(line);
          recordFallbackBreadcrumb(line);
        }}
        onConfigured={() => {
          console.log('camera: configured');
          recordFallbackBreadcrumb('camera: configured');
        }}
        onStarted={() => {
          console.log('camera: started');
          setCameraError(null);
        }}
        onStopped={() => console.log('camera: stopped')}
        onPreviewStarted={() => console.log('camera: preview started')}
        onPreviewStopped={() => console.log('camera: preview stopped')}
        onInterruptionStarted={(reason) => console.warn('camera: interrupted', reason)}
        onInterruptionEnded={() => console.log('camera: interruption ended')}
        onError={(error) => {
          // Refused native frames are expected on some devices (the emulator) and fall back below, with a warning.
          if (!useYuvStream && error.message.includes('not supported for ImageAnalysis')) {
            const refused = NATIVE_RESOLUTIONS[nativeResolution];
            if (refused) {
              const label = `${refused.width}x${refused.height}`;
              if (!refusedNativeResolutionsRef.current.includes(label)) {
                refusedNativeResolutionsRef.current.push(label);
              }
            }
            const next = nativeResolution + 1;
            if (next < NATIVE_RESOLUTIONS.length) {
              const { width, height } = NATIVE_RESOLUTIONS[next];
              const msg = `camera: native frames refused, trying ${width}x${height}`;
              console.warn(msg);
              recordFallbackBreadcrumb(msg);
              setNativeResolution(next);
            } else {
              // Switch stream to YUV while keeping GPU resize active; on HALs where YUV AHardwareBuffers
              // support GPU sampling (Pixel/Qualcomm), Vulkan keeps running, else onFrame falls back to CPU.
              const msg = 'camera: native frames refused at all 4:3 sizes, switching to YUV stream (probing GPU)';
              console.warn(msg);
              recordFallbackBreadcrumb(msg);
              setUseYuvStream(true);
            }
            return;
          }
          recordFallbackBreadcrumb(`camera error: ${error.message}`);
          console.error('camera error', error);
          if (restartingNow.current) return; // already restarting: one burst of errors is one retry
          if (retries.current < CAMERA_RETRIES) {
            retries.current += 1;
            restartingNow.current = true;
            console.warn(`camera: restarting (${retries.current} of ${CAMERA_RETRIES})`);
            setRestarting(true);
            return;
          }
          setCameraError(error.message);
        }}
      />
      <ExtractionOverlay
        points={overlayPoints}
        tone={tone}
        highlight={flash?.tier}
        rest={guideArea && { x: viewSize.width / 2, y: guideArea.y + guideArea.height / 2, width: guideWidth(guideArea) * LOGO_IN_GUIDE }}
        showLabels={showCornerLabels}
      />
      <SafeAreaView style={styles.overlay} pointerEvents="box-none">
        <View style={styles.topBar} pointerEvents="box-none">
          <View style={styles.topBarSide}>
            {debugTools ? (
              <Pressable
                style={({ pressed }) => [
                  styles.iconButton,
                  pressed && styles.iconButtonPressed,
                ]}
                onPress={() => setSettingsOpen(true)}
                hitSlop={12}
                accessibilityLabel="Scanner settings"
              >
                <Icon
                  name="tune"
                  size={20}
                  tintColor={colors.text}
                />
              </Pressable>
            ) : null}
          </View>
          <ScannerTitle />
          <View style={[styles.topBarSide, styles.topBarEnd]}>
            <Avatar />
          </View>
        </View>
        {showHud ? (
          <View style={styles.hudWrap} pointerEvents="none">
            <DebugHud stats={hudStats} />
          </View>
        ) : null}
        {/* Keep exiting hints and entering tray controls in separate native parents.
            Flattening them together can invalidate Fabric's insertion index on the first scan. */}
        <View collapsable={false} style={styles.message} pointerEvents="box-none">
          {pill ? (
            <ScanToast
              name={pill.name}
              detail={pillCard && formatPrice(trayPrice(pillCard, preferences), currency)}
              tier={pillCard ? tier : 0}
              onPress={pillCard ? () => router.push(`/card/${pillCard.printing.id}`) : undefined}
            />
          ) : hint !== null ? (
            <ScanHint text={hint} />
          ) : null}
        </View>
        {/* Where a card is expected (the logo waits in its middle): clear of the controls above and below. */}
        <View
          style={styles.spacer}
          pointerEvents="none"
          onLayout={({ nativeEvent: { layout } }) =>
            setGuideArea((current) =>
              current?.y === layout.y && current.width === layout.width && current.height === layout.height
                ? current
                : { y: layout.y, width: layout.width, height: layout.height },
            )
          }
        />
        <View
          style={styles.bottom}
          collapsable={false}
          pointerEvents="box-none"
          onLayout={({ nativeEvent: { layout } }) => setBottomEdge(layout.y + layout.height)}
        >
          <TrayBar />
        </View>
      </SafeAreaView>
      {flying && guideArea && bottomEdge !== null ? (
        <FlyingCard
          key={`flight-${flying.key}`}
          uri={flying.uri}
          preview={flying.preview}
          valuable={tier > 0}
          from={flying.spot}
          to={{
            x: TRAY_THUMB.left + TRAY_THUMB.step * (Math.min(tray.length, 3) - 1),
            y: bottomEdge - TRAY_THUMB.fromBottom,
            width: TRAY_THUMB.width,
          }}
          onDone={() => setFlying(current => current?.key === flying.key ? null : current)}
        />
      ) : null}
      {cameraOn && preferences.alertsEnabled && <ScanCelebration flash={flash} />}
      <ScannerSettingsSheet
        isPresented={settingsOpen}
        onDismiss={() => setSettingsOpen(false)}
        showHud={showHud}
        onShowHudChange={(debugHud) => setPreferences({ debugHud })}
        showCornerLabels={showCornerLabels}
        onShowCornerLabelsChange={(debugCornerLabels) => setPreferences({ debugCornerLabels })}
        highAccuracy={highAccuracy}
        onHighAccuracyChange={(value) => setPreferences({ highAccuracy: value })}
        modelUpdates={preferences.modelUpdates}
        onModelUpdatesChange={(modelUpdates) => setPreferences({ modelUpdates })}
        blockTrainingUploads={preferences.blockTrainingUploads}
        onBlockTrainingUploadsChange={(blockTrainingUploads) => setPreferences({ blockTrainingUploads })}
        statusLines={[
          resizeNote ? `${modelStatus} · ${resizeNote}` : modelStatus,
          recognizerStatus,
          `updates: ${modelUpdateStatus}`,
          ...(refinerError === null ? [] : [refinerError]),
          ...(uploadEnabled ? [uploadStatus] : []),
        ]}
      />
    </View>
  );
}

function ScannerTitle() {
  const undo = useHeaderUndo();
  return (
    <View style={styles.titleSlot}>
      {undo?.path === '/scan' ? <HeaderUndo change={undo} /> : (
        <Image
          source={require('../../../assets/images/brand/logo-white.svg')}
          style={styles.logo}
          contentFit="contain"
          accessibilityLabel="Deckino"
        />
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  flex: {
    flex: 1,
    backgroundColor: colors.background,
  },
  center: {
    flex: 1,
    backgroundColor: colors.background,
    alignItems: 'center',
    justifyContent: 'center',
    gap: 16,
    paddingHorizontal: 32,
  },
  permissionIcon: {
    width: 76,
    height: 76,
    borderRadius: radius.lg,
    alignItems: 'center',
    justifyContent: 'center',
    marginBottom: 8,
    experimental_backgroundImage: gradients.brandDiagonal,
  },
  permissionButton: {
    paddingHorizontal: 28,
    paddingVertical: 14,
    borderRadius: radius.pill,
    backgroundColor: colors.purple,
  },
  permissionButtonLabel: {
    color: colors.text,
    fontSize: 16,
    fontWeight: '600',
  },
  heading: {
    color: colors.text,
    fontSize: 24,
    fontWeight: '600',
    textAlign: 'center',
  },
  body: {
    color: colors.textMuted,
    fontSize: 15,
    textAlign: 'center',
    lineHeight: 22,
    marginBottom: 8,
  },
  overlay: {
    flex: 1,
  },
  topBar: {
    flexDirection: 'row',
    alignItems: 'center',
    paddingHorizontal: 16,
    paddingTop: 8,
    paddingBottom: 12,
  },
  topBarSide: {
    width: 44,
  },
  topBarEnd: {
    alignItems: 'flex-end',
  },
  titleSlot: {
    flex: 1,
    height: 44,
    justifyContent: 'center',
  },
  logo: {
    height: 40,
  },
  iconButton: {
    width: 44,
    height: 44,
    borderRadius: radius.pill,
    alignItems: 'center',
    justifyContent: 'center',
    backgroundColor: colors.glass,
    borderWidth: 1,
    borderColor: colors.glassBorder,
    zIndex: 30,
    elevation: 30,
  },
  iconButtonPressed: {
    backgroundColor: 'rgba(121, 17, 203, 0.6)',
  },
  hudWrap: {
    paddingHorizontal: 16,
  },
  // Room for the pill with a line of badges, so the guide below doesn't jump as it comes and goes.
  message: {
    minHeight: 76,
    paddingHorizontal: 16,
  },
  spacer: {
    flex: 1,
  },
  // Room for the tray bar, so the guide doesn't jump when the tray appears.
  bottom: {
    minHeight: 90,
    justifyContent: 'flex-end',
    gap: 10,
    paddingHorizontal: 16,
    paddingBottom: 12,
  },
});
