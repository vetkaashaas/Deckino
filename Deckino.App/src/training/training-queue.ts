import * as FileSystem from 'expo-file-system/legacy';

import { ApiError, send } from '@/api/client';
import type { TrainingCapture as UploadBody } from '@/api/generated';
import { JPEG_QUALITY, metadata, prepareImage } from './training-photo';
import type { TrainingCapture } from './training-upload';

// App-private, survives normal restarts, excluded from device backups. The OS may reclaim cache under pressure.
const ROOT = FileSystem.cacheDirectory + 'training-v1/';
const LIMIT = 100_000_000;
// The API allows 60 requests per minute, shared with scanner diagnostics.
const INTERVAL = 1100;
const remove = (path: string) => FileSystem.deleteAsync(path, { idempotent: true });
type Entry = { path: string; bytes: number };
const counters = () => ({
  uploaded: 0, failed: 0, retries: 0, duplicates: 0, skipped: 0, full: 0, busy: 0, unstable: 0,
});

/** Disk writes are serialized, independently of the single HTTP worker. Only filenames stay in memory. */
export function createUploadQueue() {
  const listeners = new Set<() => void>();
  const report = () => listeners.forEach(listener => listener());
  let counts = counters();
  let scope: string | null | undefined;
  let generation = 0;
  let pending: Entry[] = [];
  let used = 0;
  let running = false;
  let storage = Promise.resolve();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let sending: AbortController | undefined;
  let nextAt = 0;
  let full = false;
  let failures = 0;

  function note(reason: keyof ReturnType<typeof counters>) {
    counts[reason]++;
    report();
  }

  function serialize(task: () => Promise<void>) {
    const result = storage.then(task);
    storage = result.catch(() => note('failed'));
    return result;
  }

  function configure(next: string | null) {
    if (scope === next) return;
    scope = next;
    const epoch = ++generation;
    sending?.abort();
    clearTimeout(timer);
    pending = [];
    full = false;
    used = failures = nextAt = 0;
    counts = counters();
    report();
    void serialize(async () => {
      if (!FileSystem.cacheDirectory) return;
      if (!next) {
        await remove(ROOT);
        return;
      }
      await FileSystem.makeDirectoryAsync(ROOT, { intermediates: true });
      // A directory is committed by one rename, only after both files are complete.
      // Its name records its footprint so reopening a full queue needs just one listing.
      const restored: Entry[] = [];
      let total = 0;
      for (const name of (await FileSystem.readDirectoryAsync(ROOT)).sort()) {
        if (epoch !== generation) return;
        const match = /^([a-z0-9]+)_(\d+)-[a-z0-9]+_(\d+)$/.exec(name);
        const bytes = Number(match?.[3]);
        if (match?.[1] !== next || !(bytes > 0) || total + bytes > LIMIT) {
          await remove(ROOT + name);
          continue;
        }
        total += bytes;
        restored.push({ path: ROOT + name, bytes });
      }
      if (epoch !== generation) return;
      pending = restored;
      used = total;
      report();
      schedule();
    });
  }

  async function save(capture: TrainingCapture) {
    const epoch = generation;
    const owner = scope;
    if (!owner || !FileSystem.cacheDirectory || capture.capturedAt === undefined) return false;
    const id = owner + '_' + capture.capturedAt + '-' + Math.random().toString(36).slice(2);
    let saved = false;
    await serialize(async () => {
      if (epoch !== generation) return;
      // Stop encoding at capacity, even if a card remains in view for a long time.
      if (full) {
        note('full');
        return;
      }
      const staging = ROOT + id + '.part';
      try {
        const image = await prepareImage(capture.image, capture.upsideDown);
        if (epoch !== generation) return;
        await FileSystem.makeDirectoryAsync(staging, { intermediates: true });
        const jpeg = staging + '/photo.jpg';
        const json = staging + '/capture.json';
        await image.saveToFileAsync(decodeURIComponent(jpeg.slice('file://'.length)), 'jpg', JPEG_QUALITY);
        await FileSystem.writeAsStringAsync(json, JSON.stringify(metadata(capture)));
        const photo = await FileSystem.getInfoAsync(jpeg);
        const info = await FileSystem.getInfoAsync(json);
        if (!photo.exists || !info.exists || !photo.size || !info.size) throw new Error('Incomplete photo');
        if (epoch !== generation) return;
        const bytes = photo.size + info.size;
        if (used + bytes > LIMIT) {
          full = pending.length > 0;
          note('full');
          return;
        }
        const path = ROOT + id + '_' + bytes;
        await FileSystem.moveAsync({ from: staging, to: path });
        if (epoch !== generation) {
          await remove(path);
          return;
        }
        pending.push({ path, bytes });
        used += bytes;
        saved = true;
        report();
        schedule();
      } finally {
        if (!saved) await remove(staging);
      }
    }).catch(() => {}); // serialize recorded the failure, let another stable frame try
    return saved;
  }

  function schedule() {
    clearTimeout(timer);
    if (!running || !scope || sending || !pending.length) return;
    timer = setTimeout(() => void deliver(), Math.max(0, nextAt - Date.now()));
  }

  async function deliver() {
    const entry = pending[0];
    if (!entry || sending || !scope || !running) return;
    const epoch = generation;
    const controller = new AbortController();
    sending = controller;
    try {
      const json = entry.path + '/capture.json';
      const jpeg = entry.path + '/photo.jpg';
      let body: UploadBody;
      try {
        const raw = await FileSystem.readAsStringAsync(json);
        const fields: Omit<UploadBody, 'imageJpegBase64'> = JSON.parse(raw);
        if (!fields?.capturedUtc) throw new SyntaxError('Missing capture time');
        const imageJpegBase64 = await FileSystem.readAsStringAsync(jpeg, {
          encoding: FileSystem.EncodingType.Base64,
        });
        body = { ...fields, imageJpegBase64 };
      } catch (error) {
        // An unreadable file can become available again. Discard only malformed
        // metadata or an entry the OS has actually evicted from the cache.
        if (epoch !== generation) return;
        if (!(error instanceof SyntaxError) && (await FileSystem.getInfoAsync(json)).exists &&
            (await FileSystem.getInfoAsync(jpeg)).exists) throw error;
        await finish(entry, 'failed');
        return;
      }
      if (epoch !== generation || !running) return;
      nextAt = Date.now() + INTERVAL;
      const result = await send('POST', '/api/training-captures', {
        body, signal: controller.signal, timeoutMs: 20000,
      });
      if (epoch !== generation) return;
      if (!result?.name) throw new Error('Missing training capture acknowledgement');
      if (result.name === 'skipped') {
        // Already sampled on-device. The server's switch is off, even if cached
        // config still says on. Don't send the rest of this backlog.
        configure(null);
        note('skipped');
      } else {
        await finish(entry, 'uploaded');
      }
    } catch (error) {
      if (epoch !== generation) return;
      const status = error instanceof ApiError ? error.status : 0;
      // The API returns 404 while its storage bucket is unavailable.
      if (status >= 400 && status < 500 && ![401, 404, 408, 409, 425, 429].includes(status)) {
        await finish(entry, 'failed');
      } else {
        const delay = status === 429 ? 60_000 : Math.min(60_000, 2000 * 2 ** failures++);
        nextAt = Date.now() + delay;
        note('retries');
      }
    } finally {
      sending = undefined;
      schedule();
    }
  }

  async function finish(entry: Entry, outcome: 'uploaded' | 'failed' | 'skipped') {
    await serialize(async () => {
      if (entry !== pending[0]) return;
      await remove(entry.path);
      if (entry !== pending[0]) return;
      pending.shift();
      full = false;
      used -= entry.bytes;
      failures = 0;
      note(outcome);
    }).catch(() => { nextAt = Date.now() + 5000; });
  }

  return {
    configure, save, note,
    setRunning(active: boolean) {
      running = active;
      schedule();
    },
    stats: () => ({ ...counts, queued: pending.length, bytes: used }),
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

export const trainingQueue = createUploadQueue();
