import { Images } from 'react-native-nitro-image';

import { DEFAULT_TRAINING_UPLOAD_SETTINGS, type TrainingUploadSettings } from '@/api/app-config';
import { send } from '@/api/client';
import { getTokens, useSignedIn } from '@/api/session';
import type { NormalizedPoint } from '@/extraction/types';
import type { ArtworkCandidate } from '@/recognition/artwork/artwork-decision';
import type { RgbImage } from '@/recognition/artwork/recognition-crop';
import type { RecognitionMethod } from '@/recognition/identify';
import { debugTools, getPreferences, usePreferences, type Preferences } from '@/preferences';

import { maxMotion, photoPrint, type PhotoPrint, samePhoto } from './same-photo';
import { createSetSampler } from './set-sampling';

// Signed-in users who said yes to /help-improve (or turned "Help improve recognition"
// on in Profile) upload scans to the API's training-capture endpoint for Toolbox review.
// In developer builds the scanner sheet can block them all.

function optedIn({ trainingPhotos, trainingPhotosAsked, blockTrainingUploads }: Preferences): boolean {
  return trainingPhotosAsked && trainingPhotos && !(debugTools && blockTrainingUploads);
}

export function useTrainingUploads(): boolean {
  const preferences = usePreferences();
  return useSignedIn() && optedIn(preferences);
}

/** A different card uploads at once, but never faster than this (lock/unidentified flicker). */
const MIN_INTERVAL_MS = 500;
/** A corner moving more than this (fraction of the frame) between recognized frames means the card is moving. */
const STILL_MOTION = 0.015;
/** Consecutive still frames of the same subject before a frame is worth sending (blur, mid-swap frames). */
const STILL_FRAMES: Record<TrainingCapture['kind'], number> = { locked: 2, unidentified: 4 };
const JPEG_QUALITY = 90;
/** React Native's Android HTTP client never times out on its own; a stalled upload would block the next ones. */
const UPLOAD_TIMEOUT_MS = 20000;
const CORNER_ORDER = ['TopLeft', 'TopRight', 'BottomRight', 'BottomLeft'];
/** Photos sent this session that a new one is compared with (a card put back in the rig a few cards later). */
const RECENT_PHOTOS = 10;

export interface TrainingCapture {
  image: RgbImage;
  corners: NormalizedPoint[];
  kind: 'locked' | 'unidentified';
  /** What is in view: the locked oracle, or 'unidentified'. A new subject skips the wait. */
  subject: string;
  candidates: ArtworkCandidate[];
  predictedOracleId: string | null;
  /** How the frame found its card (embeddings when it found none: the artwork model decided alone). */
  recognitionMethod: RecognitionMethod;
  /** What the card's title read, when the artwork model was unsure and it was read. */
  titleText: string | null;
  modelVersion: string;
  extractorVersion: string;
  /** Turn the photo and its corners 180° before upload so the photo is upright. */
  upsideDown: boolean;
  /** Where the photo came from when it is not a camera frame (the API defaults to 'phone'). */
  source?: 'shared';
}

