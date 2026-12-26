import { DEFAULT_TRAINING_UPLOAD_SETTINGS, type TrainingUploadSettings } from '@/api/app-config';
import { send } from '@/api/client';
import { getTokens, useSignedIn } from '@/api/session';
import type { NormalizedPoint } from '@/extraction/types';
import type { ArtworkCandidate } from '@/recognition/artwork/artwork-decision';
import type { RgbImage } from '@/recognition/artwork/recognition-crop';
import type { RecognitionMethod } from '@/recognition/identify';
import { debugTools, getPreferences, usePreferences, type Preferences } from '@/preferences';

import { maxMotion, type PhotoPrint, samePhoto } from './same-photo';
import { createSetSampler } from './set-sampling';
import { fingerprint, JPEG_QUALITY, metadata, prepareImage } from './training-photo';
import { trainingQueue } from './training-queue';

// Signed-in users who said yes to /help-improve (or turned "Help improve recognition"
// on in Profile) upload scans to the API's training-capture endpoint for Toolbox review.
// In developer builds the scanner sheet can block them all.

export function optedIn({ trainingPhotos, trainingPhotosAsked, blockTrainingUploads }: Preferences): boolean {
  return trainingPhotosAsked && trainingPhotos && !(debugTools && blockTrainingUploads);
}

export function useTrainingUploads(): boolean {
  const preferences = usePreferences();
  return useSignedIn() && optedIn(preferences);
}

const STILL_MOTION = 0.015;
const UPLOAD_TIMEOUT_MS = 20000;
/** Photos sent this session that a new one is compared with (a card put back in the rig a few cards later). */
const RECENT_PHOTOS = 10;

