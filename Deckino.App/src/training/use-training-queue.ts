import { useEffect } from 'react';
import { AppState } from 'react-native';
import * as Network from 'expo-network';

import { useTrainingUploadSettings } from '@/api/app-config';
import { getTokens, subscribeSession } from '@/api/session';
import { getPreferences, subscribePreferences } from '@/preferences';
import { optedIn } from './training-upload';
import { trainingQueue } from './training-queue';

// The queue belongs to the signed-in app, not the lifetime of the scan tab.
export function useTrainingQueue() {
  const { enabled, updatedAt } = useTrainingUploadSettings();
  useEffect(() => {
    let previous: string | null | undefined;
    function consentChanged() {
      const prefs = getPreferences();
      const scope = enabled && getTokens() && optedIn(prefs) ? prefs.trainingPhotoScope : null;
      // A token refresh or unrelated preference must not undo a server-side stop.
      if (scope === previous) return;
      previous = scope;
      trainingQueue.configure(scope);
    }
    const session = subscribeSession(consentChanged);
    const preferences = subscribePreferences(consentChanged);
    consentChanged();
    return () => { session(); preferences(); };
  }, [enabled, updatedAt]);

  useEffect(() => {
    let active = AppState.currentState === 'active';
    let connected = true;
    const resume = () => trainingQueue.setRunning(connected && active);
    const state = AppState.addEventListener('change', value => {
      active = value === 'active';
      resume();
    });
    const network = Network.addNetworkStateListener(value => {
      connected = value.isConnected !== false && value.isInternetReachable !== false;
      resume();
    });
    resume();
    return () => {
      network.remove();
      state.remove();
      trainingQueue.setRunning(false);
    };
  }, []);
}
