import { useSyncExternalStore } from 'react';
import * as SecureStore from 'expo-secure-store';

import { alertPrices, DEFAULT_ALERTS, type AlertPrices } from '@/scan/feedback';
import { getTokens, subscribeSession } from '@/api/session';

// The app's settings, kept on the phone like the website keeps its currency in the browser (AppPlan, Phase A3).
// Read synchronously at startup, so the first screen already uses them.

export interface Preferences {
  currency: 'usd' | 'eur';
  condition: (typeof CONDITIONS)[number]['value'];
  language: (typeof LANGUAGES)[number]['value'];
  finish: 'nonfoil' | 'foil';
  haptics: boolean;
  scanSound: boolean;
  alertsEnabled: boolean;
  alertPrices: AlertPrices;
  /** Beta: identify the exact printing (set) on-device after the artwork model locks. Off by default; downloads on demand. */
  setIdentification: boolean;
  /** Help improve recognition: upload scans while signed in. On until the store release (A11) makes it opt-in. */
  trainingPhotos: boolean;
  /** Whether the signed-in user has answered the question about it (/help-improve); nothing uploads before. */
  trainingPhotosAsked: boolean;
  /** Local queue generation, never sent. A new consent cannot inherit an old user's pending photos. */
  trainingPhotoScope: string;
  /** "Look around first" on the welcome screen; cleared by signing in, so it shows again after signing out. */
  welcomeSeen: boolean;
  /** How many cards across the Cards grid shows (its grid button). */
  cardColumns: 2 | 3 | 4;
  // The scanner sheet's developer settings. Release builds ignore them (debugTools), so a stale value never counts.
  debugHud: boolean;
  debugCornerLabels: boolean;
  /** The corner refiner on each frame sent to recognition; off, recognition uses the extractor's corners. */
  highAccuracy: boolean;
  /** Check for and download newer models (src/scan/model-store.ts); off also cancels a download. */
  modelUpdates: boolean;
  /** Never upload training photos, whatever /help-improve or Profile say. */
  blockTrainingUploads: boolean;
}

// Development and E2E builds: the scanner sheet and its settings. Release builds always scan with high accuracy and
// download model updates, and upload training photos when the user said yes.
export const debugTools = __DEV__ || process.env.EXPO_PUBLIC_E2E === '1';

// The API's values (BinderEndpoints.Conditions, Languages) with the website's labels.
export const CONDITIONS = [
  { value: 'NM', label: 'Near Mint' },
  { value: 'LP', label: 'Lightly Played' },
  { value: 'MP', label: 'Moderately Played' },
  { value: 'HP', label: 'Heavily Played' },
  { value: 'DMG', label: 'Damaged' },
] as const;

export const LANGUAGES = [
  { value: 'en', label: 'English' },
  { value: 'es', label: 'Spanish' },
  { value: 'fr', label: 'French' },
  { value: 'de', label: 'German' },
  { value: 'it', label: 'Italian' },
  { value: 'pt', label: 'Portuguese' },
  { value: 'ja', label: 'Japanese' },
  { value: 'ko', label: 'Korean' },
  { value: 'ru', label: 'Russian' },
  { value: 'zhs', label: 'Simplified Chinese' },
  { value: 'zht', label: 'Traditional Chinese' },
  { value: 'ph', label: 'Phyrexian' },
] as const;

export type ChoiceKey = 'currency' | 'condition' | 'language' | 'finish';

export interface ChoiceOption {
  value: string | number | null;
  label: string;
}

export const CHOICES: Record<ChoiceKey, { title: string; options: ChoiceOption[] }> = {
  currency: {
    title: 'Currency',
    options: [
      { value: 'usd', label: 'US dollar ($)' },
      { value: 'eur', label: 'Euro (€)' },
    ],
  },
  condition: { title: 'Condition', options: [...CONDITIONS] },
  language: { title: 'Language', options: [...LANGUAGES] },
  finish: {
    title: 'Finish',
    options: [
      { value: 'nonfoil', label: 'Non-foil' },
      { value: 'foil', label: 'Foil' },
    ],
  },
};

/** The label of a preference's current value, for its row in Profile. */
export function choiceLabel(key: ChoiceKey, preferences: Preferences) {
  return CHOICES[key].options.find((option) => option.value === preferences[key])?.label ?? '';
}

const DEFAULTS: Preferences = {
  currency: 'usd',
  condition: 'NM',
  language: 'en',
  finish: 'nonfoil',
  haptics: true,
  scanSound: true,
  alertsEnabled: true,
  alertPrices: DEFAULT_ALERTS,
  setIdentification: false,
  trainingPhotos: true,
  trainingPhotosAsked: false,
  trainingPhotoScope: 'initial',
  welcomeSeen: false,
  cardColumns: 2,
  debugHud: false,
  debugCornerLabels: false,
  highAccuracy: true,
  modelUpdates: true,
  blockTrainingUploads: false,
};

const KEY = 'deckino.preferences';
const listeners = new Set<() => void>();
let current = read();

function read(): Preferences {
  try {
    const raw = SecureStore.getItem(KEY);
    // Settings added in later versions take their defaults.
    if (!raw) return DEFAULTS;
    const { valuableAt, ...stored } = JSON.parse(raw) as Partial<Preferences> & { valuableAt?: number | null };
    return {
      ...DEFAULTS,
      ...stored,
      alertsEnabled: stored.alertsEnabled ?? (valuableAt !== null),
      alertPrices: alertPrices(stored.alertPrices, valuableAt),
    };
  } catch {
    return DEFAULTS;
  }
}

export function getPreferences(): Preferences {
  return current;
}

export function setPreferences(change: Partial<Preferences>): void {
  const previous = current;
  current = { ...current, ...change };
  if (previous.trainingPhotos !== current.trainingPhotos || previous.trainingPhotosAsked !== current.trainingPhotosAsked ||
      previous.blockTrainingUploads !== current.blockTrainingUploads) {
    current.trainingPhotoScope = Date.now().toString(36) + Math.random().toString(36).slice(2);
  }
  try {
    SecureStore.setItem(KEY, JSON.stringify(current));
  } catch (error) {
    console.warn('preferences: could not save', error); // kept until the app closes
  }
  listeners.forEach((listener) => listener());
}

// The training-photos answer belongs to the account that gave it: after a sign-out, whoever signs in next is asked.
// The welcome screen's "Look around first" lasts until a sign-in, so signing out shows it again. Also checked at load, in case
// the session changed before this module was.
function followSession() {
  if (getTokens() === null && current.trainingPhotosAsked) {
    setPreferences({ trainingPhotos: DEFAULTS.trainingPhotos, trainingPhotosAsked: false });
  }
  if (getTokens() !== null && current.welcomeSeen) setPreferences({ welcomeSeen: false });
}
followSession();
subscribeSession(followSession);

export function subscribePreferences(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function usePreferences(): Preferences {
  return useSyncExternalStore(subscribePreferences, getPreferences);
}
