import { useState } from 'react';
import { FlatList, Pressable, ScrollView, StyleSheet, Text, TextInput, View } from 'react-native';
import { Stack, useLocalSearchParams, useRouter } from 'expo-router';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import {
  BINDER_SORTS,
  binderProfitSummary,
  cardCount,
  copyPrice,
  groupCopies,
  removeCards,
  restoreCards,
  sortGroups,
  useBinder,
  type BinderDetail,
  type BinderSort,
  type CardGroup,
} from '@/api/binders';
import { formatPrice } from '@/components/card-visuals';
import { GroupRow } from '@/components/copy-row';
import { Icon } from '@/components/icon';
import { signedPrice } from '@/components/price-mover';
import { attempt, showToast } from '@/components/toast';
import { Backdrop, LATER_TITLE, Button, EmptyState, ErrorState, Skeleton, usePullToRefresh } from '@/components/ui';
import { setPreferences, usePreferences } from '@/preferences';
import { colors, fonts, radius, type } from '@/theme';

// A binder: one row per kind of card (Lightning Bolt ×4), and its cards added by Scan or by name (AppPlan, Phase A4).
export default function BinderScreen() {
  const { id } = useLocalSearchParams<{ id: string }>();
  const router = useRouter();
  const binder = useBinder(id);
  return (
    <View style={styles.screen}>
      <Backdrop />
      <Stack.Screen
        options={{
          title: binder.data?.name ?? LATER_TITLE,
          headerRight: () => (
            <Pressable
              onPress={() => router.push(`/binder/${id}/settings`)}
              accessibilityRole="button"
              accessibilityLabel="Binder settings"
              hitSlop={12}
            >
              <Icon name="settings" size={22} tintColor={colors.text} />
            </Pressable>
          ),
        }}
      />
      {binder.isPending ? (
        <View style={styles.list}>
          <Skeleton style={{ height: 20, width: '50%' }} />
          <Skeleton style={{ height: 64 }} />
          <Skeleton style={{ height: 64 }} />
        </View>
      ) : binder.isError && !binder.data ? (
        <ErrorState message={binder.error.message} onRetry={() => void binder.refetch()} />
      ) : (
        <Cards binder={binder.data} refetch={binder.refetch} />
      )}
    </View>
  );
}

