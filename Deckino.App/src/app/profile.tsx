import { useEffect, useRef, useState, type ReactNode } from 'react';
import { ActivityIndicator, Linking, Platform, Pressable, ScrollView, StyleSheet, Text, View } from 'react-native';
import { Image } from 'expo-image';
import { useRouter } from 'expo-router';

import { signOut, useAccount, useProfileSummary } from '@/api/account';
import { API_URL, APP_VERSION } from '@/api/client';
import { useSignedIn } from '@/api/session';
import { formatPrice } from '@/components/card-visuals';
import { Icon, type IconName } from '@/components/icon';
import { showToast } from '@/components/toast';
import { showDialog } from '@/components/dialog';
import { Button, ListRow, Skeleton, SwitchRow, UserAvatar } from '@/components/ui';
import { choiceLabel, setPreferences, usePreferences, type ChoiceKey } from '@/preferences';
import {
  checkModelUpdates,
  downloadUpdate,
  modelInfo,
  onWifi,
  useAvailableUpdate,
  type ModelCheck,
  type ModelKind,
} from '@/scan/model-store';
import { colors, fonts, radius, type } from '@/theme';

// The style guide ships in development and E2E builds only.
const showStyleGuide = __DEV__ || process.env.EXPO_PUBLIC_E2E === '1';

