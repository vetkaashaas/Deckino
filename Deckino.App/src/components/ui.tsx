import { useEffect, useState, type ReactNode } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Pressable,
  RefreshControl,
  StyleSheet,
  Switch,
  Text,
  TextInput,
  View,
  type StyleProp,
  type ViewStyle,
} from 'react-native';
import { Image } from 'expo-image';
import { useRouter } from 'expo-router';
import { SafeAreaView, useSafeAreaInsets } from 'react-native-safe-area-context';
import Animated, {
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withRepeat,
  withTiming,
} from 'react-native-reanimated';

import { useAccount, type AvatarCrop } from '@/api/account';
import { ping, useOffline } from '@/api/client';
import { queryClient } from '@/api/query-client';
import { Icon, type IconName } from '@/components/icon';
import { colors, fonts, gradients, radius, type } from '@/theme';

/**
 * The title of a page whose name arrives later (a card, a deck). A space, not '': on Android, react-native-screens
 * moves a header title that was ever empty 8dp closer to the back arrow, for good, so it sat apart from other pages'.
 */
export const LATER_TITLE = ' ';

/**
 * Every page's background: a soft wash of the brand purple from the top, gone by the middle. Linear and faint: the
 * dark radial glows this replaced showed in visible steps (banding) on OLED phones.
 */
export function Backdrop() {
  return <View style={styles.wash} pointerEvents="none" />;
}

/** A tab's page: the backdrop, safe area at the top, and its title bar with the profile avatar. */
export function Screen({ title, children }: { title: string; children: ReactNode }) {
  const offline = useOffline();
  // Any answer clears the note, so ask once even when this page has nothing to reload (a signed-out empty state).
  const retry = () => {
    void ping();
    void queryClient.refetchQueries({ type: 'active' });
  };
  return (
    <View style={styles.screen}>
      <Backdrop />
      <SafeAreaView style={styles.safe} edges={['top']}>
        <View style={styles.topBar}>
          {/* Shrinks before it cuts off (a large system font size). */}
          <Text style={[type.title, styles.title]} accessibilityRole="header" numberOfLines={1} adjustsFontSizeToFit minimumFontScale={0.7}>
            {title}
          </Text>
          <Avatar />
        </View>
        {offline ? (
          <Pressable onPress={retry} accessibilityRole="button" style={styles.offline}>
            <Text style={[type.label, { color: colors.danger }]}>{"You're offline. What you see may be out of date. Tap to try again."}</Text>
          </Pressable>
        ) : null}
        {children}
      </SafeAreaView>
    </View>
  );
}

/** A circular user avatar: card art when set (with saved pan/zoom crop), else the username's initial. */
export function UserAvatar({
  username,
  avatarUrl,
  crop,
  size = 40,
  borderColor = colors.glassBorder,
}: {
  username?: string;
  avatarUrl?: string | null;
  crop?: AvatarCrop | null;
  size?: number;
  borderColor?: string;
}) {
  const initial = username?.slice(0, 1).toUpperCase();
  const fontSize = Math.round(size * 0.44);
  const x = crop?.x ?? 0.5;
  const y = crop?.y ?? 0.5;
  const zoom = crop?.zoom ?? 1;
  return (
    <View
      style={[
        styles.userAvatar,
        {
          width: size,
          height: size,
          borderColor,
          backgroundColor: avatarUrl ? colors.surface : size >= 50 ? 'rgba(121, 17, 203, 0.35)' : colors.surface,
        },
      ]}
    >
      {avatarUrl ? (
        <Image
          source={avatarUrl}
          style={[
            styles.avatarImage,
            zoom > 1 && {
              transform: [
                { translateX: (0.5 - x) * size * (zoom - 1) },
                { translateY: (0.5 - y) * size * (zoom - 1) },
                { scale: zoom },
              ],
            },
          ]}
          contentFit="cover"
          contentPosition={{ left: `${x * 100}%`, top: `${y * 100}%` }}
          accessibilityIgnoresInvertColors
        />
      ) : initial ? (
        <Text style={[styles.initial, { fontSize }]}>{initial}</Text>
      ) : (
        <Icon name="person" size={Math.round(size * 0.5)} tintColor={colors.text} />
      )}
    </View>
  );
}

