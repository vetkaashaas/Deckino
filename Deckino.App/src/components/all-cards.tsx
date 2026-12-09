import { useEffect, useMemo, useState } from 'react';
import { ActivityIndicator, FlatList, Keyboard, Pressable, ScrollView, StyleSheet, Text, View } from 'react-native';
import { useRouter } from 'expo-router';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import {
  cardCount,
  copyPrice,
  moveCollectionCards,
  useBinders,
  useCollectionCards,
  type CollectionCardCopy,
  type CollectionCardGroup,
} from '@/api/binders';
import { addCardsToDeck, formatLabel, useDecks } from '@/api/decks';
import { CardImage, formatPrice } from '@/components/card-visuals';
import { Icon } from '@/components/icon';
import { attempt, showToast } from '@/components/toast';
import { Button, Chip, EmptyState, ErrorState, ListRow, SearchBox, Sheet, Skeleton, usePullToRefresh } from '@/components/ui';
import { colors, fonts, radius, type } from '@/theme';

type SortChoice = 'name:asc' | 'price:desc' | 'added:desc';

const SORTS: { value: SortChoice; label: string }[] = [
  { value: 'name:asc', label: 'Name' },
  { value: 'price:desc', label: 'Value' },
  { value: 'added:desc', label: 'Recent' },
];

const FINISH_LABELS: Record<string, string> = {
  nonfoil: 'Non-foil',
  foil: 'Foil',
  etched: 'Etched',
};

function groupPhysicalCopies(copies: CollectionCardCopy[]) {
  const map = new Map<string, CollectionCardCopy[]>();
  for (const copy of copies) {
    const key = [
      copy.binderId,
      copy.scryfallId,
      copy.finish,
      copy.condition,
      copy.language,
      copy.notes ?? '',
      copy.purchasePrice ?? '',
      copy.purchaseCurrency ?? '',
    ].join('|');
    map.set(key, [...(map.get(key) ?? []), copy]);
  }
  return [...map.values()];
}

