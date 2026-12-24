import { Image } from 'expo-image';
import { Images } from 'react-native-nitro-image';

import { rectifyCard } from '@/recognition/set/set-identifier';
import type { SetScanFrame } from './tray';

// Only the current flight can need this. Never put camera pixels in the saved tray or image cache.
const width = 126;
const height = 176;

export async function cardPreview(frame: SetScanFrame, uri: string | null): Promise<string | null> {
  try {
    if (uri && await Image.getCachePathAsync(uri)) return null;
    const { image, corners } = frame;
    if (corners.length !== 4) return null;
    for (let i = 0; i < 4; i++) {
      const { x, y } = corners[i];
      const next = corners[(i + 1) % 4];
      if (!(x >= 0 && x <= 1 && y >= 0 && y <= 1)) return null;
      if (Math.hypot((x - next.x) * image.width, (y - next.y) * image.height) < 48) return null;
    }
    const rgb = rectifyCard(image, corners, width, height);
    const pixels = width * height;
    const rgba = new Uint8ClampedArray(pixels * 4);
    for (let i = 0; i < pixels; i++) {
      rgba[i * 4] = rgb[i] * 255;
      rgba[i * 4 + 1] = rgb[pixels + i] * 255;
      rgba[i * 4 + 2] = rgb[2 * pixels + i] * 255;
      rgba[i * 4 + 3] = 255;
    }
    const decoded = await Images.loadFromRawPixelDataAsync({ buffer: rgba.buffer, width, height, pixelFormat: 'RGBA' });
    const jpeg = await decoded.toEncodedImageDataAsync('jpg', 78);
    return 'data:image/jpeg;base64,' + btoa(String.fromCharCode(...new Uint8Array(jpeg.buffer)));
  } catch {
    // A missing preview must never drop the actual scan.
    return null;
  }
}
