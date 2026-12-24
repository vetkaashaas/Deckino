import { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { AccessibilityInfo, Keyboard, Pressable, StyleSheet, Text, View } from 'react-native';
import { usePathname } from 'expo-router';
import Animated, { FadeInDown, FadeOutDown, useAnimatedStyle, useSharedValue, withTiming } from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Icon } from '@/components/icon';
import { colors, fonts, radius, type } from '@/theme';

type Message = { message: string; onPress?: () => void };
type Undo = Message & { path: string; label: string; undo: () => void };
type Toast = (Message & { undo?: never }) | Undo;

let current: Toast | null = null;
const listeners = new Set<() => void>();

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

function set(toast: Toast | null) {
  current = toast;
  listeners.forEach((listener) => listener());
}

export function showToast(toast: Message) {
  set(toast);
}

// The destination owns the action. For example, clearing the last card
// returns to /scan, while removing one of several stays on /tray.
export function showUndo(path: string, label: string, change: Message & { undo?: () => void }) {
  if (change.undo) set({ ...change, path, label, undo: change.undo });
  else showToast(change);
}

function consume(toast: Toast, action?: () => void) {
  if (current !== toast) return;
  set(null);
  action?.();
}

const SHOWN_MS = 8000;

export function useHeaderUndo() {
  const path = usePathname();
  return useSyncExternalStore(subscribe, () => current?.undo && current.path === path ? current : null);
}

export function HeaderUndo({ change }: { change: Undo }) {
  const opacity = useSharedValue(0);
  useEffect(() => {
    opacity.value = withTiming(1, { duration: 150 });
    const fade = setTimeout(() => { opacity.value = withTiming(0, { duration: 160 }); }, SHOWN_MS - 160);
    return () => clearTimeout(fade);
  }, [change, opacity]);
  const style = useAnimatedStyle(() => ({ opacity: opacity.value }));
  return (
    <Animated.View style={[styles.pill, style]} accessibilityLiveRegion="polite">
      <Pressable
        testID="header-undo"
        accessibilityRole="button"
        accessibilityLabel={`${change.message}. ${change.label}`}
        onPress={() => consume(change, change.undo)}
        style={({ pressed }) => [styles.action, pressed && styles.pressed]}
      >
        <Icon name="undo" size={18} tintColor={colors.lavender} />
        <Text numberOfLines={1} adjustsFontSizeToFit minimumFontScale={0.8} style={styles.label}>{change.label}</Text>
      </Pressable>
      {change.onPress && (
        <Pressable
          testID="header-open"
          accessibilityRole="button"
          accessibilityLabel={`Open destination. ${change.message}`}
          onPress={() => consume(change, change.onPress)}
          style={({ pressed }) => [styles.icon, pressed && styles.pressed]}
        >
          <Icon name="open_in_new" size={18} tintColor={colors.lavender} />
        </Pressable>
      )}
      <View style={styles.divider} />
      <Dismiss toast={change} />
    </Animated.View>
  );
}

function Dismiss({ toast }: { toast: Toast }) {
  return (
    <Pressable
      testID={toast.undo ? 'header-dismiss' : 'toast-dismiss'}
      accessibilityRole="button"
      accessibilityLabel="Dismiss notification"
      onPress={() => consume(toast)}
      style={({ pressed }) => [styles.icon, pressed && styles.pressed]}
    >
      <Icon name="close" size={18} tintColor={colors.textMuted} />
    </Pressable>
  );
}

// One timer across screen changes. An action can arrive before its screen
// becomes visible, so dismiss on leaving that screen, not on the way to it.
export function ToastHost() {
  const toast = useSyncExternalStore(subscribe, () => current);
  const path = usePathname();
  const seen = useRef<Undo | null>(null);
  useEffect(() => {
    if (!toast?.undo) {
      seen.current = null;
    } else if (toast.path === path) {
      if (seen.current !== toast) AccessibilityInfo.announceForAccessibility(`${toast.message}. ${toast.label} available.`);
      seen.current = toast;
    } else if (seen.current === toast) {
      consume(toast);
    }
  }, [path, toast]);
  useEffect(() => {
    if (!toast) return;
    const timer = setTimeout(() => consume(toast), SHOWN_MS);
    return () => clearTimeout(timer);
  }, [toast]);
  return toast && !toast.undo ? <Notice toast={toast} /> : null;
}

function Notice({ toast }: { toast: Message & { undo?: never } }) {
  const insets = useSafeAreaInsets();
  // Keep notices visible above the keyboard while adding by name.
  const [keyboard, setKeyboard] = useState(0);
  useEffect(() => {
    const shown = Keyboard.addListener('keyboardDidShow', (event) => setKeyboard(event.endCoordinates.height));
    const hidden = Keyboard.addListener('keyboardDidHide', () => setKeyboard(0));
    return () => {
      shown.remove();
      hidden.remove();
    };
  }, []);
  return (
    <View style={[styles.layer, { bottom: keyboard > 0 ? keyboard + 12 : insets.bottom + 92 }]} pointerEvents="box-none">
      <Animated.View entering={FadeInDown} exiting={FadeOutDown} style={styles.toast} accessibilityRole="alert">
        <Pressable
          style={styles.message}
          disabled={!toast.onPress}
          onPress={() => consume(toast, toast.onPress)}
          accessibilityRole={toast.onPress ? 'button' : 'text'}
        >
          <Text style={[type.body, styles.text]}>{toast.message}</Text>
        </Pressable>
        <Dismiss toast={toast} />
      </Animated.View>
    </View>
  );
}

const styles = StyleSheet.create({
  pill: {
    flexDirection: 'row', alignItems: 'center', alignSelf: 'center', maxWidth: '100%',
    height: 44, borderRadius: radius.pill, backgroundColor: '#281A36',
    borderWidth: 1, borderColor: 'rgba(199,155,242,0.29)',
  },
  action: {
    flexDirection: 'row', alignItems: 'center', flexShrink: 1, gap: 6,
    paddingLeft: 14, paddingRight: 10, height: 44,
  },
  label: { flexShrink: 1, color: colors.lavender, fontFamily: fonts.body, fontSize: 14, fontWeight: '600' },
  icon: { width: 44, height: 44, alignItems: 'center', justifyContent: 'center' },
  divider: { height: 16, width: 1, backgroundColor: colors.glassBorder },
  pressed: { opacity: 0.6 },
  layer: { position: 'absolute', left: 16, right: 16 },
  toast: {
    flexDirection: 'row',
    alignItems: 'center',
    minHeight: 52,
    paddingLeft: 18,
    paddingRight: 8,
    borderRadius: radius.md,
    backgroundColor: '#2A1B38',
    borderWidth: 1,
    borderColor: colors.glassBorder,
    boxShadow: '0 8px 24px rgba(0, 0, 0, 0.5)',
  },
  message: { flex: 1, paddingVertical: 12 },
  text: { fontWeight: '500' },
});

/** Runs a change; a failure says why in a toast (the API's message, or "Can't reach Deckino…"). */
export async function attempt(change: () => Promise<unknown>): Promise<boolean> {
  try {
    await change();
    return true;
  } catch (error) {
    showToast({ message: error instanceof Error ? error.message : String(error) });
    return false;
  }
}