/** Opens Profile: the account's card-art picture or initial when signed in, else a person outline. */
export function Avatar() {
  const router = useRouter();
  const account = useAccount().data;
  return (
    <Pressable
      onPress={() => router.push('/profile')}
      accessibilityRole="button"
      accessibilityLabel="Profile and settings"
      hitSlop={8}
      style={({ pressed }) => [pressed && styles.pressed]}
    >
      <UserAvatar username={account?.username} avatarUrl={account?.avatarUrl} crop={account?.avatarCrop} size={40} />
    </Pressable>
  );
}

export function Button({
  label,
  onPress,
  icon,
  leading,
  variant = 'primary',
  disabled,
  style,
}: {
  label: string;
  onPress: () => void;
  icon?: IconName;
  /** In place of `icon`, for what isn't a symbol (the Google logo). */
  leading?: ReactNode;
  /** `danger` for what can't be undone (solid red); `remove` for a remove that can (red words on a quiet button). */
  variant?: 'primary' | 'secondary' | 'danger' | 'remove';
  /** Dimmed and untappable, until the screen has what the action needs. */
  disabled?: boolean;
  style?: StyleProp<ViewStyle>;
}) {
  const ink = variant === 'remove' ? colors.danger : colors.text;
  return (
    <Pressable
      // A new view when the variant changes (a bar swapping Move for Scan): Android crashed adding a gradient to a
      // button already on screen (LinearGradient IllegalArgumentException, RN 0.86). Danger still has one.
      key={variant}
      onPress={onPress}
      disabled={disabled}
      accessibilityRole="button"
      accessibilityState={{ disabled }}
      style={({ pressed }) => [
        styles.button,
        variant === 'primary' ? styles.buttonPrimary : variant === 'danger' ? styles.buttonDanger : styles.buttonSecondary,
        variant === 'remove' && styles.buttonRemove,
        pressed && styles.pressed,
        disabled && { opacity: 0.4 },
        style,
      ]}
    >
      {icon ? <Icon name={icon} size={20} tintColor={ink} /> : leading}
      <Text style={[styles.buttonLabel, { color: ink }]}>{label}</Text>
    </Pressable>
  );
}

export function Chip({
  label,
  selected,
  onPress,
  accessibilityLabel,
}: {
  label: ReactNode;
  selected: boolean;
  onPress: () => void;
  accessibilityLabel?: string;
}) {
  return (
    <Pressable
      onPress={onPress}
      accessibilityRole="button"
      accessibilityState={{ selected }}
      accessibilityLabel={accessibilityLabel}
      style={({ pressed }) => [styles.chip, selected && styles.chipSelected, pressed && styles.pressed]}
    >
      {typeof label === 'string' ? (
        <Text style={[styles.chipLabel, selected && styles.chipLabelSelected]}>{label}</Text>
      ) : (
        label
      )}
    </Pressable>
  );
}

/**
 * A sheet from the bottom: a title, its choices and Done. The one way to pick from a short list (the Cards tab's
 * filters, the Decks tab's format), so there is one thing to learn. It rises with the keyboard for a text field.
 */
