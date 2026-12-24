import { memo } from 'react';
import { StyleSheet } from 'react-native';
import Animated, { type useAnimatedStyle } from 'react-native-reanimated';

// Four narrow gradients leave the camera centre untouched. An inset shadow would
// require a full-screen blur, twice for the violet and gold Supernova rim.
const rims = {
  1: 'rgba(242,210,122,.57) 0%, rgba(242,210,122,.22) 40%, rgba(242,210,122,0) 100%',
  2: 'rgba(237,113,8,.72) 0%, rgba(237,113,8,.26) 38%, rgba(237,113,8,0) 100%',
  3: '#ffeab1 0%, rgba(185,86,255,.87) 12%, rgba(142,20,255,.45) 38%, rgba(142,20,255,0) 100%',
};

export const ScanGlow = memo(function ScanGlow({ tier, fade }: {
  tier: 1 | 2 | 3;
  fade?: ReturnType<typeof useAnimatedStyle<{ opacity: number }>>;
}) {
  const depth = tier === 3 ? 94 : tier === 2 ? 76 : 72;
  const gradient = (degrees: number) => `linear-gradient(${degrees}deg, ${rims[tier]})`;
  return (
    <>
      <Animated.View style={[fade, styles.horizontal, { top: 0, height: depth, experimental_backgroundImage: gradient(180) }]} />
      <Animated.View style={[fade, styles.horizontal, { bottom: 0, height: depth, experimental_backgroundImage: gradient(0) }]} />
      <Animated.View style={[fade, styles.vertical, { left: 0, width: depth, experimental_backgroundImage: gradient(90) }]} />
      <Animated.View style={[fade, styles.vertical, { right: 0, width: depth, experimental_backgroundImage: gradient(270) }]} />
    </>
  );
});

const styles = StyleSheet.create({
  horizontal: { position: 'absolute', left: 0, right: 0 },
  vertical: { position: 'absolute', top: 0, bottom: 0 },
});