export function AllCardsList({ currency }: { currency: 'usd' | 'eur' }) {
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const [searchText, setSearchText] = useState('');
  const [q, setQ] = useState('');
  const [sortChoice, setSortChoice] = useState<SortChoice>('name:asc');
  const [sortOpen, setSortOpen] = useState(false);

  const [selecting, setSelecting] = useState(false);
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const [inspecting, setInspecting] = useState<CollectionCardGroup | null>(null);
  const [picker, setPicker] = useState<{
    kind: 'deck' | 'binder';
    groups: CollectionCardGroup[];
    clearSelection: boolean;
  } | null>(null);

  useEffect(() => {
    const wait = setTimeout(() => setQ(searchText.trim()), 250);
    return () => clearTimeout(wait);
  }, [searchText]);

  const [sort, dir] = sortChoice.split(':') as ['name' | 'price' | 'added', 'asc' | 'desc'];
  const query = useCollectionCards({ currency, q, sort, dir });
  const binders = useBinders(currency).data;
  const decks = useDecks().data;
  const refreshControl = usePullToRefresh(query.refetch);

  const cards = useMemo(() => {
    const seen = new Set<string>();
    return (query.data?.pages.flatMap((p) => p.cards) ?? []).filter((c) => !seen.has(c.oracleId) && !!seen.add(c.oracleId));
  }, [query.data]);

  const selectedGroups = useMemo(() => cards.filter((c) => selected.has(c.oracleId)), [cards, selected]);
  const selectedCopies = useMemo(() => selectedGroups.flatMap((g) => g.copies), [selectedGroups]);

  const toggle = (oracleId: string) =>
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(oracleId)) next.delete(oracleId);
      else next.add(oracleId);
      return next;
    });

  const stopSelecting = () => {
    setSelecting(false);
    setSelected(new Set());
  };

  async function addGroupsToDeck(groups: CollectionCardGroup[], clearSelection: boolean, deckId: string, deckName: string) {
    const entries = groups.map((g) => ({
      scryfallId: g.copies[0].scryfallId,
      finish: g.copies[0].finish,
      quantity: 1,
    }));
    setPicker(null);
    if (!(await attempt(() => addCardsToDeck(deckId, entries)))) return;
    if (clearSelection) stopSelecting();
    showToast({
      message: `Added ${cardCount(entries.length)} to ${deckName}`,
      onPress: () => router.push(`/deck/${deckId}`),
    });
  }

  async function moveGroupsToBinder(groups: CollectionCardGroup[], clearSelection: boolean, toBinderId: string, binderName: string) {
    const ids = groups.flatMap((g) => g.copies.map((c) => c.id));
    setPicker(null);
    let moved = 0;
    if (!(await attempt(async () => void (moved = (await moveCollectionCards(ids, toBinderId)).moved)))) return;
    if (clearSelection) stopSelecting();
    showToast({
      message: moved === 0 ? `Already in ${binderName}` : `Moved ${cardCount(moved)} to ${binderName}`,
      onPress: () => router.push(`/binder/${toBinderId}`),
    });
  }

  const sortLabel = SORTS.find((s) => s.value === sortChoice)?.label ?? 'Name';
  const totals = query.data?.pages[0];

  return (
    <View style={styles.root}>
      <View style={styles.toolbar}>
        <SearchBox
          value={searchText}
          onChangeText={setSearchText}
          onSubmit={() => setQ(searchText.trim())}
          placeholder="Search all your cards"
          label="Search all cards"
        />
        <View style={styles.toolbarRow}>
          <Chip
            label={
              <>
                <Icon name="sort" size={16} tintColor={sortChoice !== 'name:asc' ? colors.text : colors.textMuted} />
                <Text style={[styles.chipText, sortChoice !== 'name:asc' && styles.chipTextSelected]}>{sortLabel}</Text>
              </>
            }
            selected={sortChoice !== 'name:asc'}
            onPress={() => {
              Keyboard.dismiss();
              setSortOpen(true);
            }}
          />
          {totals && totals.totalCards > 0 ? (
            <Text style={[type.caption, styles.summary]} numberOfLines={1}>
              {cardCount(totals.totalCards)} · {totals.totalUnique} unique
            </Text>
          ) : (
            <View style={styles.flex} />
          )}
          {cards.length > 0 ? (
            <Pressable
              onPress={() => (selecting ? stopSelecting() : setSelecting(true))}
              accessibilityRole="button"
              hitSlop={8}
              style={({ pressed }) => [pressed && { opacity: 0.7 }]}
            >
              <Text style={styles.selectLink}>{selecting ? 'Done' : 'Select'}</Text>
            </Pressable>
          ) : null}
        </View>
      </View>

      {query.isPending && cards.length === 0 ? (
        <View style={styles.loading}>
          <Skeleton style={{ height: 60 }} />
          <Skeleton style={{ height: 60 }} />
          <Skeleton style={{ height: 60 }} />
        </View>
      ) : query.isError && cards.length === 0 ? (
        <ErrorState message={query.error.message} onRetry={() => void query.refetch()} />
      ) : (
        <FlatList
          data={cards}
          keyExtractor={(item) => item.oracleId}
          contentContainerStyle={[
            styles.list,
            selecting && selectedGroups.length > 0 && { paddingBottom: 210 + insets.bottom },
          ]}
          keyboardDismissMode="on-drag"
          keyboardShouldPersistTaps="handled"
          refreshControl={refreshControl}
          onEndReachedThreshold={0.6}
          onEndReached={() => {
            if (query.hasNextPage && !query.isFetchingNextPage) void query.fetchNextPage();
          }}
          ListEmptyComponent={
            <EmptyState
              icon={q ? 'search_off' : 'collections_bookmark'}
              title={q ? 'No matching cards' : 'No cards yet'}
              body={q ? 'Try another card or set name.' : 'Cards in any of your binders show up here together.'}
            />
          }
          ListFooterComponent={
            query.isFetchingNextPage ? (
              <ActivityIndicator color={colors.lavender} style={styles.more} />
            ) : query.isFetchNextPageError ? (
              <Button
                label="Couldn't load more. Try again"
                variant="secondary"
                onPress={() => void query.fetchNextPage()}
                style={styles.more}
              />
            ) : null
          }
          renderItem={({ item }) => {
            const isSelected = selected.has(item.oracleId);
            const binderSummary = item.binders
              .map((b) => (item.binders.length > 1 ? `${b.binderName} (${b.count})` : b.binderName))
              .join(' · ');
            return (
              <Pressable
                onPress={() => {
                  Keyboard.dismiss();
                  if (selecting) toggle(item.oracleId);
                  else setInspecting(item);
                }}
                onLongPress={() => {
                  if (!selecting) setSelecting(true);
                  toggle(item.oracleId);
                }}
                accessibilityRole="button"
                accessibilityState={selecting ? { selected: isSelected } : undefined}
                style={({ pressed }) => [styles.row, isSelected && styles.rowSelected, pressed && { opacity: 0.8 }]}
              >
                {selecting ? (
                  <View style={[styles.checkbox, isSelected && styles.checkboxSelected]}>
                    {isSelected ? <Icon name="check" size={14} tintColor={colors.text} weight="bold" /> : null}
                  </View>
                ) : null}
                <CardImage uri={item.card.smallImage ?? item.card.image} name={item.name} style={styles.thumb} />
                <View style={styles.rowBody}>
                  <View style={styles.nameLine}>
                    <Text style={styles.name} numberOfLines={1}>
                      {item.name}
                    </Text>
                    <View style={styles.countPill}>
                      <Text style={styles.countText}>×{item.count}</Text>
                    </View>
                  </View>
                  <Text style={type.caption} numberOfLines={1}>
                    {binderSummary}
                  </Text>
                </View>
                <Text style={styles.price}>{formatPrice(item.totalValue, currency)}</Text>
              </Pressable>
            );
          }}
        />
      )}

      {selecting && selectedGroups.length > 0 ? (
        <View style={[styles.actionBar, { bottom: insets.bottom + 94 }]}>
          <Text style={styles.actionTitle}>
            {selectedGroups.length} selected ({selectedCopies.length} {selectedCopies.length === 1 ? 'copy' : 'copies'})
          </Text>
          <View style={styles.actionButtons}>
            <Button
              label="Move"
              variant="secondary"
              icon="drive_file_move"
              onPress={() => setPicker({ kind: 'binder', groups: selectedGroups, clearSelection: true })}
              style={styles.flex}
            />
            <Button
              label="Add to deck"
              icon="style"
              onPress={() => setPicker({ kind: 'deck', groups: selectedGroups, clearSelection: true })}
              style={styles.flex}
            />
          </View>
        </View>
      ) : null}

      <Sheet visible={sortOpen} title="Sort by" onClose={() => setSortOpen(false)}>
        <View style={styles.chips}>
          {SORTS.map((s) => (
            <Chip
              key={s.value}
              label={s.label}
              selected={sortChoice === s.value}
              onPress={() => {
                setSortChoice(s.value);
                setSortOpen(false);
              }}
            />
          ))}
        </View>
      </Sheet>

      <Sheet
        visible={inspecting !== null}
        title={inspecting ? `${inspecting.name} (×${inspecting.count})` : ''}
        onClose={() => setInspecting(null)}
      >
        {inspecting ? (
          <View style={styles.sheetBody}>
            <ScrollView style={styles.copyScroll} showsVerticalScrollIndicator={false}>
              {groupPhysicalCopies(inspecting.copies).map((copies) => {
                const first = copies[0];
                const unit = copyPrice(first.card.prices, first.finish, currency);
                const detail = [
                  `${first.card.setCode.toUpperCase()} #${first.card.collectorNumber}`,
                  FINISH_LABELS[first.finish] ?? first.finish,
                  first.condition,
                  first.purchasePrice != null ? `Paid ${formatPrice(first.purchasePrice, first.purchaseCurrency ?? 'usd')}` : null,
                ]
                  .filter(Boolean)
                  .join(' · ');
                return (
                  <ListRow
                    key={first.id}
                    leading={<CardImage uri={first.card.smallImage ?? first.card.image} name={first.card.name} style={styles.thumb} />}
                    title={`×${copies.length} · ${first.binderName}`}
                    detail={detail}
                    trailing={
                      <Text style={type.label}>{unit !== null ? formatPrice(unit * copies.length, currency) : '—'}</Text>
                    }
                    onPress={() => {
                      setInspecting(null);
                      router.push(`/binder/${first.binderId}`);
                    }}
                  />
                );
              })}
            </ScrollView>
            <View style={styles.actionButtons}>
              <Button
                label="Move all"
                variant="secondary"
                icon="drive_file_move"
                onPress={() => {
                  const target = inspecting;
                  setInspecting(null);
                  setPicker({ kind: 'binder', groups: [target], clearSelection: false });
                }}
                style={styles.flex}
              />
              <Button
                label="Add to deck"
                icon="style"
                onPress={() => {
                  const target = inspecting;
                  setInspecting(null);
                  setPicker({ kind: 'deck', groups: [target], clearSelection: false });
                }}
                style={styles.flex}
              />
            </View>
          </View>
        ) : null}
      </Sheet>

      <Sheet visible={picker?.kind === 'deck'} title="Add to deck" onClose={() => setPicker(null)}>
        {decks && decks.length > 0 && picker ? (
          <View style={styles.sheetBody}>
            <Text style={type.caption}>
              Adds 1 copy of each selected card to the main deck. Your binders stay untouched.
            </Text>
            <ScrollView style={styles.copyScroll}>
              {decks.map((deck) => (
                <ListRow
                  key={deck.id}
                  title={deck.name}
                  detail={`${formatLabel(deck.format)} · ${cardCount(deck.cardCount)}`}
                  onPress={() => void addGroupsToDeck(picker.groups, picker.clearSelection, deck.id, deck.name)}
                />
              ))}
            </ScrollView>
          </View>
        ) : (
          <Text style={[type.body, { color: colors.textMuted }]}>Create a deck on the Decks tab first.</Text>
        )}
      </Sheet>

      <Sheet visible={picker?.kind === 'binder'} title="Move to binder" onClose={() => setPicker(null)}>
        {binders && binders.length > 0 && picker ? (
          <ScrollView style={styles.copyScroll}>
            {binders.map((binder) => (
              <ListRow
                key={binder.id}
                title={binder.name}
                detail={binder.cardCount > 0 ? cardCount(binder.cardCount) : 'Empty'}
                onPress={() => void moveGroupsToBinder(picker.groups, picker.clearSelection, binder.id, binder.name)}
              />
            ))}
          </ScrollView>
        ) : null}
      </Sheet>
    </View>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1 },
  toolbar: { paddingHorizontal: 20, paddingTop: 12, gap: 10 },
  toolbarRow: { flexDirection: 'row', alignItems: 'center', gap: 10 },
  chipText: { fontFamily: fonts.body, fontSize: 13, color: colors.textMuted },
  chipTextSelected: { color: colors.text, fontWeight: '600' },
  summary: { flex: 1 },
  flex: { flex: 1 },
  selectLink: { fontFamily: fonts.body, fontSize: 14, fontWeight: '600', color: colors.lavender },
  loading: { padding: 20, gap: 10 },
  list: { paddingHorizontal: 20, paddingTop: 10, paddingBottom: 140, gap: 8 },
  more: { marginVertical: 16 },
  row: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 12,
    padding: 10,
    borderRadius: radius.md,
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  rowSelected: {
    borderColor: colors.violet,
    backgroundColor: 'rgba(121, 17, 203, 0.16)',
  },
  checkbox: {
    width: 22,
    height: 22,
    borderRadius: 6,
    borderWidth: 1.5,
    borderColor: colors.textDim,
    alignItems: 'center',
    justifyContent: 'center',
  },
  checkboxSelected: {
    backgroundColor: colors.purple,
    borderColor: colors.violet,
  },
  thumb: { width: 38, borderRadius: 4 },
  rowBody: { flex: 1, gap: 3 },
  nameLine: { flexDirection: 'row', alignItems: 'center', gap: 6 },
  name: { flexShrink: 1, fontFamily: fonts.body, fontSize: 15, fontWeight: '600', color: colors.text },
  countPill: {
    paddingHorizontal: 7,
    paddingVertical: 1,
    borderRadius: radius.pill,
    backgroundColor: 'rgba(176, 89, 255, 0.18)',
  },
  countText: { fontFamily: fonts.body, fontSize: 12, fontWeight: '600', color: colors.lavender },
  price: { fontFamily: fonts.body, fontSize: 14, fontWeight: '600', color: colors.text },
  actionBar: {
    position: 'absolute',
    left: 16,
    right: 16,
    padding: 12,
    gap: 10,
    borderRadius: radius.lg,
    backgroundColor: 'rgba(20, 11, 28, 0.96)',
    borderWidth: 1,
    borderColor: colors.violet,
    boxShadow: '0 12px 28px rgba(0, 0, 0, 0.6)',
  },
  actionTitle: { fontFamily: fonts.body, fontSize: 13, fontWeight: '600', color: colors.lavender, textAlign: 'center' },
  actionButtons: { flexDirection: 'row', gap: 10 },
  chips: { flexDirection: 'row', flexWrap: 'wrap', gap: 8 },
  sheetBody: { gap: 14 },
  copyScroll: { maxHeight: 320 },
});