export function Sheet({
  visible,
  title,
  onClose,
  onDone = onClose,
  onShow,
  children,
}: {
  visible: boolean;
  title: string;
  onClose: () => void;
  onDone?: () => void;
  onShow?: () => void;
  children: ReactNode;
}) {
  const insets = useSafeAreaInsets();
  return (
    <Modal visible={visible} transparent animationType="slide" onRequestClose={onClose} onShow={onShow}>
      <KeyboardAvoidingView behavior="padding" style={styles.sheetFrame}>
        <Pressable style={styles.backdrop} onPress={onClose} accessibilityLabel={`Close ${title.toLowerCase()}`} />
        <View style={[styles.sheet, { paddingBottom: insets.bottom + 24 }]}>
          <View style={styles.handle} />
          <Text style={type.heading}>{title}</Text>
          {children}
          <Button label="Done" onPress={onDone} />
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}

/** An invitation where content will be: icon, headline, one line, and an optional action. */
export function EmptyState({
  icon,
  title,
  body,
  action,
}: {
  icon: IconName;
  title: string;
  body: string;
  action?: { label: string; onPress: () => void };
}) {
  return (
    <View style={styles.empty}>
      <View style={styles.emptyIcon}>
        <Icon name={icon} size={30} tintColor={colors.lavender} />
      </View>
      <Text style={[type.heading, styles.center]}>{title}</Text>
      <Text style={[type.body, styles.center, { color: colors.textMuted }]}>{body}</Text>
      {action ? <Button label={action.label} onPress={action.onPress} style={styles.emptyAction} /> : null}
    </View>
  );
}

export function ErrorState({ message, onRetry }: { message: string; onRetry: () => void }) {
  return (
    <View style={styles.empty} accessibilityRole="alert">
      <View style={[styles.emptyIcon, styles.errorIcon]}>
        <Icon name="cloud_off" size={30} tintColor={colors.danger} />
      </View>
      <Text style={[type.body, styles.center, { color: colors.textMuted }]}>{message}</Text>
      <Button label="Try again" variant="secondary" onPress={onRetry} style={styles.emptyAction} />
    </View>
  );
}

/** A pulsing placeholder in the shape of what is loading. Still when the system asks for reduced motion. */
export function Skeleton({ style }: { style?: StyleProp<ViewStyle> }) {
  const reduceMotion = useReducedMotion();
  const opacity = useSharedValue(0.5);
  useEffect(() => {
    if (!reduceMotion) opacity.value = withRepeat(withTiming(1, { duration: 700 }), -1, true);
  }, [opacity, reduceMotion]);
  const animated = useAnimatedStyle(() => ({ opacity: opacity.value }));
  return <Animated.View style={[styles.skeleton, animated, style]} accessibilityLabel="Loading" />;
}

/**
 * A list's pull to refresh, in the brand's colours. It spins for a pull only: a refetch after a change elsewhere
 * (a scan saved, a card moved) updates the list quietly.
 */
export function usePullToRefresh(refetch: () => Promise<unknown>) {
  const [pulling, setPulling] = useState(false);
  return (
    <RefreshControl
      refreshing={pulling}
      onRefresh={() => {
        setPulling(true);
        void refetch().finally(() => setPulling(false));
      }}
      tintColor={colors.lavender}
      colors={[colors.purple]}
    />
  );
}

/** A search field with its icon and a clear button (Cards, public decks). */
export function SearchBox({
  value,
  onChangeText,
  onSubmit,
  placeholder,
  label,
  style,
}: {
  value: string;
  onChangeText: (value: string) => void;
  onSubmit: () => void;
  placeholder: string;
  label: string;
  style?: StyleProp<ViewStyle>;
}) {
  return (
    <View style={[styles.searchBox, style]}>
      <Icon name="search" size={20} tintColor={colors.textMuted} />
      <TextInput
        value={value}
        onChangeText={onChangeText}
        onSubmitEditing={onSubmit}
        placeholder={placeholder}
        placeholderTextColor={colors.textDim}
        accessibilityLabel={label}
        returnKeyType="search"
        autoCorrect={false}
        style={styles.searchInput}
      />
      {value ? (
        <Pressable onPress={() => onChangeText('')} accessibilityLabel="Clear search" hitSlop={10}>
          <Icon name="close" size={20} tintColor={colors.textMuted} />
        </Pressable>
      ) : null}
    </View>
  );
}

/** A row with a leading thumbnail or icon, title, detail and trailing content. */
export function ListRow({
  leading,
  title,
  detail,
  trailing,
  onPress,
  accessibilityLabel,
  danger,
}: {
  leading?: ReactNode;
  title: string;
  detail?: string;
  trailing?: ReactNode;
  onPress?: () => void;
  /** Only when it says more than the title (Maestro matches it before the text inside). */
  accessibilityLabel?: string;
  /** A red title, for a row that deletes something. */
  danger?: boolean;
}) {
  return (
    <Pressable
      onPress={onPress}
      disabled={!onPress}
      accessibilityRole={onPress ? 'button' : undefined}
      accessibilityLabel={accessibilityLabel}
      style={({ pressed }) => [styles.row, pressed && styles.pressed]}
    >
      {leading}
      <View style={styles.rowText}>
        <Text style={[type.body, { fontWeight: '500' }, danger && { color: colors.danger }]} numberOfLines={2}>
          {title}
        </Text>
        {detail ? (
          <Text style={type.label} numberOfLines={1}>
            {detail}
          </Text>
        ) : null}
      </View>
      {trailing}
    </Pressable>
  );
}

/** A ListRow with a switch; the whole row toggles it. */
export function SwitchRow({
  title,
  detail,
  value,
  onChange,
}: {
  title: string;
  detail?: string;
  value: boolean;
  onChange: (value: boolean) => void;
}) {
  return (
    <ListRow
      title={title}
      detail={detail}
      onPress={() => onChange(!value)}
      trailing={
        <Switch
          value={value}
          onValueChange={onChange}
          accessibilityLabel={title}
          trackColor={{ false: colors.glassBorder, true: colors.purple }}
          thumbColor={value ? colors.text : colors.textMuted}
        />
      }
    />
  );
}

const styles = StyleSheet.create({
  sheetFrame: { flex: 1 },
  backdrop: { flex: 1, backgroundColor: 'rgba(0, 0, 0, 0.55)' },
  sheet: {
    backgroundColor: colors.surface,
    borderTopLeftRadius: radius.lg,
    borderTopRightRadius: radius.lg,
    padding: 24,
    gap: 16,
    borderTopWidth: 1,
    borderColor: colors.glassBorder,
  },
  handle: { alignSelf: 'center', width: 40, height: 4, borderRadius: 2, backgroundColor: colors.textDim },
  screen: { flex: 1, backgroundColor: colors.background },
  wash: {
    ...StyleSheet.absoluteFill,
    experimental_backgroundImage: 'linear-gradient(180deg, rgba(121, 17, 203, 0.14) 0%, rgba(121, 17, 203, 0) 55%)',
  },
  safe: { flex: 1 },
  topBar: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    paddingHorizontal: 20,
    paddingTop: 8,
    paddingBottom: 12,
    gap: 12,
  },
  title: { flexShrink: 1 },
  offline: { paddingHorizontal: 20, paddingBottom: 8 },
  userAvatar: {
    borderRadius: radius.pill,
    overflow: 'hidden',
    alignItems: 'center',
    justifyContent: 'center',
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  avatarImage: { width: '100%', height: '100%' },
  initial: { fontFamily: fonts.heading, fontSize: 18, fontWeight: '600', color: colors.text },
  pressed: { opacity: 0.8, transform: [{ scale: 0.98 }] },
  button: {
    minHeight: 52,
    paddingHorizontal: 22,
    borderRadius: radius.pill,
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 10,
  },
  // Solid and flat: the Scan tab's button is the one thing on screen that glows.
  buttonPrimary: { backgroundColor: colors.purple },
  buttonDanger: { experimental_backgroundImage: gradients.danger },
  buttonSecondary: { backgroundColor: colors.surface, borderWidth: 1, borderColor: colors.glassBorder },
  buttonRemove: { borderColor: 'rgba(255, 90, 122, 0.30)' },
  buttonLabel: { fontFamily: fonts.body, color: colors.text, fontSize: 16, fontWeight: '600' },
  chip: {
    minHeight: 40,
    paddingHorizontal: 14,
    borderRadius: radius.pill,
    borderWidth: 1,
    borderColor: colors.glassBorder,
    backgroundColor: colors.surface,
    alignItems: 'center',
    justifyContent: 'center',
    flexDirection: 'row',
    gap: 6,
  },
  chipSelected: { borderColor: colors.lavender, backgroundColor: 'rgba(121, 17, 203, 0.28)' },
  chipLabel: { fontFamily: fonts.body, color: colors.textMuted, fontSize: 14 },
  chipLabelSelected: { color: colors.text, fontWeight: '600' },
  empty: { alignItems: 'center', gap: 12, paddingHorizontal: 32, paddingVertical: 48 },
  emptyIcon: {
    width: 64,
    height: 64,
    borderRadius: radius.lg,
    alignItems: 'center',
    justifyContent: 'center',
    backgroundColor: 'rgba(121, 17, 203, 0.18)',
  },
  errorIcon: { backgroundColor: 'rgba(255, 90, 122, 0.14)' },
  emptyAction: { marginTop: 8, alignSelf: 'stretch' },
  center: { textAlign: 'center' },
  skeleton: { backgroundColor: colors.surface, borderRadius: radius.sm },
  searchBox: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 10,
    paddingHorizontal: 14,
    minHeight: 52,
    borderRadius: radius.md,
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  searchInput: { flex: 1, fontFamily: fonts.body, fontSize: 16, color: colors.text, paddingVertical: 12 },
  row: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 14,
    minHeight: 56,
    paddingVertical: 8,
  },
  rowText: { flex: 1, gap: 2 },
});