/** Begin each visit with its tray lookup. Offer every recognized frame, including nulls, to track stillness. */
export function createTrainingUploader(
  onStatus: (status: string) => void,
  getSettings: () => TrainingUploadSettings = () => DEFAULT_TRAINING_UPLOAD_SETTINGS,
) {
  let previousCorners: NormalizedPoint[] | null = null;
  let streakSubject: string | null = null;
  let streak = 0;
  let lastSubject: string | null = null;
  let lastSentAt = 0;
  let recent: PhotoPrint[] = [];
  let inFlight = false;
  let sent = 0;
  let failed = 0;
  // Clear photos left out, so later frames of one don't draw again until one passes. Kept apart from the
  // sent photos and the send timer: a skipped photo never holds back an unsure frame.
  let skipped: PhotoPrint[] = [];
  let skippedSubject: string | null = null;
  let skippedAt = 0;
  let skips = 0;
  let disposed = false;
  let active = true;
  const report = (error?: string) =>
    onStatus(`training uploads: ${sent} sent, ${failed} failed, ${skips} clear skipped${error ? ` · ${error}` : ''}`);
  const canUpload = () => active && !disposed && getTokens() !== null && optedIn(getPreferences()) && getSettings().enabled;
  const sets = createSetSampler((capture) => consider(capture, 'priority'));

  function offer(corners: NormalizedPoint[], capture: TrainingCapture | null) {
    if (!active || disposed) return;
    const still = previousCorners !== null && maxMotion(previousCorners, corners) < STILL_MOTION;
    previousCorners = corners;
    const subject = capture?.subject ?? null;
    streak = still && subject !== null && subject === streakSubject ? streak + 1 : 0;
    streakSubject = subject;
    if (capture === null || streak < STILL_FRAMES[capture.kind]) return;
    const clear = isClearMatch(capture, corners, getSettings());
    const mode = !clear ? 'regular' : sets.priority(capture) ? 'priority' : 'audit';
    if (consider(capture, mode)) sets.sent(capture);
  }

  // A late printing decision bypasses only the easy-artwork lottery. The photo already
  // passed the stillness check and must pass the live upload limits again.
  function consider(capture: TrainingCapture, mode: 'regular' | 'priority' | 'audit'): boolean {
    if (!canUpload()) return false;
    const settings = getSettings();
    const now = Date.now();
    if (inFlight || now - lastSentAt < MIN_INTERVAL_MS) return false;
    if (capture.subject === lastSubject && now - lastSentAt < settings.sameSubjectIntervalMs) return false;
    const print = photoPrint(capture.image, capture.corners);
    const alreadySent = print !== null && recent.some((earlier) => samePhoto(earlier, print));
    // Even priority clear matches must be large enough to compare with other frames.
    if (mode !== 'regular' && !print) return false;
    if (!alreadySent && mode === 'audit' && print) {
      // One draw per photo, and per subject no more often than one would have been sent.
      const drawn =
        skipped.some((earlier) => samePhoto(earlier, print)) ||
        (capture.subject === skippedSubject && now - skippedAt < settings.sameSubjectIntervalMs);
      if (drawn || settings.clearAuditRate <= 0 || Math.random() >= settings.clearAuditRate) {
        if (!drawn) {
          skipped = [print, ...skipped].slice(0, RECENT_PHOTOS);
          skippedSubject = capture.subject;
          skippedAt = now;
          skips += 1;
          report();
        }
        sets.skipped(capture);
        return false;
      }
    }
    lastSubject = capture.subject;
    lastSentAt = now;
    // Whatever the subject: a lock flickering to "unidentified" on a card left in view is still the same photo.
    if (alreadySent) return false;
    if (print !== null) recent = [print, ...recent].slice(0, RECENT_PHOTOS);
    inFlight = true;
    upload(capture, canUpload)
      .then(
        (uploaded) => {
          if (!uploaded || disposed) return;
          sent += 1;
          report();
        },
        (error: unknown) => {
          if (disposed) return;
          failed += 1;
          report(error instanceof Error ? error.message : String(error));
        },
      )
      .finally(() => {
        inFlight = false;
      });
    return true;
  }

  return {
    offer,
    begin: sets.begin,
    trayChanged: sets.trayChanged,
    setActive(value: boolean) {
      active = value;
      if (active) return;
      // Drop the pending frame on background, but keep cooldowns and duplicate history.
      previousCorners = null;
      sets.dispose();
    },
    dispose() {
      disposed = true;
      sets.dispose();
    },
  };
}

/**
 * A lock the artwork model alone was sure of (above the live config's score and margin floors), on corners the
 * refiner agreed with. Title-reader matches, unsure frames and corner disagreements are never clear.
 * `extractorCorners` are the extractor's own corners (capture.corners may be the refiner's).
 */
