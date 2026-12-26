import { Linking, Platform, Pressable, StyleSheet, Text, View } from 'react-native';
import { QueryClientProvider } from '@tanstack/react-query';
import { Image } from 'expo-image';
import { DarkTheme, Stack, ThemeProvider, useRouter } from 'expo-router';
import { StatusBar } from 'expo-status-bar';
import { GestureHandlerRootView } from 'react-native-gesture-handler';

import { useUpdateRequired } from '@/api/app-config';
import { queryClient } from '@/api/query-client';
import { DialogHost } from '@/components/dialog';
import { Icon } from '@/components/icon';
import { HeaderUndo, ToastHost, useHeaderUndo } from '@/components/toast';
import { Backdrop, LATER_TITLE, Button } from '@/components/ui';
import { installRemoteLog } from '@/diagnostics/remote-log';
import { useModelUpdates } from '@/scan/model-store';
import { useTrainingQueue } from '@/training/use-training-queue';
import { colors, fonts, type } from '@/theme';

installRemoteLog();

// Tells expo-router / react-native-screens the app is dark so iOS 26 navigation bar glass buttons stay dark with white icons.
const navTheme = {
  ...DarkTheme,
  colors: {
    ...DarkTheme.colors,
    primary: colors.violet,
    background: colors.background,
    card: colors.surface,
    text: colors.text,
    border: colors.glassBorder,
    notification: colors.violet,
  },
};

// A share that cold-starts the app opens /shared-scan; keep the tabs beneath it to go back to.
export const unstable_settings = { initialRouteName: '(tabs)' };

export default function RootLayout() {
  return (
    <GestureHandlerRootView style={styles.app}>
      <ThemeProvider value={navTheme}>
        <QueryClientProvider client={queryClient}>
          <StatusBar style="light" />
          <App />
        </QueryClientProvider>
      </ThemeProvider>
    </GestureHandlerRootView>
  );
}

// The update screen covers the app rather than replacing it: expo-router needs its navigator mounted to take in
// shared photos and links.
function App() {
  const updateRequired = useUpdateRequired();
  useModelUpdates();
  useTrainingQueue();
  return (
    <>
      {/* Hidden from screen readers while covered. */}
      <View style={styles.app} importantForAccessibility={updateRequired ? 'no-hide-descendants' : 'auto'}>
        <AppStack />
        <ToastHost />
        <DialogHost />
      </View>
      {updateRequired ? <UpdateRequired /> : null}
    </>
  );
}

const seeThrough = { title: '', headerTransparent: true, headerStyle: { backgroundColor: 'transparent' } };
// Pages with the wash (Backdrop): their top bar in its first line, so the two meet without a seam.
const washed = { headerStyle: { backgroundColor: colors.washTop } };

// iOS modal sheets have no back button; give every modal a visible close button (AGENTS.md: nothing hidden).
function ModalCloseButton() {
  const router = useRouter();
  return (
    <Pressable onPress={() => router.back()} accessibilityRole="button" accessibilityLabel="Close" hitSlop={12}>
      <Icon name="close" size={22} tintColor={colors.text} />
    </Pressable>
  );
}
const modal = {
  presentation: 'modal' as const,
  ...(Platform.OS === 'ios' ? { headerLeft: () => <ModalCloseButton /> } : null),
};

