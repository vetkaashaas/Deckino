// Run with node --experimental-strip-types scripts/check-training-queue.mjs.
// Replay the camera -> sampler -> disk -> HTTP path, substituting only phone/native boundaries.
// Failure cases: a held HTTP request blocks capture, an old lock labels the next card,
// a blurred lock wins over a sharp vote, duplicates or clear skips leak through, a retry
// changes the request, partial writes survive restart, the quota is exceeded, sign-out
// leaks an old photo, a poisoned upload blocks the queue, or temporary disk or endpoint
// failures discard an otherwise valid entry.
import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import * as fs from 'node:fs/promises';
import { registerHooks } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { setTimeout as wait } from 'node:timers/promises';

const root = await fs.mkdtemp(join(tmpdir(), 'deckino-replay-'));
const cacheDirectory = pathToFileURL(root).href + '/';
const calls = [];
let bytes = 20000;
let failNextRead = false;
let reply;
const settings = { enabled: true, clearAuditRate: 1, clearMatchScore: .7, clearMatchMargin: .15,
  sameSubjectIntervalMs: 5000, cornerDisagreement: .02 };
class ApiError extends Error {
  constructor(status) { super('HTTP ' + status); this.status = status; }
}
const native = {
  cacheDirectory, EncodingType: { Base64: 'base64' },
  makeDirectoryAsync: (uri) => fs.mkdir(new URL(uri), { recursive: true }),
  readDirectoryAsync: (uri) => fs.readdir(new URL(uri)),
  getInfoAsync: async (uri) => fs.stat(new URL(uri)).then(stat => ({ exists: true, size: stat.size }), () => ({ exists: false })),
  moveAsync: ({ from, to }) => fs.rename(new URL(from), new URL(to)),
  deleteAsync: (uri) => fs.rm(new URL(uri), { recursive: true, force: true }),
  readAsStringAsync: async (uri, options) => {
    if (failNextRead) {
      failNextRead = false;
      throw new Error('Temporary file access failure');
    }
    return fs.readFile(new URL(uri), options?.encoding ?? 'utf8');
  },
  writeAsStringAsync: (uri, value) => fs.writeFile(new URL(uri), value),
  Images: { loadFromRawPixelDataAsync: async ({ buffer }) => ({
    saveToFileAsync: async (path) => fs.writeFile(path.replace(/^\/(?=[A-Z]:)/i, ''), Buffer.alloc(bytes, new Uint8Array(buffer)[0])),
  }) },
  createWorkletRuntime: () => ({}),
  runOnRuntimeAsync: async (_, worklet, ...args) => worklet(...args),
  ApiError, send: async (method, path, { body, signal }) => {
    assert.equal(path, '/api/training-captures');
    assert.equal(method, 'POST');
    calls.push({ body, signal });
    return reply();
  },
  DEFAULT_TRAINING_UPLOAD_SETTINGS: settings, debugTools: false,
  getPreferences: () => ({ trainingPhotosAsked: true, trainingPhotos: true, trainingPhotoScope: 'replay' }),
  getTokens: () => ({}), useEffect() {}, useSignedIn() {}, usePreferences() {},
  subscribeSession() {}, subscribePreferences() {}, useTrainingUploadSettings() {}, AppState: {},
};
globalThis.replay = native;
registerHooks({
  resolve(specifier, context, next) {
    if (specifier.startsWith('node:')) return next(specifier, context);
    if (specifier.startsWith('./') && context.parentURL?.includes('/src/training/'))
      return next(specifier + (specifier.endsWith('.ts') ? '' : '.ts'), context);
    if (specifier.startsWith('../src/training/')) return next(specifier, context);
    return { url: 'replay:native', shortCircuit: true };
  },
  load(url, context, next) {
    if (url !== 'replay:native') return next(url, context);
    return { format: 'module', shortCircuit: true,
      source: 'export const { ' + Object.keys(native).join(',') + ' } = globalThis.replay;' };
  },
});
async function until(condition) {
  for (let n = 0; n < 500; n++) {
    if (condition()) return;
    await wait(10);
  }
  assert.fail('Timed out waiting for ' + condition + ' ' + JSON.stringify(queue.stats()));
}
const { createUploadQueue, trainingQueue: queue } = await import('../src/training/training-queue.ts');
const { createTrainingUploader } = await import('../src/training/training-upload.ts');
const corners = ['TopLeft', 'TopRight', 'BottomRight', 'BottomLeft'].map((name, i) =>
  ({ name, x: [.1,.9,.9,.1][i], y: [.1,.1,.9,.9][i] }));