function isClearMatch(
  capture: TrainingCapture,
  extractorCorners: NormalizedPoint[],
  settings: TrainingUploadSettings,
): boolean {
  const [best, second] = capture.candidates;
  return (
    capture.source === undefined &&
    capture.kind === 'locked' &&
    capture.recognitionMethod === 'embeddings' &&
    best !== undefined &&
    second !== undefined &&
    best.oracleId === capture.predictedOracleId &&
    best.score >= settings.clearMatchScore &&
    best.score - second.score >= settings.clearMatchMargin &&
    maxMotion(extractorCorners, capture.corners) < settings.cornerDisagreement
  );
}

export async function upload(capture: TrainingCapture, canUpload?: () => boolean): Promise<boolean> {
  const jpeg = await encodeJpeg(capture.image, capture.upsideDown);
  if (canUpload && !canUpload()) return false;
  // Corners are named after the card's own corners, so turning the photo moves them
  // but keeps their names.
  const corners = CORNER_ORDER.map((name) => {
    const corner = capture.corners.find((point) => point.name === name);
    if (corner === undefined) throw new Error(`missing ${name} corner`);
    // The extractor can put a corner just outside the frame when the card runs off its edge; the
    // API only takes points inside it. These are guesses the annotator corrects, so clamping is fine.
    const x = clamp01(corner.x);
    const y = clamp01(corner.y);
    return capture.upsideDown ? { x: 1 - x, y: 1 - y } : { x, y };
  });
  await send('POST', '/api/training-captures', {
    timeoutMs: UPLOAD_TIMEOUT_MS,
    body: {
      imageJpegBase64: toBase64(jpeg),
      kind: capture.kind,
      modelVersion: capture.modelVersion,
      extractorVersion: capture.extractorVersion,
      corners,
      candidates: capture.candidates.map((candidate) => ({
        oracleId: candidate.oracleId,
        score: candidate.score,
        prototype: candidate.prototype,
      })),
      predictedOracleId: capture.predictedOracleId,
      recognitionMethod: capture.recognitionMethod,
      titleText: capture.titleText,
      source: capture.source,
      clientFiltered: capture.source === undefined,
    },
  });
  return true;
}

/**
 * An admin's no-card photo (the no-card camera): the API saves it already labelled "no card", tagged when the card
 * finder took it for a card.
 */
export async function uploadNoCard(image: RgbImage, finderMistake: boolean): Promise<void> {
  const jpeg = await encodeJpeg(image, false);
  await send('POST', '/api/training-captures/no-card', {
    timeoutMs: UPLOAD_TIMEOUT_MS,
    body: { imageJpegBase64: toBase64(jpeg), finderMistake },
  });
}

function clamp01(value: number): number {
  return Math.min(1, Math.max(0, value));
}

/** Planar RGB (the recognition frame) to an interleaved RGBA image, then JPEG. */
async function encodeJpeg(image: RgbImage, upsideDown: boolean): Promise<Uint8Array> {
  const pixels = image.width * image.height;
  // One 32-bit write per pixel; on the little-endian phone this lays the bytes out as R, G, B, A.
  const rgba = new Uint32Array(pixels);
  const { data } = image;
  const green = pixels;
  const blue = 2 * pixels;
  for (let index = 0; index < pixels; index += 1) {
    rgba[upsideDown ? pixels - 1 - index : index] =
      (0xff000000 | (data[blue + index] << 16) | (data[green + index] << 8) | data[index]) >>> 0;
  }
  const decoded = await Images.loadFromRawPixelDataAsync({
    buffer: rgba.buffer,
    width: image.width,
    height: image.height,
    pixelFormat: 'RGBA',
  });
  const encoded = await decoded.toEncodedImageDataAsync('jpg', JPEG_QUALITY);
  return new Uint8Array(encoded.buffer);
}

function toBase64(bytes: Uint8Array): string {
  let binary = '';
  for (let start = 0; start < bytes.length; start += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(start, start + 0x8000));
  }
  return btoa(binary);
}
