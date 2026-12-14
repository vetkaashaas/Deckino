import { InferenceSession } from 'onnxruntime-react-native';

interface SessionAttempt {
  label: string;
  options: InferenceSession.SessionOptions;
}

// ORT's worker threads busy-wait between runs by default, burning CPU (and battery) for nothing at 10 frames a
// second. `extra` reaches ORT through our onnxruntime-react-native patch (patches/); upstream ignores it.
// Because `allow_spinning: '0'` sleeps worker threads between operators, 2 intra-op threads outperforms 4 on mobile
// big.LITTLE SoCs (less futex wakeup overhead and zero core contention when extractor and recognizer overlap).
const NO_SPINNING = { 'session.intra_op.allow_spinning': '0' };

const ATTEMPTS: SessionAttempt[] = [
  {
    label: 'xnnpack',
    options: {
      executionProviders: [{ name: 'xnnpack' }],
      graphOptimizationLevel: 'all',
      intraOpNumThreads: 2,
      enableCpuMemArena: true,
      enableMemPattern: true,
      extra: NO_SPINNING,
    },
  },
  {
    label: 'nnapi+xnnpack',
    options: {
      executionProviders: [
        { name: 'nnapi', useFP16: true, useNCHW: true },
        { name: 'xnnpack' },
      ],
      graphOptimizationLevel: 'all',
      intraOpNumThreads: 2,
      enableCpuMemArena: true,
      enableMemPattern: true,
      extra: NO_SPINNING,
    },
  },
  {
    label: 'cpu',
    options: {
      executionProviders: [{ name: 'cpu', useArena: true }],
      graphOptimizationLevel: 'all',
      extra: NO_SPINNING,
    },
  },
];

/** `intraOpThreads` overrides each attempt's thread count (models that run alongside the extractor use fewer). */
export async function createExtractorSession(uri: string, intraOpThreads?: number): Promise<{
  session: InferenceSession;
  delegate: string;
}> {
  let lastError: unknown;
  for (const attempt of ATTEMPTS) {
    try {
      const options =
        intraOpThreads === undefined || attempt.options.intraOpNumThreads === undefined
          ? attempt.options
          : { ...attempt.options, intraOpNumThreads: intraOpThreads };
      const session = await InferenceSession.create(uri, options);
      return { session, delegate: attempt.label };
    } catch (error) {
      lastError = error;
    }
  }
  throw lastError instanceof Error
    ? lastError
    : new Error(String(lastError));
}
