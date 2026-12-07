import { useState } from 'react';
import { Pressable, StyleSheet, Text, View, type StyleProp, type ViewStyle } from 'react-native';
import { Image } from 'expo-image';

import { useSetIcon, type CardSummary } from '@/api/cards';
import { Icon } from '@/components/icon';
import { usePreferences } from '@/preferences';
import { colors, fonts, gradients, rarityColors, type } from '@/theme';

const CARD_RATIO = 63 / 88; // a Magic card's width / height

/** A card image with the card's own rounded corners, and a soft placeholder while it loads. */
export function CardImage({
  uri,
  name,
  style,
  transition = 150,
  branded = false,
  placeholder,
}: {
  uri: string | null;
  name: string;
  style?: StyleProp<ViewStyle>;
  transition?: number;
  /** Deckino's card under the picture until it loads (a card just scanned), instead of a blank. */
  branded?: boolean;
  /** A smaller picture of the card, shown until `uri` loads. */
  placeholder?: string | null;
}) {
  return (
    <View style={[styles.cardFrame, style]}>
      {branded ? <BrandCard /> : null}
      {uri ? (
        <Image
          source={{ uri }}
          style={StyleSheet.absoluteFill}
          contentFit="cover"
          transition={transition}
          placeholder={placeholder ? { uri: placeholder } : undefined}
          placeholderContentFit="cover"
          recyclingKey={uri}
          accessibilityLabel={name}
          accessible
        />
      ) : (
        <Text style={[type.label, styles.noImage]}>{name}</Text>
      )}
    </View>
  );
}

/** Deckino's own card, as in front of the welcome screen's fan: the brand gradient, a fine frame and the mark. Fills its
 * parent and scales with it. */
export function BrandCard() {
  return (
    <View style={styles.brandCard}>
      <View style={styles.brandFrame}>
        <Image source={require('../../assets/images/brand/icon-white.svg')} style={styles.brandMark} contentFit="contain" />
      </View>
    </View>
  );
}

/** A search result: the full card image (the hero), its name and price. */
export function CardTile({ card, onPress }: { card: CardSummary; onPress: () => void }) {
  const { currency } = usePreferences();
  const price = formatPrice(currency === 'eur' ? card.eur : card.usd, currency);
  return (
    <Pressable
      onPress={onPress}
      accessibilityRole="button"
      accessibilityLabel={`${card.name}, ${card.setName}, ${price}`}
      style={({ pressed }) => [styles.tile, pressed && styles.pressed]}
    >
      <CardImage uri={card.image} name={card.name} />
      <View style={styles.tileText}>
        <Text style={styles.tileName} numberOfLines={1}>
          {card.name}
        </Text>
        <Text style={type.label}>{price}</Text>
      </View>
    </Pressable>
  );
}

export function formatPrice(value: number | null, currency: 'usd' | 'eur'): string {
  if (value === null) return '—';
  // $2,600.00: commas between thousands (by hand: toLocaleString's grouping differs between Hermes builds).
  const [whole, cents] = value.toFixed(2).split('.');
  return `${currency === 'usd' ? '$' : '€'}${whole.replace(/\B(?=(\d{3})+$)/g, ',')}.${cents}`;
}

/**
 * A list row's card name, with ×2 beside it when there are copies, plus Banned / Game Changer icons when applicable.
 */
export function CardName({
  name,
  count = 1,
  banned = false,
  gameChanger = false,
}: {
  name: string;
  count?: number;
  banned?: boolean;
  gameChanger?: boolean;
}) {
  return (
    <View style={styles.nameLine}>
      <Text style={[type.body, styles.nameText]} numberOfLines={1}>
        {name}
      </Text>
      {count > 1 ? <Text style={styles.count}>×{count}</Text> : null}
      {banned ? (
        <View accessible accessibilityLabel="Banned">
          <Icon name="block" size={15} tintColor={colors.danger} />
        </View>
      ) : null}
      {gameChanger ? (
        <View accessible accessibilityLabel="Commander Game Changer">
          <Icon name="diamond" size={15} tintColor={colors.warning} />
        </View>
      ) : null}
    </View>
  );
}

const symbolUrl = (symbol: string) => `https://svgs.scryfall.io/card-symbols/${symbol.replace(/\//g, '')}.svg`;

