import { useQuery } from '@tanstack/react-query';

import GoogleSignIn from '../../modules/google-sign-in';
import { APP_VERSION, getJson } from './client';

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
    staleTime: 60 * 60 * 1000,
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
