import { useRef } from 'react';
import { Pressable, ScrollView, StyleSheet, Text, View, useWindowDimensions } from 'react-native';
import { Image } from 'expo-image';
import { useRouter } from 'expo-router';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { cardCount, useBinders, type BinderSummary } from '@/api/binders';
import { formatLabel, useDecks, type DeckSummary } from '@/api/decks';
import { ManaCost } from '@/components/card-visuals';
import { ART } from '@/components/deck-tile';
import { Icon, type IconName } from '@/components/icon';
import { Skeleton } from '@/components/ui';
import { usePreferences } from '@/preferences';
import { saveTray, type TrayTarget } from '@/scan/tray';
import { colors, fonts, radius, type } from '@/theme';

const SIDE = 20;
const GAP = 12;

// Where the scanned cards go: a binder, a deck, a new one of either, or the wishlist. Picking one adds the tray right away.
export default function TrayBinderScreen() {
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const { width } = useWindowDimensions();
  const tileWidth = (width - SIDE * 2 - GAP) / 2;

  const { currency } = usePreferences();
  const binders = useBinders(currency);
  const decks = useDecks();
  const picked = useRef(false);

  function choose(target: TrayTarget) {
    if (picked.current) return;
    picked.current = true;
    router.back();
    void saveTray(target);
  }

  return (
    <ScrollView
      contentContainerStyle={[styles.content, { paddingBottom: 28 + insets.bottom }]}
      showsVerticalScrollIndicator={false}
    >
      <Text style={[type.body, styles.note]}>Add the scanned cards to:</Text>

      <Text style={styles.heading} accessibilityRole="header">
        Binders
      </Text>
      <View style={styles.grid}>
        <CreateTile
          label="New binder"
          width={tileWidth}
          onPress={() => router.push({ pathname: '/binder/new', params: { then: 'scan' } })}
        />
        {binders.isPending && !binders.data ? (
          <Skeleton style={{ width: tileWidth, aspectRatio: ART, borderRadius: radius.md }} />
        ) : (
          binders.data?.map((binder) => (
            <BinderChoiceTile
              key={binder.id}
              binder={binder}
              width={tileWidth}
              onPress={() => choose({ kind: 'binder', id: binder.id, name: binder.name })}
            />
          ))
        )}
      </View>

      <View style={styles.divider} />

      <Text style={styles.heading} accessibilityRole="header">
        Decks
      </Text>
      <View style={styles.grid}>
        <CreateTile
          label="New deck"
          width={tileWidth}
          onPress={() => router.push({ pathname: '/deck/new', params: { then: 'scan' } })}
        />
        {decks.isPending && !decks.data ? (
          <Skeleton style={{ width: tileWidth, aspectRatio: ART, borderRadius: radius.md }} />
        ) : (
          decks.data?.map((deck) => (
            <DeckChoiceTile
              key={deck.id}
              deck={deck}
              width={tileWidth}
              onPress={() => choose({ kind: 'deck', id: deck.id, name: deck.name })}
            />
          ))
        )}
      </View>

      <View style={styles.divider} />

      <Pressable
        onPress={() => choose({ kind: 'wishlist', id: '', name: 'your wishlist' })}
        accessibilityRole="button"
        style={({ pressed }) => [styles.wishlistCard, pressed && styles.pressed]}
      >
        <View style={styles.wishlistIcon}>
          <Icon name="favorite" size={22} tintColor={colors.violet} />
        </View>
        <View style={styles.wishlistText}>
          <Text style={styles.tileName}>Wishlist</Text>
          <Text style={type.caption}>Cards you want to pick up</Text>
        </View>
        <Icon name="chevron_right" size={18} tintColor={colors.textDim} />
      </Pressable>
    </ScrollView>
  );
}

/** MTG Arena-style blank tile with a big + to create a new binder or deck inline. */
function CreateTile({ label, width, onPress }: { label: string; width: number; onPress: () => void }) {
  return (
    <Pressable
      onPress={onPress}
      accessibilityRole="button"
      accessibilityLabel={label}
      style={({ pressed }) => [{ width }, styles.tile, pressed && styles.pressed]}
    >
      <View style={[styles.art, styles.createArt, { width }]}>
        <View style={styles.plusCircle}>
          <Icon name="add" size={30} tintColor={colors.violet} weight="bold" />
        </View>
      </View>
      <Text style={[styles.tileName, styles.createLabel]} numberOfLines={1}>
        {label}
      </Text>
      <Text style={type.caption} numberOfLines={1}>
        Create & add
      </Text>
    </Pressable>
  );
}