function Cards({ binder, refetch }: { binder: BinderDetail; refetch: () => Promise<unknown> }) {
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const { currency } = usePreferences();
  const [search, setSearch] = useState('');
  const [sort, setSort] = useState<BinderSort>('name');
  const [descending, setDescending] = useState(false);
  const [selected, setSelected] = useState<Set<string> | null>(null); // null: not selecting
  const refreshControl = usePullToRefresh(refetch);

  const groups = sortGroups(groupCopies(binder.cards), sort, descending, currency);
  const shown = search.trim()
    ? groups.filter((g) => g.copies[0].card.name.toLowerCase().includes(search.trim().toLowerCase()))
    : groups;
  const pickSort = (next: BinderSort) => {
    if (next === sort) {
      setDescending((d) => !d);
    } else {
      setSort(next);
      setDescending(BINDER_SORTS.find((s) => s.value === next)!.startDescending);
    }
  };
  const value = binder.cards.reduce((sum, c) => sum + (copyPrice(c.card.prices, c.finish, currency) ?? 0), 0);
  const pnl = binderProfitSummary(binder.cards, currency);
  const pnlPercent = pnl.costBasis > 0 ? (pnl.profit / pnl.costBasis) * 100 : null;
  const chosen = groups.filter((g) => selected?.has(g.key)).flatMap((g) => g.copies);
  if (selected?.size && chosen.length === 0) setSelected(null); // they were moved away: nothing left to act on

  const open = (group: CardGroup) =>
    router.push({ pathname: '/binder/[id]/card', params: { id: binder.id, ids: group.copies.map((c) => c.id).join(',') } });
  const toggle = (group: CardGroup) =>
    setSelected((current) => {
      const next = new Set(current);
      if (!next.delete(group.key)) next.add(group.key);
      return next;
    });

  async function removeChosen() {
    const copies = chosen;
    if (await attempt(() => removeCards(binder.id, copies.map((c) => c.id)))) {
      setSelected(null);
      showToast({ message: `Removed ${cardCount(copies.length)}`, undo: () => void attempt(() => restoreCards(binder.id, copies)) });
    }
  }

  return (
    <>
      <FlatList
        data={shown}
        keyExtractor={(g) => g.key}
        contentContainerStyle={[styles.list, { paddingBottom: 120 + insets.bottom }]}
        keyboardShouldPersistTaps="handled"
        refreshControl={refreshControl}
        ListHeaderComponent={
          <View style={styles.header}>
            <View style={styles.summaryRow}>
              <Text style={type.label}>
                {cardCount(binder.cards.length)} · {formatPrice(value, currency)}
              </Text>
              {pnl.tracked > 0 ? (
                <Text style={[styles.pnl, { color: pnl.profit >= 0 ? colors.success : colors.danger }]}>
                  {signedPrice(pnl.profit, currency)}
                  {pnlPercent !== null ? ` (${pnlPercent >= 0 ? '+' : ''}${pnlPercent.toFixed(1)}%)` : ''} · {pnl.tracked} tracked
                </Text>
              ) : null}
            </View>
            {binder.cards.length > 0 ? (
              <View style={styles.tools}>
                <View style={styles.searchBox}>
                  <Icon name="search" size={18} tintColor={colors.textDim} />
                  <TextInput
                    value={search}
                    onChangeText={setSearch}
                    placeholder="Find a card"
                    placeholderTextColor={colors.textDim}
                    selectionColor={colors.lavender}
                    accessibilityLabel="Find a card in this binder"
                    style={styles.searchInput}
                  />
                </View>
                <Pressable
                  onPress={() => setSelected(selected ? null : new Set())}
                  accessibilityRole="button"
                  hitSlop={8}
                  style={({ pressed }) => [styles.select, pressed && { opacity: 0.7 }]}
                >
                  <Text style={styles.selectLabel}>{selected ? 'Done' : 'Select'}</Text>
                </Pressable>
              </View>
            ) : null}
            {groups.length > 1 ? (
              <ScrollView horizontal showsHorizontalScrollIndicator={false} contentContainerStyle={styles.sortRow}>
                {BINDER_SORTS.map((option) => {
                  const active = sort === option.value;
                  return (
                    <Pressable
                      key={option.value}
                      onPress={() => pickSort(option.value)}
                      accessibilityRole="button"
                      accessibilityState={{ selected: active }}
                      style={({ pressed }) => [styles.sortChip, active && styles.sortChipActive, pressed && { opacity: 0.8 }]}
                    >
                      <Text style={[styles.sortLabel, active && styles.sortLabelActive]}>{option.label}</Text>
                      {active ? (
                        <Icon
                          name={descending ? 'arrow_downward' : 'arrow_upward'}
                          size={14}
                          tintColor={colors.text}
                        />
                      ) : null}
                    </Pressable>
                  );
                })}
              </ScrollView>
            ) : null}
          </View>
        }
        ListEmptyComponent={
          binder.cards.length === 0 ? (
            <EmptyState
              icon="web_stories"
              title="Nothing in here yet"
              body="Scan your cards, or find them by name."
            />
          ) : (
            <Text style={[type.body, styles.none]}>No card here matches “{search.trim()}”.</Text>
          )
        }
        renderItem={({ item }) => (
          <GroupRow
            group={item}
            currency={currency}
            selected={selected ? selected.has(item.key) : null}
            onPress={() => (selected ? toggle(item) : open(item))}
            onLongPress={() => {
              setSelected((current) => current ?? new Set());
              toggle(item);
            }}
          />
        )}
      />

      <View style={[styles.bar, { paddingBottom: 12 + insets.bottom }]}>
        {selected ? (
          <View style={styles.row}>
            <Button
              label={chosen.length > 0 ? `Move ${chosen.length}` : 'Move'}
              variant="secondary"
              icon="drive_file_move"
              onPress={() =>
                chosen.length > 0 &&
                router.push({ pathname: '/binder/[id]/move', params: { id: binder.id, ids: chosen.map((c) => c.id).join(',') } })
              }
              style={styles.flex}
            />
            <Button
              label={chosen.length > 0 ? `Remove ${chosen.length}` : 'Remove'}
              variant="remove"
              icon="delete"
              onPress={() => chosen.length > 0 && void removeChosen()}
              style={styles.flex}
            />
          </View>
        ) : (
          <View style={styles.row}>
            <Button
              label="Scan"
              icon="document_scanner"
              onPress={() => {
                setPreferences({ defaultBinderId: binder.id, scanTo: null }); // the scanner's tray saves here
                router.navigate('/scan');
              }}
              style={styles.flex}
            />
            <Button
              label="Add by name"
              variant="secondary"
              icon="keyboard"
              onPress={() => {
                router.push({ pathname: '/binder/[id]/add', params: { id: binder.id } });
              }}
              style={styles.flex}
            />
          </View>
        )}
      </View>
    </>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.background },
  list: { padding: 20, gap: 8 },
  header: { gap: 12, marginBottom: 4 },
  summaryRow: { flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', justifyContent: 'space-between', gap: 6 },
  pnl: { fontFamily: fonts.body, fontSize: 13, fontWeight: '600', fontVariant: ['tabular-nums'] },
  sortRow: { flexDirection: 'row', gap: 8, paddingVertical: 2 },
  sortChip: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 4,
    paddingHorizontal: 12,
    paddingVertical: 6,
    borderRadius: radius.pill,
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  sortChipActive: {
    backgroundColor: colors.violet,
    borderColor: colors.violet,
  },
  sortLabel: { fontFamily: fonts.body, fontSize: 13, fontWeight: '500', color: colors.textMuted },
  sortLabelActive: { color: colors.text, fontWeight: '600' },
  tools: { flexDirection: 'row', alignItems: 'center', gap: 12 },
  searchBox: {
    flex: 1,
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
    minHeight: 44,
    paddingHorizontal: 14,
    borderRadius: radius.pill,
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  searchInput: { flex: 1, fontFamily: fonts.body, fontSize: 15, color: colors.text, paddingVertical: 8 },
  select: { paddingHorizontal: 4, paddingVertical: 10 },
  selectLabel: { fontFamily: fonts.body, fontSize: 15, fontWeight: '600', color: colors.lavender },
  none: { color: colors.textMuted, textAlign: 'center', paddingVertical: 24 },
  flex: { flex: 1 },
  bar: {
    position: 'absolute',
    left: 0,
    right: 0,
    bottom: 0,
    paddingHorizontal: 20,
    paddingTop: 12,
    backgroundColor: 'rgba(11, 6, 16, 0.94)',
    borderTopWidth: 1,
    borderTopColor: colors.glassBorder,
  },
  row: { flexDirection: 'row', gap: 12 },
});
