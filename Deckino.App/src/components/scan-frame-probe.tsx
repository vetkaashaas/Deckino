import { useEffect } from 'react';
import { useAnimatedReaction, useSharedValue, type SharedValue } from 'react-native-reanimated';
import { recordScanMetric } from '../../modules/scan-refresh';

// Observe the animation's own progress, without driving an extra frame loop.
// Sample on the UI thread and read the counters only once after the effect.
export function ScanFrameProbe({ progress, tier }: { progress: SharedValue<number>; tier: number }) {
  const first = useSharedValue(0);
  const last = useSharedValue(0);
  const updates = useSharedValue(0);
  const longest = useSharedValue(0);
  useAnimatedReaction(
    () => progress.value,
    (value, previous) => {
      if (value === previous || (previous === null && value === 0)) return;
      const now = performance.now();
      if (!updates.value) first.value = now;
      else longest.value = Math.max(longest.value, now - last.value);
      last.value = now;
      updates.value += 1;
    },
  );
  useEffect(() => () => {
    const ms = last.get() - first.get();
    if (ms <= 0) return;
    const count = updates.get();
    recordScanMetric(`tier=${tier} animatedUpdates=${count} elapsedMs=${Math.round(ms)} animationFps=${((count - 1) * 1000 / ms).toFixed(1)} maxGapMs=${longest.get().toFixed(1)}`);
  }, [first, last, longest, tier, updates]);
  return null;
}