function BinderChoiceTile({
  binder,
  width,
  onPress,
}: {
  binder: BinderSummary;
  width: number;
  onPress: () => void;
}) {
  return (
    <ChoiceTile
      width={width}
      cover={binder.cover}
      fallbackIcon="collections_bookmark"
      title={binder.name}
      subtitle={binder.cardCount > 0 ? cardCount(binder.cardCount) : 'Empty'}
      onPress={onPress}
    />
  );
}

function DeckChoiceTile({
  deck,
  width,
  onPress,
}: {
  deck: DeckSummary;
  width: number;
  onPress: () => void;
}) {
  return (
    <ChoiceTile
      width={width}
      cover={deck.cover}
      fallbackIcon="style"
      title={deck.name}
      subtitle={`${formatLabel(deck.format)} · ${cardCount(deck.cardCount)}`}
      colorIdentity={deck.colorIdentity}
      onPress={onPress}
    />
  );
}

function ChoiceTile({
  width,
  cover,
  fallbackIcon,
  title,
  subtitle,
  colorIdentity,
  onPress,
}: {
  width: number;
  cover?: string | null;
  fallbackIcon: IconName;
  title: string;
  subtitle: string;
  colorIdentity?: string[];
  onPress: () => void;
}) {
  return (
    <Pressable
      onPress={onPress}
      accessibilityRole="button"
      style={({ pressed }) => [{ width }, styles.tile, pressed && styles.pressed]}
    >
      {/* Explicit width alongside aspectRatio avoids Android's 8dp art-shortfall bug (see deck-tile.tsx). */}
      <View style={[styles.art, { width }]}>
        {cover ? (
          <Image source={{ uri: cover }} style={StyleSheet.absoluteFill} contentFit="cover" transition={150} />
        ) : (
          <Icon name={fallbackIcon} size={32} tintColor={colors.lavender} />
        )}
        {colorIdentity && colorIdentity.length > 0 ? (
          <View style={styles.colors}>
            <ManaCost cost={colorIdentity.map((c) => `{${c}}`).join('')} size={16} />
          </View>
        ) : null}
      </View>
      <Text style={styles.tileName} numberOfLines={1}>
        {title}
      </Text>
      <Text style={type.caption} numberOfLines={1}>
        {subtitle}
      </Text>
    </Pressable>
  );
}

const styles = StyleSheet.create({
  content: { paddingHorizontal: SIDE, paddingTop: 8 },
  note: { color: colors.textMuted, marginBottom: 16 },
  heading: {
    fontFamily: fonts.heading,
    fontSize: 16,
    fontWeight: '600',
    color: colors.textMuted,
    marginBottom: 12,
  },
  grid: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    columnGap: GAP,
    rowGap: 18,
  },
  divider: {
    height: 1,
    backgroundColor: colors.glassBorder,
    marginVertical: 22,
  },
  tile: { gap: 2 },
  pressed: { opacity: 0.8, transform: [{ scale: 0.98 }] },
  art: {
    aspectRatio: ART,
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: radius.md,
    backgroundColor: 'rgba(121, 17, 203, 0.18)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.08)',
    overflow: 'hidden',
    marginBottom: 6,
  },
  createArt: {
    backgroundColor: 'rgba(121, 17, 203, 0.08)',
    borderWidth: 1.5,
    borderStyle: 'dashed',
    borderColor: 'rgba(176, 89, 255, 0.48)',
  },
  plusCircle: {
    width: 48,
    height: 48,
    borderRadius: radius.pill,
    backgroundColor: 'rgba(176, 89, 255, 0.16)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  createLabel: {
    color: colors.lavender,
  },
  tileName: {
    fontFamily: fonts.body,
    fontSize: 15,
    fontWeight: '600',
    color: colors.text,
  },
  colors: {
    position: 'absolute',
    right: 6,
    bottom: 6,
    paddingHorizontal: 6,
    paddingVertical: 4,
    borderRadius: radius.pill,
    backgroundColor: colors.glass,
  },
  wishlistCard: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 12,
    padding: 12,
    borderRadius: radius.md,
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  wishlistIcon: {
    width: 42,
    height: 42,
    borderRadius: radius.sm,
    backgroundColor: 'rgba(176, 89, 255, 0.14)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  wishlistText: { flex: 1, gap: 2 },
});
