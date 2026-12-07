import { Pressable, StyleSheet, Text, View } from 'react-native';

import { copyPrice, copyProfit, type CardGroup } from '@/api/binders';
import { finishLabel } from '@/components/card-sheet';
import { CardImage, CardName, formatPrice, SetSymbol } from '@/components/card-visuals';
import { Icon } from '@/components/icon';
import { signedPrice } from '@/components/price-mover';
import { CONDITIONS, LANGUAGES } from '@/preferences';
import { colors, fonts, radius } from '@/theme';

/** One kind of card in a binder (Lightning Bolt ×4), on the owner's binder screen and a public binder. */
export function GroupRow({
  group,
  count = group.copies.length,
  currency,
  selected = null,
  onPress,
  onLongPress,
}: {
  group: CardGroup;
  /** A public binder's copies come counted, not one by one. */
  count?: number;
  currency: 'usd' | 'eur';
  selected?: boolean | null; // null: not selecting
  onPress: () => void;
  onLongPress?: () => void;
}) {
  const copy = group.copies[0];
  const price = copyPrice(copy.card.prices, copy.finish, currency);
  const unitProfit = copyProfit(copy, currency);
  const totalProfit = unitProfit === null ? null : unitProfit * count;
  return (
    <Pressable
      onPress={onPress}
      onLongPress={onLongPress}
      accessibilityRole={selected === null ? 'button' : 'checkbox'}
      accessibilityState={selected === null ? undefined : { checked: selected }}
      accessibilityLabel={count > 1 ? `${copy.card.name}, ${count} copies` : undefined}
      style={({ pressed }) => [styles.card, selected && styles.cardSelected, pressed && { opacity: 0.85 }]}
    >
      {selected !== null ? (
        <Icon
          name={
            selected
              ? 'check_circle'
              : 'radio_button_unchecked'
          }
          size={22}
          tintColor={selected ? colors.violet : colors.textDim}
        />
      ) : null}
      <View style={styles.thumb}>
        <CardImage uri={copy.card.smallImage ?? copy.card.image} name="" />
      </View>
      <View style={styles.flex}>
        <CardName name={copy.card.name} count={count} />
        <SetSymbol setCode={copy.card.setCode} rarity={copy.card.rarity} size={14} withCode detail={describe(copy)} />
      </View>
      <View style={styles.priceCol}>
        <Text style={styles.price}>{formatPrice(price === null ? null : price * count, currency)}</Text>
        {totalProfit !== null && Math.abs(totalProfit) >= 0.005 ? (
          <Text style={[styles.profit, { color: totalProfit >= 0 ? colors.success : colors.danger }]}>
            {signedPrice(totalProfit, currency)}
          </Text>
        ) : null}
      </View>
    </Pressable>
  );
}

/** "Lightly Played · Foil · German": only what differs from a plain English near-mint card. */
function describe(copy: CardGroup['copies'][number]) {
  return [
    copy.condition === 'NM' ? null : CONDITIONS.find((c) => c.value === copy.condition)?.label,
    copy.finish === 'nonfoil' ? null : finishLabel(copy.finish),
    copy.language === 'en' ? null : LANGUAGES.find((l) => l.value === copy.language)?.label,
  ]
    .filter(Boolean)
    .join(' · ');
}

const styles = StyleSheet.create({
  card: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 12,
    padding: 8,
    borderRadius: radius.md,
    borderWidth: 1,
    borderColor: 'transparent',
  },
  cardSelected: { borderColor: colors.violet, backgroundColor: 'rgba(176, 89, 255, 0.10)' },
  thumb: { width: 44 },
  flex: { flex: 1 },
  priceCol: { alignItems: 'flex-end', gap: 2 },
  price: { fontFamily: fonts.body, fontSize: 14, fontWeight: '600', color: colors.text, fontVariant: ['tabular-nums'] },
  profit: { fontFamily: fonts.body, fontSize: 12, fontWeight: '600', fontVariant: ['tabular-nums'] },
});