/** A mana cost ("{2}{R}{R}") as Scryfall's symbols. */
export function ManaCost({ cost, size = 18 }: { cost: string | null; size?: number }) {
  if (!cost) return null;
  const symbols = cost.match(/\{[^}]+\}/g) ?? [];
  return (
    <View style={styles.symbols} accessibilityLabel={cost} accessible>
      {symbols.map((symbol, index) => (
        <Image
          key={`${symbol}-${index}`}
          source={{ uri: symbolUrl(symbol.slice(1, -1)) }}
          style={{ width: size, height: size }}
        />
      ))}
    </View>
  );
}

/** Rules text with its symbols ({T}, {R}…) drawn inline. */
export function RulesText({ text, style }: { text: string; style?: object }) {
  const size = 15;
  return (
    <Text style={[type.body, style]}>
      {text.split(/(\{[^}]+\})/).map((part, index) =>
        /^\{[^}]+\}$/.test(part) ? (
          <Image
            key={index}
            source={{ uri: symbolUrl(part.slice(1, -1)) }}
            style={{ width: size, height: size }}
            accessibilityLabel={part}
          />
        ) : (
          part
        ),
      )}
    </Text>
  );
}

/**
 * The set's symbol in its rarity colour; the set code when Scryfall has no symbol for it. `withCode` follows the
 * symbol with the code (and `detail`): "⚡ M10 · Near Mint", or "M10 · Near Mint" without a symbol, never the code twice.
 */
export function SetSymbol({
  setCode,
  rarity,
  size = 22,
  withCode,
  detail,
}: {
  setCode: string;
  rarity: string;
  size?: number;
  withCode?: boolean;
  detail?: string;
}) {
  // Until the set list arrives (or for a set it doesn't know), guess the file from the code.
  const uri = `https://svgs.scryfall.io/sets/${useSetIcon(setCode) ?? setCode}.svg`;
  // Per file: the card page shows another printing in the same SetSymbol, and the guess may fail before the icon arrives.
  const [failedUri, setFailedUri] = useState<string | null>(null);
  const failed = failedUri === uri;
  const color = rarityColors[rarity] ?? colors.textMuted;
  const code = setCode.toUpperCase();
  const text = withCode ? [code, detail].filter(Boolean).join(' · ') : null;
  if (failed) {
    return text ? (
      <Text style={[type.label, styles.shrink]} numberOfLines={1}>
        <Text style={{ color }}>{code}</Text>
        {text.slice(code.length)}
      </Text>
    ) : (
      <Text style={[styles.setCode, { color }]}>{code}</Text>
    );
  }
  const symbol = (
    <Image
      source={{ uri }}
      style={{ width: size, height: size }}
      contentFit="contain"
      tintColor={color}
      onError={() => setFailedUri(uri)}
      accessibilityLabel={`${code}, ${rarity}`}
      accessible
    />
  );
  if (!text) return symbol;
  return (
    <View style={styles.labelled}>
      {symbol}
      <Text style={[type.label, styles.shrink]} numberOfLines={1}>
        {text}
      </Text>
    </View>
  );
}

const styles = StyleSheet.create({
  nameLine: { flexDirection: 'row', alignItems: 'center', gap: 8 },
  nameText: { flexShrink: 1, fontWeight: '500' },
  count: { fontFamily: fonts.body, fontSize: 15, fontWeight: '600', color: colors.lavender },
  cardFrame: {
    width: '100%',
    aspectRatio: CARD_RATIO,
    borderRadius: '5%', // a Magic card's own corner (1/8" on 63 mm), so small thumbnails aren't cut into
    overflow: 'hidden',
    backgroundColor: colors.surface,
    alignItems: 'center',
    justifyContent: 'center',
  },
  noImage: { textAlign: 'center', padding: 8 },
  brandCard: { ...StyleSheet.absoluteFill, padding: '5%', experimental_backgroundImage: gradients.brandDiagonal },
  brandFrame: {
    flex: 1,
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: '4%',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.45)',
  },
  brandMark: { width: '52%', aspectRatio: 1 },
  tile: { flex: 1, gap: 6 },
  tileText: { gap: 1, paddingHorizontal: 2 },
  tileName: { fontFamily: fonts.body, color: colors.text, fontSize: 14, fontWeight: '500' },
  pressed: { opacity: 0.85, transform: [{ scale: 0.98 }] },
  symbols: { flexDirection: 'row', gap: 2, alignItems: 'center' },
  setCode: { fontFamily: fonts.body, fontSize: 12, fontWeight: '600' },
  labelled: { flexDirection: 'row', alignItems: 'center', gap: 6, flexShrink: 1 },
  shrink: { flexShrink: 1 },
});
