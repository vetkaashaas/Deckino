import { useEffect } from 'react';
import { PixelRatio, Platform, Pressable, StyleSheet, Text, View } from 'react-native';
import Animated, {
  Easing,
  FadeIn,
  FadeOut,
  interpolate,
  useAnimatedStyle,
  useSharedValue,
  withRepeat,
  withSequence,
  withTiming,
} from 'react-native-reanimated';
import { runOnJS } from 'react-native-worklets';

import { Image, useImage } from 'expo-image';
import type { AlertTier } from '@/scan/feedback';
import { BrandCard } from '@/components/card-visuals';
import { Icon } from '@/components/icon';
import { CARD_ASPECT_RATIO } from '@/components/scan-frame';
import { colors, fonts, radius } from '@/theme';
import { scanRendering } from '../../modules/scan-refresh';

// The scanner's light feedback (AppPlan, Phase A5): a small pill naming the card, a hint only when something is
// wrong, and the card flying into the tray. The camera keeps the screen.

/** The card just recognized: "Lightning Bolt · $1.20". The price and the tap to open the card come a moment after the
 * name, once the API has answered. */
export function ScanToast({
  name,
  detail,
  tier = 0,
  onPress,
}: {
  name: string;
  detail: string | null;
  /** Worth the valuable-card alert (Profile): gold, with a pulse. */
  tier?: AlertTier;
  /** Opens the card. */
  onPress?: () => void;
}) {
  const valuable = tier > 0;
  const pulse = useSharedValue(1);
  useEffect(() => {
    // The toast stays up for the next card: one that isn't valuable stops the pulse.
    pulse.value = valuable
      ? withRepeat(withSequence(withTiming(tier === 3 ? 1.1 : 1.06, { duration: 160 }), withTiming(1, { duration: 220 })), 3)
      : withTiming(1, { duration: 120 });
  }, [valuable, pulse, tier]);
  const pulseStyle = useAnimatedStyle(() => ({ transform: [{ scale: pulse.value }] }));
  return (
    <Animated.View
      entering={FadeIn.duration(150)}
      exiting={FadeOut.duration(200)}
      style={[styles.toast, valuable && styles.valuableToast, tier === 3 && styles.supernova, pulseStyle]}
    >
      <Pressable
        onPress={onPress}
        accessibilityRole="button"
        accessibilityHint={onPress && 'Opens the card'}
        disabled={!onPress}
        style={({ pressed }) => [styles.toastRow, pressed && styles.pressed]}
      >
        <Text style={styles.name} numberOfLines={1}>
          {name}
        </Text>
        {detail !== null ? (
          <Text style={[styles.detail, valuable && styles.valuableDetail, tier >= 2 && styles.majorPrice, tier === 3 && styles.topPrice]} numberOfLines={1}>
            {detail}
          </Text>
        ) : null}
      </Pressable>
    </Animated.View>
  );
}

/** What to fix, only when something stops the scan: "Fit the whole card in the frame". */
export function ScanHint({ text }: { text: string }) {
  return (
    <Animated.View entering={FadeIn.duration(150)} exiting={FadeOut.duration(200)} style={[styles.toast, styles.hint]}>
      <Icon name="warning" size={16} tintColor={colors.danger} />
      <Text style={styles.hintText}>{text}</Text>
    </Animated.View>
  );
}

/** A point on screen and a card width there; the card's centre. */
export interface CardSpot {
  x: number;
  y: number;
  width: number;
  angle?: number;
}

// Only the temporary flying card is downsampled. Camera previews are
// already 126 x 176 and must never go through the file cache.
const flightPixels = 320;

function FlightArtwork({ uri }: { uri: string }) {
  const image = useImage(uri, { maxWidth: flightPixels, maxHeight: 448, onError: () => {
    // The branded card is also the offline fallback for this half-second flight.
  } });
  return image ? <Image source={image} style={StyleSheet.absoluteFill} transition={0} /> : <BrandCard />;
}

