import { useState } from 'react';
import { Pressable, StyleSheet, Text, View, useWindowDimensions } from 'react-native';
import { Image } from 'expo-image';
import { useLocalSearchParams, useRouter } from 'expo-router';

import { cardCount, copyDeckToBinder, deleteBinder, removeCards, useBinders } from '@/api/binders';
import { useDeck } from '@/api/decks';
import { useDeckComparison } from '@/api/wishlist';
import { ART } from '@/components/deck-tile';
import { Field, FormMessage, FormScreen, useSubmit } from '@/components/form';
import { Icon } from '@/components/icon';
import { attempt, showUndo } from '@/components/toast';
import { Button, Chip, Skeleton } from '@/components/ui';
import { usePreferences } from '@/preferences';
import { colors, fonts, radius, type } from '@/theme';

const SIDE = 20;
const GAP = 12;

// Copies a deck's played cards into a new or existing binder so they count as owned cards in Collection Value.
export default function CopyDeckToBinderScreen() {
  const { id } = useLocalSearchParams<{ id: string }>();
  const router = useRouter();
  const { width } = useWindowDimensions();
  const tileWidth = (width - SIDE * 2 - GAP) / 2;
  const { currency, condition, language } = usePreferences();

  const deck = useDeck(id).data;
  const binders = useBinders(currency).data;
  const comparison = useDeckComparison(deck).data;

  const [mode, setMode] = useState<'new' | 'existing'>('new');
  const [editedName, setEditedName] = useState<string | null>(null);
  const [selectedBinderId, setSelectedBinderId] = useState<string | null>(null);
  const [scope, setScope] = useState<'all' | 'missing'>('all');
  const form = useSubmit();

  const newName = editedName ?? deck?.name ?? '';
  const binderId = selectedBinderId ?? binders?.[0]?.id ?? '';
  const totalCards = comparison ? comparison.owned + comparison.missing : 0;
  const hasOverlap = comparison ? comparison.owned > 0 : false;
  const countToCopy = comparison ? (scope === 'missing' ? comparison.missing : totalCards) : 0;

  async function submit() {
    if (!deck) return;
    let res: Awaited<ReturnType<typeof copyDeckToBinder>> | undefined;
    const ok = await form.submit(async () => {
      res = await copyDeckToBinder(deck.id, {
        ...(mode === 'existing' ? { binderId } : { newBinderName: newName.trim() || deck.name }),
        onlyMissing: scope === 'missing',
        condition,
        language,
      });
    });
    if (!ok || !res) return;
    const copied = res;
    router.back();
    showUndo(`/deck/${id}`, 'Undo copy', {
      message:
        copied.added === 0
          ? 'Every card in this deck is already in your binders'
          : `Copied ${cardCount(copied.added)} to ${copied.binderName}`,
      onPress: copied.added > 0 ? () => router.push(`/binder/${copied.binderId}`) : undefined,
      undo:
        copied.added > 0
          ? () =>
              void attempt(async () => {
                if (copied.createdBinder) await deleteBinder(copied.binderId);
                else await removeCards(copied.binderId, copied.addedCardIds);
              })
          : undefined,
    });
  }

  const canSubmit =
    !form.busy &&
    comparison !== undefined &&
    countToCopy > 0 &&
    (mode === 'new' ? newName.trim().length > 0 : binderId.length > 0);

  return (
    <FormScreen
      actions={
        <Button
          label={form.busy ? 'Copying…' : countToCopy > 0 ? `Copy ${cardCount(countToCopy)}` : 'Copy cards'}
          disabled={!canSubmit}
          onPress={() => void submit()}
        />
      }
    >
      <Text style={[type.body, styles.note]}>
        Decks aren’t counted in your collection value on their own. Copying these cards to a binder adds them as physical cards you own.
      </Text>
      <FormMessage message={form.message} />

      {!deck || !comparison ? (
        <Skeleton style={{ height: 120 }} />
      ) : (
        <>
          {binders && binders.length > 0 ? (
            <View style={styles.chips}>
              <Chip label="New binder" selected={mode === 'new'} onPress={() => setMode('new')} />
              <Chip label="Existing binder" selected={mode === 'existing'} onPress={() => setMode('existing')} />
            </View>
          ) : null}

          {mode === 'new' ? (
            <Field
              label="Binder name"
              value={newName}
              onChangeText={setEditedName}
              error={form.fields.name}
              autoCapitalize="sentences"
              maxLength={100}
            />
          ) : (
            <View style={styles.grid}>
              {binders?.map((binder) => {
                const selected = binder.id === binderId;
                return (
                  <Pressable
                    key={binder.id}
                    onPress={() => setSelectedBinderId(binder.id)}
                    accessibilityRole="button"
                    accessibilityState={{ selected }}
                    style={({ pressed }) => [{ width: tileWidth }, styles.tile, pressed && styles.pressed]}
                  >
                    <View style={[styles.art, { width: tileWidth }, selected && styles.artSelected]}>
                      {binder.cover ? (
                        <Image source={{ uri: binder.cover }} style={StyleSheet.absoluteFill} contentFit="cover" />
                      ) : (
                        <Icon name="collections_bookmark" size={28} tintColor={colors.lavender} />
                      )}
                      {selected ? (
                        <View style={styles.checkBadge}>
                          <Icon name="check" size={14} tintColor={colors.text} weight="bold" />
                        </View>
                      ) : null}
                    </View>
                    <Text style={styles.tileName} numberOfLines={1}>
                      {binder.name}
                    </Text>
                    <Text style={type.caption} numberOfLines={1}>
                      {binder.cardCount > 0 ? cardCount(binder.cardCount) : 'Empty'}
                    </Text>
                  </Pressable>
                );
              })}
            </View>
          )}

          {totalCards === 0 ? (
            <Text style={[type.body, styles.note]}>This deck has no played cards to copy yet.</Text>
          ) : hasOverlap ? (
            <View style={styles.scope}>
              <Text style={type.label}>Which cards to copy</Text>
              <View style={styles.chips}>
                <Chip label={`All cards (${totalCards})`} selected={scope === 'all'} onPress={() => setScope('all')} />
                <Chip label={`Only missing (${comparison.missing})`} selected={scope === 'missing'} onPress={() => setScope('missing')} />
              </View>
              <Text style={type.caption}>
                {scope === 'all'
                  ? `Adds all ${totalCards} cards as new physical copies. ${comparison.owned} of these are already in your binders and will be counted separately.`
                  : `Adds only the ${comparison.missing} cards not yet in any of your binders, so existing copies aren't counted twice.`}
              </Text>
            </View>
          ) : (
            <Text style={type.caption}>
              All {totalCards} cards will be added using your default condition ({condition}) and each card’s deck finish.
            </Text>
          )}
        </>
      )}
    </FormScreen>
  );
}

const styles = StyleSheet.create({
  note: { color: colors.textMuted },
  chips: { flexDirection: 'row', flexWrap: 'wrap', gap: 8 },
  scope: { gap: 8, marginTop: 4 },
  grid: { flexDirection: 'row', flexWrap: 'wrap', columnGap: GAP, rowGap: 14 },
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
    marginBottom: 4,
  },
  artSelected: {
    borderWidth: 2,
    borderColor: colors.violet,
  },
  checkBadge: {
    position: 'absolute',
    top: 8,
    right: 8,
    width: 24,
    height: 24,
    borderRadius: radius.pill,
    backgroundColor: colors.purple,
    borderWidth: 1.5,
    borderColor: colors.violet,
    alignItems: 'center',
    justifyContent: 'center',
  },
  tileName: { fontFamily: fonts.body, fontSize: 15, fontWeight: '600', color: colors.text },
});
