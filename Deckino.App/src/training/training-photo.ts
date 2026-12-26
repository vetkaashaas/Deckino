import { Images } from 'react-native-nitro-image';
import { createWorkletRuntime, runOnRuntimeAsync, type WorkletRuntime } from 'react-native-worklets';

import type { TrainingCapture as UploadBody } from '@/api/generated';
import type { RgbImage } from '@/recognition/artwork/recognition-crop';
import { photoPrint } from './same-photo';
import type { TrainingCapture } from './training-upload';

export const JPEG_QUALITY = 90;
const CORNER_ORDER = ['TopLeft', 'TopRight', 'BottomRight', 'BottomLeft'];

// A dedicated worker, separate from both React and Vision Camera's frame processor.
// Never send a camera Frame, controller, timer or native image to it, only owned RGB pixels.
let worker: WorkletRuntime | undefined;
function photoWorker() {
  return worker ??= createWorkletRuntime({ name: 'Training photos' });
}

export function fingerprint({ image, corners }: TrainingCapture) {
  return runOnRuntimeAsync(photoWorker(), photoPrint, image, corners);
}

function rgba(image: RgbImage, upsideDown: boolean) {
  'worklet';
  const pixels = image.width * image.height;
  const result = new Uint32Array(pixels);
  const { data } = image;
  for (let i = 0; i < pixels; i++) {
    result[upsideDown ? pixels - 1 - i : i] =
      (0xff000000 | (data[2 * pixels + i] << 16) | (data[pixels + i] << 8) | data[i]) >>> 0;
  }
  return result.buffer;
}

export async function prepareImage(image: RgbImage, upsideDown: boolean) {
  const buffer = await runOnRuntimeAsync(photoWorker(), rgba, image, upsideDown);
  return Images.loadFromRawPixelDataAsync({
    buffer, width: image.width, height: image.height, pixelFormat: 'RGBA',
  });
}

// The API and the queue share the same metadata. Only materialize base64 for the one HTTP request being sent.
export function metadata(capture: TrainingCapture): Omit<UploadBody, 'imageJpegBase64'> {
  const corners = CORNER_ORDER.map((name) => {
    const corner = capture.corners.find((point) => point.name === name);
    if (!corner) throw new Error(`missing ${name} corner`);
    const x = Math.min(1, Math.max(0, corner.x));
    const y = Math.min(1, Math.max(0, corner.y));
    return capture.upsideDown ? { x: 1 - x, y: 1 - y } : { x, y };
  });
  return {
    kind: capture.kind,
    capturedUtc: capture.capturedAt === undefined ? undefined : new Date(capture.capturedAt).toISOString(),
    modelVersion: capture.modelVersion,
    extractorVersion: capture.extractorVersion,
    corners,
    candidates: capture.candidates.map(({ oracleId, score, prototype }) => ({ oracleId, score, prototype })),
    predictedOracleId: capture.predictedOracleId,
    recognitionMethod: capture.recognitionMethod,
    titleText: capture.titleText,
    source: capture.source,
    clientFiltered: capture.source === undefined,
  };
}
