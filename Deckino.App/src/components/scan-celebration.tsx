import { Image, useImage } from 'expo-image';
import { memo, useEffect } from 'react';
import { StyleSheet, View } from 'react-native';
import Animated, {
  cancelAnimation, Easing, interpolate, useAnimatedStyle, useReducedMotion, useSharedValue, withSequence, withTiming,
} from 'react-native-reanimated';

import type { CardSpot } from './scan-feedback';
import { ScanFrameProbe } from './scan-frame-probe';
import { ScanGlow } from './scan-glow';
import { profileScans, scanRendering } from '../../modules/scan-refresh';
import { colors } from '@/theme';

export interface ScanFlash {
  key: string;
  tier: 1 | 2 | 3;
  spot: CardSpot;
}

// Keep decoded native images for this camera session only. Fall back to the
// bundled asset if a card arrives before preload finishes.
function useTexture(asset: number, size: number) {
  return useImage(asset, { maxWidth: size, maxHeight: size }) ?? asset;
}

function useTextures() {
  return {
    starburst: useTexture(require('../../assets/images/scan/starburst.png'), 864),
    supernova: useTexture(require('../../assets/images/scan/supernova.png'), 864),
    gold: useTexture(require('../../assets/images/scan/gold-frame.png'), 816),
    violet: useTexture(require('../../assets/images/scan/violet-frame.png'), 648),
    orbits: useTexture(require('../../assets/images/scan/orbits.png'), 980),
    comet: useTexture(require('../../assets/images/scan/comet.png'), 496),
    sheen: useTexture(require('../../assets/images/scan/sheen.png'), 136),
  };
}

export const ScanCelebration = memo(function ScanCelebration({ flash }: { flash: ScanFlash | null }) {
  const reduced = useReducedMotion();
  return reduced ? null : <CachedCelebration flash={flash} />;
});

function CachedCelebration({ flash }: { flash: ScanFlash | null }) {
  const textures = useTextures();
  if (!flash) return null;
  return flash.tier === 1
    ? <GoldFlash key={flash.key} />
    : <Burst key={flash.key} tier={flash.tier} spot={flash.spot} textures={textures} />;
}

function GoldFlash() {
  const glow = useSharedValue(0);
  useEffect(() => {
    glow.value = withSequence(
      withTiming(1, { duration: 150 }),
      withTiming(.6, { duration: 200 }),
      withTiming(1, { duration: 150 }),
      withTiming(0, { duration: 700 }),
    );
    return () => cancelAnimation(glow);
  }, [glow]);
  const style = useAnimatedStyle(() => ({ opacity: glow.value }));
  return (
    <Animated.View pointerEvents="none" style={[styles.flash, style]}>
      {profileScans && <ScanFrameProbe tier={1} progress={glow} />}
      <ScanGlow tier={1} />
    </Animated.View>
  );
}

function Burst({ tier, spot, textures }: {
  tier: 2 | 3;
  spot: CardSpot;
  textures: ReturnType<typeof useTextures>;
}) {
  const t = useSharedValue(0);
  const nova = tier === 3;
  useEffect(() => {
    t.value = withTiming(1, { duration: nova ? 1670 : 1280, easing: Easing.linear });
    return () => cancelAnimation(t);
  }, [nova, t]);
  const fade = useAnimatedStyle(() => ({ opacity: interpolate(t.value, [0, .19, .5, 1], [0, 1, .92, 0]) }));
  const spread = useAnimatedStyle(() => ({
    transform: [{ scale: interpolate(t.value, [0, .29, 1], [.88, 1, 1.23]) }],
  }));
  const orbit = useAnimatedStyle(() => ({
    transform: [{ rotate: `${-24 + t.value * 38}deg` }, { scale: .67 + t.value * .54 }],
  }));
  const trails = useAnimatedStyle(() => ({
    transform: [{ rotate: `${54 - t.value * 138}deg` }, { scale: interpolate(t.value, [0, .38, 1], [.73, 1, 1.1]) }],
  }));
  const sweep = useAnimatedStyle(() => ({
    transform: [{ translateX: interpolate(t.value, [.22, .7], [-spot.width, spot.width], 'clamp') }],
  }));

  // Artwork coordinates match scripts/make-scan-textures.cjs. Scale the
  // layers together so the border stays pinned to the detected card.
  const unit = spot.width / 258;
  const transform = [{ rotate: `${spot.angle ?? 0}rad` }];
  // Only draw the occupied part of each texture. Transform about the card centre.
  const centered = (width: number, height: number) => ({
    position: 'absolute' as const, width: width * unit, height: height * unit,
    left: (270 - width / 2) * unit, top: (270 - height / 2) * unit,
  });
  const comet = { position: 'absolute' as const, width: 248 * unit, height: 168 * unit };
  return (
    <View pointerEvents="none" style={styles.layer}>
      {profileScans && <ScanFrameProbe tier={tier} progress={t} />}
      <ScanGlow tier={tier} fade={fade} />
      {scanRendering.burst && (
        <View style={{
          position: 'absolute', left: spot.x - 270 * unit, top: spot.y - 270 * unit,
          width: 540 * unit, height: 540 * unit, transform,
        }}>
          <Animated.View style={[centered(470, 540), spread, fade]}>
            <Image source={nova ? textures.supernova : textures.starburst} style={StyleSheet.absoluteFill} contentFit="fill" />
          </Animated.View>
          {nova && (
            <>
              <Animated.View style={[centered(460, 490), orbit, fade]}>
                <Image source={textures.orbits} style={StyleSheet.absoluteFill} contentFit="fill" />
              </Animated.View>
              <Animated.View style={[StyleSheet.absoluteFill, trails, fade]}>
                <Image source={textures.comet} style={[comet, { left: 80 * unit, top: 10 * unit }]} contentFit="fill" />
                <Image source={textures.comet} style={[comet, {
                  right: 80 * unit, bottom: 10 * unit, transform: [{ rotate: '180deg' }],
                }]} contentFit="fill" />
              </Animated.View>
            </>
          )}
          <Animated.View style={[nova ? centered(450, 540) : centered(410, 510), fade]}>
            <Image source={nova ? textures.violet : textures.gold} style={StyleSheet.absoluteFill} contentFit="fill" />
          </Animated.View>
          {scanRendering.sheen && (
            <View style={[centered(258, 360), styles.clip]}>
              <Animated.View style={[StyleSheet.absoluteFill, sweep, fade]}>
                <Image source={textures.sheen} contentFit="fill" style={{
                  position: 'absolute', width: 136 * unit, height: 444 * unit, left: 61 * unit, top: -42 * unit,
                  transform: [{ rotate: '25deg' }],
                }} />
              </Animated.View>
            </View>
          )}
        </View>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  flash: { ...StyleSheet.absoluteFill, zIndex: 40, borderWidth: 4, borderColor: colors.warning },
  layer: { ...StyleSheet.absoluteFill, zIndex: 19, overflow: 'hidden' },
  clip: { position: 'absolute', borderRadius: '5%', overflow: 'hidden' },
});