// The account and the app's settings (AppPlan, Phase A3). Signed out, a row to sign in sits above the same settings
// (the welcome screen is the main way in).
export default function ProfileScreen() {
  const router = useRouter();
  const signedIn = useSignedIn();
  const preferences = usePreferences();
  const isAdmin = useAccount().data?.isAdmin === true;
  // Signing in or out swaps the top of the page: show it, not whatever was scrolled to.
  const scroll = useRef<ScrollView>(null);
  useEffect(() => scroll.current?.scrollTo({ y: 0, animated: false }), [signedIn]);

  const choice = (key: ChoiceKey, title: string) => (
    <ListRow
      title={title}
      trailing={<Value text={choiceLabel(key, preferences)} />}
      onPress={() => router.push(`/preference/${key}`)}
    />
  );

  return (
    <ScrollView ref={scroll} contentContainerStyle={styles.content}>
      {signedIn ? <AccountHeader /> : <SignInPanel />}

      {signedIn ? (
        <Section title="Account">
          <AccountRows />
        </Section>
      ) : null}

      <Section title="Preferences">
        {choice('currency', 'Currency')}
        {choice('condition', 'Condition')}
        {choice('language', 'Language')}
        {choice('finish', 'Finish')}
      </Section>

      <Section title="Scanner">
        <SwitchRow title="Vibrate on scan" value={preferences.haptics} onChange={(haptics) => setPreferences({ haptics })} />
        <SwitchRow title="Scan sound" value={preferences.scanSound} onChange={(scanSound) => setPreferences({ scanSound })} />
        <ListRow
          title="Valuable card alerts"
          trailing={<Value text={preferences.alertsEnabled ? 'On' : 'Off'} />}
          onPress={() => router.push('/preference/valuableAt')}
        />
        <SetIdentificationRow enabled={preferences.setIdentification} />
      </Section>

      <Section title="Privacy">
        {signedIn ? (
          <SwitchRow
            title="Help improve recognition"
            value={preferences.trainingPhotosAsked && preferences.trainingPhotos}
            onChange={(trainingPhotos) => setPreferences({ trainingPhotos, trainingPhotosAsked: true })}
          />
        ) : null}
        <Text style={[type.caption, styles.note]}>
          While you’re signed in, the photos you scan go to Deckino with what the scanner thought they were, so we can train it.
          Nothing else leaves your phone: scanning happens on it, and Deckino keeps no scan history. Your settings stay
          on this phone.
        </Text>
      </Section>

      <Section title="About">
        <View style={styles.brand}>
          <Image source={require('../../assets/images/icon.png')} style={styles.icon} accessibilityIgnoresInvertColors />
          <View style={styles.flex}>
            <Text style={type.heading}>Deckino</Text>
            <Text style={type.label}>Version {APP_VERSION}</Text>
          </View>
          <CheckForModels />
        </View>
        <View style={styles.divider} />
        <ModelRow kind="extractor" title="Card finder" icon="document_scanner" />
        <ModelRow kind="artwork" title="Card recognizer" icon="image_search" />
        {preferences.setIdentification ? (
          <ModelRow kind="set" title="Set identifier (Beta)" icon="layers" />
        ) : null}
        <View style={styles.divider} />
        {showStyleGuide ? (
          <ListRow title="Server" trailing={<Value text={API_URL.replace(/^https?:\/\//, '')} />} />
        ) : null}
        <ListRow title="Rate Deckino" trailing={<Chevron />} onPress={() => void openStoreReview()} />
        <ListRow title="Deckino on the web" trailing={<Chevron />} onPress={() => void Linking.openURL('https://deckino.com')} />
        <ListRow title="Privacy policy" trailing={<Chevron />} onPress={() => void Linking.openURL('https://deckino.com/privacy')} />
        <ListRow
          title="Send feedback"
          trailing={<Chevron />}
          onPress={() => void Linking.openURL(`mailto:support@deckino.com?subject=${encodeURIComponent(`Deckino app ${APP_VERSION}`)}`)}
        />
        {showStyleGuide ? (
          <ListRow title="Style guide" trailing={<Chevron />} onPress={() => router.push('/styleguide')} />
        ) : null}
      </Section>

      {signedIn && isAdmin ? (
        <Section title="Admin">
          <ListRow title="No-card photos" trailing={<Chevron />} onPress={() => router.push('/no-card-camera')} />
        </Section>
      ) : null}

      <Text style={type.caption}>
        Card data and images courtesy of Scryfall. Deckino is unofficial Fan Content permitted under the Fan Content
        Policy. Not approved/endorsed by Wizards. Portions of the materials used are property of Wizards of the Coast.
        ©Wizards of the Coast LLC.
      </Text>
    </ScrollView>
  );
}

function SignInPanel() {
  const router = useRouter();
  return (
    <View style={styles.panel}>
      <ListRow
        leading={
          <View style={styles.badge}>
            <Icon name="person" size={24} tintColor={colors.lavender} />
          </View>
        }
        title="Sign in or create an account"
        detail="Keep your binders and decks"
        trailing={<Chevron />}
        onPress={() => router.push('/sign-in')}
      />
    </View>
  );
}

function AccountHeader() {
  const router = useRouter();
  const account = useAccount().data;
  const { currency } = usePreferences();
  const summary = useProfileSummary(currency);
  const since = account && new Date(account.createdAt).toLocaleDateString('en', { month: 'long', year: 'numeric' });
  return (
    <View style={styles.panel}>
      <View style={styles.identity}>
        <Pressable
          onPress={() => router.push('/account/avatar')}
          accessibilityRole="button"
          accessibilityLabel="Change profile picture"
          hitSlop={4}
          style={({ pressed }) => [pressed && { opacity: 0.8 }]}
        >
          <UserAvatar
            username={account?.username}
            avatarUrl={account?.avatarUrl}
            crop={account?.avatarCrop}
            size={56}
            borderColor={colors.lavender}
          />
        </Pressable>
        <View style={styles.flex}>
          {account ? (
            <>
              <Text style={type.heading} numberOfLines={1}>
                {account.username}
              </Text>
              <Text style={type.label}>Member since {since}</Text>
            </>
          ) : (
            <Skeleton style={styles.nameSkeleton} />
          )}
        </View>
      </View>
      <View style={styles.stats}>
        <Stat label={summary.cards === 1 ? 'card' : 'cards'} value={summary.cards?.toLocaleString()} />
        <Stat label={summary.decks === 1 ? 'deck' : 'decks'} value={summary.decks?.toLocaleString()} />
        <Stat label="value" value={summary.value === undefined ? undefined : formatPrice(summary.value, currency)} />
      </View>
    </View>
  );
}

function AccountRows() {
  const router = useRouter();
  const account = useAccount().data;
  return (
    <>
      <ListRow
        title="Profile picture"
        trailing={<Value text={account?.avatarUrl ? 'Card art' : 'None'} chevron />}
        onPress={() => router.push('/account/avatar')}
      />
      <ListRow title="Username" trailing={<Value text={account?.username ?? ''} chevron />} onPress={() => router.push('/account/username')} />
      <ListRow title="Email" trailing={<Value text={account?.email ?? ''} />} />
      {account?.hasPassword === false ? (
        // Made with Google: no password to change; the emailed reset link sets a first one (as on the website).
        <ListRow
          title="Set a password"
          trailing={<Chevron />}
          onPress={() => router.push({ pathname: '/forgot-password', params: { email: account.email } })}
        />
      ) : (
        <ListRow title="Change password" trailing={<Chevron />} onPress={() => router.push('/account/password')} />
      )}
      <ListRow title="Sign out" onPress={confirmSignOut} />
      <ListRow
        title="Delete account"
        danger
        trailing={<Chevron color={colors.danger} />}
        onPress={() => router.push('/account/delete')}
      />
    </>
  );
}

function confirmSignOut() {
  showDialog('Sign out?', "You'll need to sign in again to see your binders and decks.", [
    { text: 'Cancel', style: 'cancel' },
    { text: 'Sign out', style: 'destructive', onPress: signOut },
  ]);
}

async function openStoreReview() {
  const open = (url: string) => Linking.openURL(url);
  try {
    if (Platform.OS === 'ios') {
      await open('https://apps.apple.com/app/id6844508816?action=write-review');
      return;
    }
    try {
      await open('market://details?id=com.deckino.app');
    } catch {
      await open('https://play.google.com/store/apps/details?id=com.deckino.app');
    }
  } catch {
    showToast({ message: "Couldn't open the store." });
  }
}

function Stat({ label, value }: { label: string; value: string | undefined }) {
  return (
    <View style={styles.stat} accessible accessibilityLabel={value === undefined ? `${label} loading` : `${value} ${label}`}>
      {value === undefined ? <Skeleton style={styles.statSkeleton} /> : <Text style={styles.statValue}>{value}</Text>}
      <Text style={type.label}>{label}</Text>
    </View>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <>
      <Text style={[type.label, styles.section]} accessibilityRole="header">
        {title}
      </Text>
      <View style={styles.panel}>{children}</View>
    </>
  );
}

// A scanning model: the day it was trained (its version, in plain words), a note once an update came, and an Update
// button with its size when a check found a newer one.
function SetIdentificationRow({ enabled }: { enabled: boolean }) {
  'use no memo';
  const update = useAvailableUpdate('set');
  const model = modelInfo('set');
  const installed = model.version !== '';
  const detail = !enabled
    ? 'Detect exact printing on scan · downloads ~5 MB'
    : update?.progress !== null && update !== null
      ? `Downloading model (${Math.round(update.progress * 100)}%)…`
      : installed
        ? 'Ready · detects exact printing on scan'
        : update !== null
          ? `Model ready to download (${megabytes(update.bytes)})`
          : 'Waiting for set model…';
  return (
    <>
      <SwitchRow
        title="Identify set (Beta)"
        detail={detail}
        value={enabled}
        onChange={(setIdentification) => {
          setPreferences({ setIdentification });
          if (setIdentification && modelInfo('set').version === '') {
            void checkModelUpdates(undefined, true);
          }
        }}
      />
      {enabled && !installed && update ? (
        <Button
          variant="secondary"
          icon="download"
          label={
            update.progress === null
              ? `Download model · ${megabytes(update.bytes)}`
              : `Downloading ${Math.round(update.progress * 100)}%`
          }
          disabled={update.progress !== null}
          onPress={() => void startUpdate('set', update.bytes, false)}
        />
      ) : null}
    </>
  );
}

function ModelRow({ kind, title, icon }: { kind: ModelKind; title: string; icon: IconName }) {
  // The compiler would keep modelInfo's first answer for this kind; it must be read again on every change.
  'use no memo';
  const update = useAvailableUpdate(kind); // renders again whenever a check or download moves on
  const model = modelInfo(kind);
  const installed = model.version !== '';
  // A download takes over at the next start: show it already, so a check after the download doesn't look like nothing.
  const note = model.next
    ? 'Downloaded · restart Deckino to use it'
    : model.updated && kind !== 'set'
      ? 'Updated'
      : !installed
        ? 'Not downloaded'
        : null;
  return (
    <>
      <View style={styles.model}>
        <Icon name={icon} size={18} tintColor={colors.textMuted} />
        <View style={styles.flex}>
          <Text style={type.body}>{title}</Text>
          {note ? <Text style={type.caption}>{note}</Text> : null}
        </View>
        {installed || model.next ? (
          <Text style={type.label}>{trainedOn(model.next ?? model.version)}</Text>
        ) : null}
      </View>
      {update ? (
        <Button
          variant="secondary"
          icon="download"
          label={
            update.progress === null
              ? `${installed ? 'Update' : 'Download'} · ${megabytes(update.bytes)}`
              : `Downloading ${Math.round(update.progress * 100)}%`
          }
          disabled={update.progress !== null}
          onPress={() => void startUpdate(kind, update.bytes, installed)}
        />
      ) : null}
    </>
  );
}

const megabytes = (bytes: number) => `${Math.max(1, Math.round(bytes / 1_000_000))} MB`;

// On mobile data the download could cost money, so it asks first, with the size.
async function startUpdate(kind: ModelKind, bytes: number, installed: boolean) {
  const download = () =>
    void downloadUpdate(kind).then(
      () =>
        showToast({
          message:
            !installed && kind === 'set'
              ? 'Set identifier downloaded and ready to use.'
              : 'Update downloaded. Restart Deckino to use it.',
        }),
      () => showToast({ message: "Couldn't download the update. Check for updates again, then tap Update." }),
    );
  if (await onWifi()) {
    download();
    return;
  }
  showDialog('Download over mobile data?', `You're using mobile data right now. This update is ${megabytes(bytes)}.`, [
    { text: 'Cancel', style: 'cancel' },
    { text: 'Download', onPress: download },
  ]);
}

const checkMessages: Record<ModelCheck, string> = {
  updated: 'New scanning models downloaded. Restart Deckino to use them.',
  available: 'Updates are available.',
  'up-to-date': 'Scanning models are up to date.',
  failed: "Couldn't check for new scanning models. Try again later.",
};

// Looks for newer scanning models now, rather than at the next start; downloading is each row's Update button.
function CheckForModels() {
  const [checking, setChecking] = useState(false);
  const check = async () => {
    setChecking(true);
    try {
      showToast({ message: checkMessages[await checkModelUpdates()] });
    } finally {
      setChecking(false);
    }
  };
  return (
    <Pressable
      onPress={checking ? undefined : () => void check()}
      accessibilityRole="button"
      accessibilityLabel="Check for new scanning models"
      accessibilityState={{ busy: checking }}
      hitSlop={4}
      style={({ pressed }) => [styles.badge, pressed && { opacity: 0.7 }]}
    >
      {checking ? (
        <ActivityIndicator size="small" color={colors.lavender} />
      ) : (
        <Icon name="refresh" size={20} tintColor={colors.lavender} />
      )}
    </Pressable>
  );
}

// Versions are `<kind>-run-<UTC timestamp>` (scan/model-version.ts).
function trainedOn(version: string) {
  const match = /-run-(\d{4})(\d{2})(\d{2})T/.exec(version);
  if (!match) return version;
  const day = new Date(Number(match[1]), Number(match[2]) - 1, Number(match[3]));
  return day.toLocaleDateString('en', { day: 'numeric', month: 'short', year: 'numeric' });
}

function Value({ text, chevron }: { text: string; chevron?: boolean }) {
  return (
    <View style={styles.value}>
      <Text style={[type.label, styles.valueText]} numberOfLines={1}>
        {text}
      </Text>
      {chevron ? <Chevron /> : null}
    </View>
  );
}

const Chevron = ({ color = colors.textDim }: { color?: string }) => (
  <Icon name="chevron_right" size={18} tintColor={color} />
);

const styles = StyleSheet.create({
  content: { padding: 20, gap: 12, paddingBottom: 48 },
  flex: { flex: 1, gap: 2 },
  panel: {
    gap: 4,
    paddingHorizontal: 16,
    paddingVertical: 8,
    borderRadius: radius.lg,
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  badge: {
    width: 44,
    height: 44,
    borderRadius: radius.pill,
    alignItems: 'center',
    justifyContent: 'center',
    backgroundColor: 'rgba(121, 17, 203, 0.18)',
  },
  identity: { flexDirection: 'row', alignItems: 'center', gap: 14 },
  nameSkeleton: { height: 24, width: '60%' },
  stats: { flexDirection: 'row', marginTop: 8 },
  stat: { flex: 1, alignItems: 'center', gap: 2 },
  statValue: { fontFamily: fonts.heading, fontSize: 20, fontWeight: '600', color: colors.text },
  statSkeleton: { height: 24, width: 56 },
  section: { marginTop: 12 },
  note: { paddingHorizontal: 4 },
  brand: { flexDirection: 'row', alignItems: 'center', gap: 12 },
  icon: { width: 44, height: 44, borderRadius: radius.sm },
  divider: { height: StyleSheet.hairlineWidth, backgroundColor: colors.glassBorder },
  model: { flexDirection: 'row', alignItems: 'center', gap: 12, paddingVertical: 2 },
  value: { flexDirection: 'row', alignItems: 'center', gap: 4, maxWidth: '55%' },
  valueText: { flexShrink: 1 },
});
