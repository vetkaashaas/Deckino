import { requireOptionalNativeModule } from 'expo';
import { useEffect } from 'react';
import { useReducedMotion } from 'react-native-reanimated';

// Optional on iOS and in dev clients built before the Android module was added.
const refresh = requireOptionalNativeModule<{
  setActive(active: boolean): Promise<void>;
  setScannerActive?(active: boolean): Promise<void>;
  getScanOptions?(): string[];
  profileScan?(tier: number, durationMs: number): Promise<void>;
  recordMetric?(message: string): void;
}>('DeckinoScanRefresh');

export const profileScans = (__DEV__ && process.env.EXPO_PUBLIC_SCAN_PERF === '1') || typeof refresh?.recordMetric === 'function';

// Instrumented Android builds only. Defaults are identical to a normal release.
const options = refresh?.getScanOptions?.() ?? [];
export const scanRendering = {
  highRefresh: options.includes('highRefresh'),
  cacheFlight: !options.includes('noFlightCache'),
  sheen: !options.includes('noSheen'),
  burst: !options.includes('noBurst'),
};

export function recordScanMetric(message: string) {
  if (refresh?.recordMetric) refresh.recordMetric(message);
  else if (profileScans) console.debug(`DeckinoFPS: ${message}`);
}

export function profileWindow(tier: number, durationMs: number) {
  if (!profileScans) return;
  if (!refresh?.profileScan) {
    console.debug('DeckinoFPS: window metrics unavailable on this client');
    return;
  }
  void refresh.profileScan(tier, durationMs).catch(error => console.debug('DeckinoFPS: window metrics failed', error));
}

// Hold one preference for the scanner session instead of switching modes
// as the first animation frame arrives. Older clients have only setActive.
export function useScannerRefresh(cameraOn: boolean, celebrating: boolean) {
  const reducedMotion = useReducedMotion();
  const highest = scanRendering.highRefresh || !refresh?.setScannerActive;
  const active = cameraOn && (!highest || celebrating);
  useEffect(() => {
    if (!active || reducedMotion || !refresh) return;
    const setActive = (value: boolean) => {
      const request = highest ? refresh.setActive(value) : refresh.setScannerActive!(value);
      void request.catch(error => console.warn('Scanner refresh rate', error));
    };
    setActive(true);
    return () => setActive(false);
  }, [active, highest, reducedMotion]);
}