export interface TrainingCapture {
  image: RgbImage;
  capturedAt?: number;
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

/** Score focus inside the card using sparse green-channel second differences.
 * Only for the matching steady votes, after returning control to the scanner. */
function focus({ image, corners }: TrainingCapture): number {
  const { width, height, data } = image;
  const xs = corners.map(p => p.x);
  const ys = corners.map(p => p.y);
  const left = Math.min(...xs), top = Math.min(...ys);
  const dx = (Math.max(...xs) - left) / 16, dy = (Math.max(...ys) - top) / 16;
  let score = 0;
  for (let y = 2; y < 14; y++) {
    for (let x = 2; x < 14; x++) {
      const px = Math.floor((left + dx * x) * width);
      const py = Math.floor((top + dy * y) * height);
      if (px < 1 || px >= width - 1 || py < 1 || py >= height - 1) continue;
      const i = width * height + py * width + px;
      const detail = 4 * data[i] - data[i - 1] - data[i + 1] - data[i - width] - data[i + width];
      score += Math.min(120, Math.abs(detail));
    }
  }
  return score;
}

type Vote = { capture: TrainingCapture; extractor: NormalizedPoint[] };

function bestVote(batch: Vote[], settings: TrainingUploadSettings): Vote {
  // Don't discard an uncertain lock (OCR or a corner disagreement) in favour of
  // a sharper easy frame that might subsequently be sampled out.
  const lock = batch[batch.length - 1];
  if (batch.length === 1) return lock;
  const clear = isClearMatch(lock.capture, lock.extractor, settings);
  let best = lock;
  let sharpness = focus(lock.capture);
  for (let i = 0; i < batch.length - 1; i++) {
    const vote = batch[i];
    if (!clear && isClearMatch(vote.capture, vote.extractor, settings)) continue;
    const value = focus(vote.capture);
    if (value > sharpness) {
      best = vote;
      sharpness = value;
    }
  }
  return best;
}

export function createTrainingUploader(
  onStatus: (status: string) => void,
  getSettings: () => TrainingUploadSettings = () => DEFAULT_TRAINING_UPLOAD_SETTINGS,
) {
  let active = true;
  let disposed = false;
  const owner = getPreferences().trainingPhotoScope;
  const consent = () => {
    const prefs = getPreferences();
    return owner === prefs.trainingPhotoScope && getTokens() !== null && optedIn(prefs) && getSettings().enabled;
  };
  const report = () => {
    const s = trainingQueue.stats();
    onStatus(`training: ${s.queued} queued, ${s.uploaded} uploaded, ${s.retries} retries, ${s.failed} failed\n` +
      `${s.duplicates} duplicates, ${s.skipped} skipped, ${s.unstable} unsteady, ${s.full} full, ${s.busy} busy`);
  };
  const unsubscribe = trainingQueue.subscribe(report);
  report();

  let votes: Vote[] = [];
  let previous: NormalizedPoint[] | null = null;
  let unidentified = 0;
  let firstLock = false;
  let lastSubject: string | null = null;
  let lastAt = 0;
  let recent: PhotoPrint[] = [];
  let skipped: PhotoPrint[] = [];
  let skippedSubject: string | null = null;
  let skippedAt = 0;
  let work = Promise.resolve();
  const preparing = new Set<string>();
  const sets = createSetSampler(capture => consider([{ capture, extractor: capture.corners }], true));

  // At most four short bursts of owned pixels awaiting compression. Network latency never
  // occupies a slot here. Do not block the camera or retain unbounded raw images on slow disks.
  function consider(batch: Vote[], priority = false): boolean {
    const subject = batch[0].capture.subject;
    if (!consent() || preparing.has(subject)) return false;
    const at = Date.now();
    if (subject === lastSubject && at - lastAt < getSettings().sameSubjectIntervalMs) return false;
    if (preparing.size >= 4) {
      trainingQueue.note('busy');
      return false;
    }
    const visit = sets.visit();
    preparing.add(subject);
    work = work.then(async () => {
      // Don't even initialize the worker on the recognition call stack.
      await new Promise<void>(resolve => setTimeout(resolve, 0));
      if (!consent()) return;
      const best = bestVote(batch, getSettings());
      const { capture } = best;
      const print = await fingerprint(capture);
      if (!consent()) return;
      if (print && recent.some(p => samePhoto(p, print))) {
        lastSubject = subject;
        lastAt = at;
        trainingQueue.note('duplicates');
        return;
      }
      const settings = getSettings();
      const clear = isClearMatch(capture, best.extractor, settings);
      if (clear && !print) return;
      if (clear && print && !priority && !sets.priority(capture, visit)) {
        const drawn = skipped.some(p => samePhoto(p, print)) ||
          (subject === skippedSubject && at - skippedAt < settings.sameSubjectIntervalMs);
        if (drawn || Math.random() >= settings.clearAuditRate) {
          if (!drawn) {
            skipped = [print, ...skipped].slice(0, RECENT_PHOTOS);
            skippedSubject = subject;
            skippedAt = at;
            trainingQueue.note('skipped');
          }
          if (!disposed && active) sets.skipped(capture, visit);
          return;
        }
      }
      if (await trainingQueue.save(capture)) {
        if (print) recent = [print, ...recent].slice(0, RECENT_PHOTOS);
        lastSubject = subject;
        lastAt = at;
        sets.sent(capture, visit);
      }
    }).catch(() => trainingQueue.note('failed')).finally(() => preparing.delete(subject));
    return true;
  }

  function offer(extractor: NormalizedPoint[], capture: TrainingCapture | null, locked: boolean, rejected = false) {
    if (!active || disposed) return;
    const steady = previous !== null && maxMotion(previous, extractor) < STILL_MOTION;
    previous = extractor;
    // A flickering title fallback doesn't reset the unidentified streak.
    if (!locked && capture && (capture.kind === 'unidentified' || rejected)) {
      unidentified = steady ? unidentified + 1 : 1;
      if (unidentified >= 5) {
        consider([{ extractor, capture: { ...capture, kind: 'unidentified', predictedOracleId: null, subject: 'unidentified' } }]);
      }
    } else {
      unidentified = 0;
    }
    if (!capture || capture.kind !== 'locked') {
      votes = [];
      return;
    }
    const prior = votes[votes.length - 1]?.capture;
    if (!steady || !prior || prior.subject !== capture.subject || prior.upsideDown !== capture.upsideDown ||
        prior.candidates[0]?.illustrationId !== capture.candidates[0]?.illustrationId ||
        (capture.capturedAt ?? 0) - (votes[0].capture.capturedAt ?? 0) > 1500) votes = [];
    votes.push({ capture, extractor });
    if (votes.length > 3) votes.shift();
    // Two still transitions, as before, but the first two votes may precede the tray lock.
    if (locked && votes.length === 3) consider(votes.slice());
    else if (locked && firstLock) trainingQueue.note('unstable');
    if (locked) firstLock = false;
  }

  function clearVotes() {
    votes = [];
    previous = null;
    firstLock = false;
    unidentified = 0;
  }

  function resetFrames() {
    clearVotes();
    sets.dispose();
  }

  return {
    offer,
    begin(...args: Parameters<typeof sets.begin>) {
      firstLock = true;
      sets.begin(...args);
    },
    clearVotes,
    trayChanged: sets.trayChanged,
    setActive(value: boolean) {
      active = value;
      if (!active) resetFrames();
    },
    dispose() {
      disposed = true;
      unsubscribe();
      resetFrames();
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
  const response = await send('POST', '/api/training-captures', {
    timeoutMs: UPLOAD_TIMEOUT_MS,
    body: { ...metadata(capture), imageJpegBase64: toBase64(jpeg) },
  });
  return response.name !== 'skipped';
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

async function encodeJpeg(image: RgbImage, upsideDown: boolean): Promise<Uint8Array> {
  const decoded = await prepareImage(image, upsideDown);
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