/** The added card shrinking from the frame into the tray, once. */
export function FlyingCard({
  uri,
  preview,
  from,
  to,
  valuable = false,
  onDone,
}: {
  uri: string | null;
  /** Temporary rectified camera image, never saved. */
  preview: string | null;
  from: CardSpot;
  to: CardSpot;
  /** Glows gold on its way (the valuable-card alert). */
  valuable?: boolean;
  onDone: () => void;
}) {
  // The cached surface includes the shadow. Limit its physical size even when
  // the card fills the camera, then animate the entire layer about its centre.
  const cache = Platform.OS === 'android' && scanRendering.cacheFlight;
  const width = cache ? Math.min(from.width, flightPixels / PixelRatio.get()) : from.width;
  const height = width / CARD_ASPECT_RATIO;
  const margin = width * 60 / 258;
  const progress = useSharedValue(0);
  useEffect(() => {
    progress.value = withTiming(1, { duration: 500, easing: Easing.inOut(Easing.cubic) }, (finished) => {
      if (finished) runOnJS(onDone)();
    });
    // Once, as it appears.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const style = useAnimatedStyle(() => ({
    opacity: interpolate(progress.value, [0, 0.85, 1], [1, 1, 0]),
    transform: [
      { translateX: (to.x - from.x) * progress.value },
      { translateY: (to.y - from.y) * progress.value },
      { rotate: `${(from.angle ?? 0) * (1 - progress.value)}rad` },
      { scale: interpolate(progress.value, [0, 1], [from.width / width, to.width / width]) },
    ],
  }));
  return (
    <Animated.View
      pointerEvents="none"
      renderToHardwareTextureAndroid={cache}
      style={[styles.flying, {
        left: from.x - width / 2 - margin, top: from.y - height / 2 - margin,
        width: width + 2 * margin, height: height + 2 * margin,
      }, style]}
    >
      <Image
        source={valuable ? require('../../assets/images/scan/flight-gold.png') : require('../../assets/images/scan/flight-shadow.png')}
        contentFit="fill"
        style={StyleSheet.absoluteFill}
        transition={0}
      />
      <View style={{ margin, width, height, borderRadius: width * .05, overflow: 'hidden' }}>
        {preview ? (
          <Image source={{ uri: preview }} style={StyleSheet.absoluteFill} cachePolicy="none" transition={0} />
        ) : uri ? <FlightArtwork uri={uri} /> : <BrandCard />}
      </View>
    </Animated.View>
  );
}

const styles = StyleSheet.create({
  toast: {
    alignSelf: 'center',
    maxWidth: '100%',
    gap: 6,
    paddingHorizontal: 14,
    paddingVertical: 8,
    borderRadius: radius.lg,
    backgroundColor: colors.glass,
    borderWidth: 1,
    borderColor: colors.glassBorder,
    boxShadow: '0 6px 20px rgba(0, 0, 0, 0.45)',
  },
  toastRow: { flexDirection: 'row', alignItems: 'center', gap: 8, minHeight: 28 },
  pressed: { opacity: 0.7 },
  name: { flexShrink: 1, fontFamily: fonts.heading, fontSize: 16, fontWeight: '600', color: colors.text },
  detail: { fontFamily: fonts.body, fontSize: 15, fontWeight: '600', color: colors.success },
  majorPrice: { fontFamily: fonts.heading, fontSize: 19 },
  topPrice: { color: '#ffdf8e', fontSize: 22 },
  supernova: { borderColor: '#fff0ae', backgroundColor: '#1d102a', boxShadow: '0 0 24px #ffc446aa, 0 0 40px #aa58ff66' },
  hint: { flexDirection: 'row', alignItems: 'center', gap: 8, minHeight: 44 },
  hintText: { flexShrink: 1, fontFamily: fonts.body, fontSize: 15, fontWeight: '600', color: colors.text },
  flying: { position: 'absolute', zIndex: 50 },
  valuableToast: { borderColor: colors.warning, boxShadow: '0 0 24px rgba(242, 210, 122, 0.55)' },
  valuableDetail: { color: colors.warning, fontWeight: '600' },
});
