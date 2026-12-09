import { useQuery } from '@tanstack/react-query';

import GoogleSignIn from '../../modules/google-sign-in';
import { APP_VERSION, getJson } from './client';
import type * as Api from './generated';

export type TrainingUploadSettings = Api.TrainingUploadSettings;

/** Fallback when offline or before /api/app/config answers (matches API defaults). */
export const DEFAULT_TRAINING_UPLOAD_SETTINGS: TrainingUploadSettings = {
  enabled: true,
  clearMatchScore: 0.58,
  clearMatchMargin: 0.15,
  clearAuditRate: 0.01,
  cornerDisagreement: 0.02,
  sameSubjectIntervalMs: 5000,
};

/** Negative, zero or positive, comparing "major.minor.patch" numerically. */
export function compareVersions(left: string, right: string): number {
  const a = left.split('.').map(Number);
  const b = right.split('.').map(Number);
  for (let index = 0; index < 3; index += 1) {
    const difference = (a[index] || 0) - (b[index] || 0);
    if (difference !== 0) return difference;
  }
  return 0;
}

function useAppConfig() {
  return useQuery({
    queryKey: ['app-config'],
    queryFn: ({ signal }) => getJson('/api/app/config', signal),
    staleTime: 15 * 60 * 1000,
  }).data;
}

/** True once the API says this build is too old. Offline or unknown counts as supported. */
export function useUpdateRequired(): boolean {
  const data = useAppConfig();
  return data !== undefined && compareVersions(APP_VERSION, data.minimumVersion) < 0;
}

/** The Google client to sign in with, or null: Google not set up on the API, not loaded yet, or no sheet in this build. */
export function useGoogleClientId(): string | null {
  const data = useAppConfig();
  return GoogleSignIn && data?.googleClientId ? data.googleClientId : null;
}

/** Live training-upload thresholds from /api/app/config, falling back to safe defaults offline. */
export function useTrainingUploadSettings(): TrainingUploadSettings {
  return useAppConfig()?.trainingUploads ?? DEFAULT_TRAINING_UPLOAD_SETTINGS;
}