const frame = (subject, value, sharp = false) => {
  const data = new Uint8Array(480 * 640 * 3).fill(value);
  if (sharp) for (let i = 0; i < data.length; i += 2) data[i] += 45;
  return { image: { data, width: 480, height: 640, layout: 'planar' }, subject, corners,
    kind: 'locked', capturedAt: Date.now(), predictedOracleId: subject, recognitionMethod: 'embeddings',
    titleText: null, modelVersion: 'art', extractorVersion: 'extract', upsideDown: false,
    candidates: [{ oracleId: subject, score: .91, prototype: 1, illustrationId: subject },
      { oracleId: 'other', score: .25, prototype: 2 }] };
};
const uploader = createTrainingUploader(() => {}, () => settings);
function visit(subject, value, lookup = Promise.resolve(null)) {
  uploader.offer(corners, frame(subject, value), false);
  uploader.offer(corners, frame(subject, value, true), false);
  uploader.begin({ oracleId: subject, illustrationId: subject }, lookup);
  uploader.offer(corners, frame(subject, value), true);
}
try {
  queue.configure('replay');
  queue.setRunning(true);
  let release;
  reply = () => new Promise(resolve => { release = resolve; });
  visit('A', 20);
  await until(() => calls.length === 1);
  assert.equal(Buffer.from(calls[0].body.imageJpegBase64, 'base64')[0], 65);
  visit('B', 75);
  visit('C', 130);
  await until(() => queue.stats().queued === 3);
  assert.equal(calls.length, 1);
  visit('repeat', 130);
  settings.clearAuditRate = 0;
  visit('clear', 180);
  await until(() => queue.stats().duplicates > 0 && queue.stats().skipped > 0);
  let finish;
  visit('corrected', 210, new Promise(resolve => { finish = resolve; }));
  await until(() => queue.stats().skipped >= 2);
  finish({ candidates: Array(5).fill({}), printingId: 'p', key: 'row' });
  await until(() => queue.stats().queued === 4);
  queue.setRunning(false);
  release({ name: 'ok' });
  await until(() => queue.stats().uploaded === 1);
  assert.equal(queue.stats().queued, 3);
  settings.clearAuditRate = 1;
  bytes = 100_000_000;
  visit('overflow', 1);
  await until(() => queue.stats().full === 1);
  assert.equal(queue.stats().queued, 3);
  const [folder] = await fs.readdir(root);
  await fs.mkdir(join(root, folder, 'interrupted.part'));
  uploader.dispose();
  const restarted = createUploadQueue();
  restarted.configure('replay');
  await until(() => restarted.stats().queued === 3);
  assert.ok(!(await fs.readdir(join(root, folder))).includes('interrupted.part'));
  reply = async () => { throw new ApiError(503); };
  failNextRead = true;
  restarted.setRunning(true);
  await until(() => restarted.stats().retries === 1);
  assert.equal(restarted.stats().queued, 3);
  assert.equal(calls.length, 1);
  await until(() => restarted.stats().retries === 2);
  reply = async () => ({ name: 'ok' });
  await until(() => restarted.stats().uploaded === 1);
  assert.deepEqual(calls[1].body, calls[2].body);
  reply = async () => { throw new ApiError(400); };
  await until(() => restarted.stats().failed === 1);
  reply = async () => { throw new ApiError(404); }; // API running without its storage bucket
  await until(() => restarted.stats().retries === 3);
  assert.equal(restarted.stats().queued, 1);
  reply = () => new Promise(resolve => { release = resolve; });
  await until(() => calls.length === 6);
  assert.deepEqual(calls[4].body, calls[5].body);
  restarted.configure(null);
  assert.ok(calls[5].signal.aborted);
  release({ name: 'ok' });
  await until(() => restarted.stats().queued === 0);
  restarted.configure('another');
  await wait(100);
  assert.equal(restarted.stats().queued, 0);
  assert.equal(calls.length, 6);
  assert.deepEqual(await fs.readdir(fileURLToPath(cacheDirectory), { recursive: true }).then(files =>
    files.filter(file => /\.(jpg|json)$/.test(file))), []);
  console.log('Training replay passed. Sharp vote, stalled HTTP, deduplication, sampling, late promotion, restart, retry, rejection and revocation verified.');
} finally {
  queue.setRunning(false);
  await fs.rm(root, { recursive: true, force: true });
}