function AppStack() {
  const undo = useHeaderUndo();
  return (
    <Stack
      screenOptions={({ navigation }) => ({
        ...(undo && undo.path !== '/scan' && navigation.isFocused() ? {
          headerTitle: () => <HeaderUndo change={undo} />,
          headerTitleAlign: 'center' as const,
        } : {}),
        headerStyle: { backgroundColor: colors.background },
        headerTintColor: colors.text,
        headerTitleStyle: { fontFamily: fonts.heading, fontWeight: '600' },
        headerShadowVisible: false,
        headerBackButtonDisplayMode: 'minimal',
        contentStyle: { backgroundColor: colors.background },
      })}
    >
      <Stack.Screen name="(tabs)" options={{ headerShown: false }} />
      <Stack.Screen name="shared-scan" options={{ title: 'Shared photo' }} />
      <Stack.Screen name="card/[id]" options={{ ...washed, title: LATER_TITLE }} />
      <Stack.Screen name="card/printings" options={{ title: 'Choose a printing', ...modal }} />
      <Stack.Screen name="profile" options={{ title: 'Profile' }} />
      <Stack.Screen name="welcome" options={{ headerShown: false, animation: 'fade', gestureEnabled: false }} />
      {/* The signed-out screens: a see-through header over FormScreen's brand glow. */}
      <Stack.Screen name="sign-in" options={{ ...seeThrough, ...modal }} />
      <Stack.Screen name="register" options={{ ...seeThrough, ...modal }} />
      <Stack.Screen name="forgot-password" options={seeThrough} />
      <Stack.Screen name="verify-email" options={seeThrough} />
      <Stack.Screen name="reset-password" options={seeThrough} />
      <Stack.Screen name="account/avatar" options={{ title: 'Profile picture' }} />
      <Stack.Screen name="account/username" options={{ title: 'Username' }} />
      <Stack.Screen name="account/password" options={{ title: 'Change password' }} />
      <Stack.Screen name="account/delete" options={{ title: 'Delete account' }} />
      <Stack.Screen name="preference/[key]" options={{ title: LATER_TITLE }} />
      <Stack.Screen name="defaults" options={{ title: 'New cards' }} />
      <Stack.Screen name="binder/new" options={{ title: 'New binder', ...modal }} />
      <Stack.Screen name="binder/[id]/index" options={{ ...washed, title: LATER_TITLE }} />
      <Stack.Screen name="binder/[id]/card" options={{ ...washed, title: '', ...modal }} />
      <Stack.Screen name="binder/[id]/move" options={{ title: 'Move cards' }} />
      <Stack.Screen name="binder/[id]/add" options={{ title: 'Add by name' }} />
      <Stack.Screen name="binder/[id]/settings" options={{ title: 'Binder settings' }} />
      <Stack.Screen name="deck/new" options={{ title: 'New deck', ...modal }} />
      <Stack.Screen name="deck/[id]/index" options={{ ...washed, title: LATER_TITLE }} />
      <Stack.Screen name="deck/[id]/card" options={{ ...washed, title: '', ...modal }} />
      <Stack.Screen name="deck/[id]/add" options={{ title: 'Add by name' }} />
      <Stack.Screen name="deck/[id]/copy-to-binder" options={{ title: 'Copy to binder', ...modal }} />
      <Stack.Screen name="deck/[id]/settings" options={{ title: 'Deck settings' }} />
      <Stack.Screen name="public/deck/[id]" options={{ ...washed, title: LATER_TITLE }} />
      <Stack.Screen name="public/binder/[id]" options={{ ...washed, title: LATER_TITLE }} />
      <Stack.Screen name="import" options={{ ...washed, title: 'Import a deck' }} />
      <Stack.Screen name="wishlist/index" options={{ ...washed, title: 'Wishlist' }} />
      <Stack.Screen name="wishlist/card" options={{ ...washed, title: '', ...modal }} />
      <Stack.Screen name="wishlist/add" options={{ title: 'Add by name' }} />
      <Stack.Screen name="wishlist/move" options={{ title: 'Move to a binder' }} />
      <Stack.Screen name="e2e-scan" options={{ headerShown: false, animation: 'none' }} />
      <Stack.Screen name="tray" options={{ title: 'Scanned cards', ...modal }} />
      <Stack.Screen name="tray-card" options={{ ...washed, title: '', ...modal }} />
      <Stack.Screen name="import-card" options={{ ...washed, title: '', ...modal }} />
      <Stack.Screen name="tray-binder" options={{ title: 'Choose where', ...modal }} />
      <Stack.Screen
        name="help-improve"
        options={{ presentation: 'transparentModal', animation: 'fade', headerShown: false, contentStyle: { backgroundColor: 'transparent' } }}
      />
      <Stack.Screen name="styleguide" options={{ title: 'Style guide' }} />
      <Stack.Screen name="no-card-camera" options={{ title: 'No-card photos' }} />
    </Stack>
  );
}

// The API no longer supports this build: one way forward, nothing that could fail in odd ways.
function UpdateRequired() {
  const store =
    Platform.OS === 'ios'
      ? { name: 'the App Store', button: 'Open App Store', url: 'https://apps.apple.com/app/id6844508816' }
      : { name: 'Google Play', button: 'Open Google Play', url: 'market://details?id=com.deckino.app' };
  return (
    <View style={styles.update}>
      <Backdrop />
      <Image
        source={require('../../assets/images/brand/logo-original.svg')}
        style={styles.logo}
        contentFit="contain"
        accessibilityLabel="Deckino"
      />
      <Text style={[type.title, styles.center]} accessibilityRole="header">
        Update Deckino
      </Text>
      <Text style={[type.body, styles.center, { color: colors.textMuted }]}>
        This version of Deckino is no longer supported. Update it from {store.name} to keep going.
      </Text>
      <Button
        label={store.button}
        onPress={() => Linking.openURL(store.url)}
        style={styles.action}
      />
    </View>
  );
}

const styles = StyleSheet.create({
  app: { flex: 1 },
  update: {
    ...StyleSheet.absoluteFill,
    backgroundColor: colors.background,
    alignItems: 'center',
    justifyContent: 'center',
    padding: 32,
    gap: 16,
  },
  // The SVG viewBox is 1200 x 396.58, including its own padding.
  logo: { width: 240, height: 240 * (396.58 / 1200) },
  center: { textAlign: 'center' },
  action: { alignSelf: 'stretch', marginTop: 8 },
});
