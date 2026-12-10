import { useEffect, useState, type Dispatch, type SetStateAction } from 'react';
import {
  ActivityIndicator,
  FlatList,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
} from 'react-native';
import { Image } from 'expo-image';
import { useRouter } from 'expo-router';
import { Gesture, GestureDetector } from 'react-native-gesture-handler';

import { changeAvatar, useAccount, type AvatarCrop } from '@/api/account';
import { noFilters, useCardSearch, type CardSummary, type Printing } from '@/api/cards';
import { getJson } from '@/api/client';
import { Icon } from '@/components/icon';
import { attempt, showToast } from '@/components/toast';
import { Button, ErrorState, Skeleton, UserAvatar } from '@/components/ui';
import { colors, fonts, radius, type } from '@/theme';

const COLUMNS = 3;
const STAGE_SIZE = 280;
const CIRCLE_SIZE = 220;
const PAD = (STAGE_SIZE - CIRCLE_SIZE) / 2;
const MASK_THICKNESS = 140;
const MIN_ZOOM = 1;
const MAX_ZOOM = 4;

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

function uniqueArtworks(printings: Printing[]): Printing[] {
  const seen = new Set<string>();
  const result: Printing[] = [];
  for (const p of printings) {
    if (!p.artCrop) continue;
    const key = p.illustrationIds[0] ?? p.artCrop;
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(p);
  }
  return result;
}

type CardOption = {
  id: string;
  label: string;
  sublabel?: string;
  artCrop: string;
  card?: CardSummary;
};

type CropTarget = {
  scryfallId: string;
  artCrop: string;
  label: string;
  fromArtworks: boolean;
};

// Choose any MTG card's artwork as the account's profile picture, position & zoom it inside the circle,
// or remove it to revert to the username initial.
export default function AvatarScreen() {
  const router = useRouter();
  const account = useAccount().data;
  const [typed, setTyped] = useState('');
  const [name, setName] = useState('');
  const [selectedCard, setSelectedCard] = useState<CardSummary | null>(null);
  const [artworks, setArtworks] = useState<Printing[] | null | undefined>(undefined);
  const [cropTarget, setCropTarget] = useState<CropTarget | null>(null);
  const [crop, setCrop] = useState<AvatarCrop>({ x: 0.5, y: 0.5, zoom: 1 });
  const [aspect, setAspect] = useState(626 / 457);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    const wait = setTimeout(() => setName(typed.trim()), 300);
    return () => clearTimeout(wait);
  }, [typed]);

  const search = useCardSearch({ ...noFilters, q: name });
  const cards = (search.data?.pages.flatMap((page) => page.cards) ?? []).filter((c) => Boolean(c.artCrop));

  function openCrop(target: CropTarget, initial?: AvatarCrop | null) {
    setCropTarget(target);
    setCrop(initial ? { x: initial.x, y: initial.y, zoom: initial.zoom } : { x: 0.5, y: 0.5, zoom: 1 });
    setAspect(626 / 457);
  }

  async function save(scryfallId: string | null, nextCrop?: AvatarCrop) {
    if (saving) return;
    setSaving(true);
    try {
      if (await attempt(() => changeAvatar(scryfallId, nextCrop))) {
        showToast({ message: scryfallId ? 'Profile picture updated' : 'Profile picture removed' });
        router.back();
      }
    } finally {
      setSaving(false);
    }
  }

  async function pickCard(card: CardSummary) {
    if (saving) return;
    setSelectedCard(card);
    setArtworks(undefined);
    try {
      const printings = await getJson(`/api/cards/${card.id}/printings`);
      const unique = uniqueArtworks(printings);
      if (unique.length <= 1) {
        const chosen = unique[0];
        const id = chosen?.id ?? card.id;
        const artCrop = chosen?.artCrop ?? card.artCrop!;
        openCrop(
          { scryfallId: id, artCrop, label: card.name, fromArtworks: false },
          account?.avatarCardId === id ? account.avatarCrop : null,
        );
      } else {
        setArtworks(unique);
      }
    } catch {
      setArtworks(null);
    }
  }

  if (cropTarget) {
    return (
      <CropEditor
        target={cropTarget}
        crop={crop}
        aspect={aspect}
        saving={saving}
        onAspect={setAspect}
        onChange={setCrop}
        onBack={() => {
          if (cropTarget.fromArtworks) {
            setCropTarget(null);
          } else {
            setCropTarget(null);
            setSelectedCard(null);
            setArtworks(undefined);
          }
        }}
        onSave={() => void save(cropTarget.scryfallId, crop)}
      />
    );
  }

  const options: CardOption[] = selectedCard
    ? (artworks ?? []).map((p) => ({
        id: p.id,
        label: p.setName,
        sublabel: p.releasedAt.slice(0, 4),
        artCrop: p.artCrop!,
      }))
    : cards.map((c) => ({
        id: c.id,
        label: c.name,
        artCrop: c.artCrop!,
        card: c,
      }));

  const rows = chunk(options, COLUMNS);

  return (
    <FlatList
      style={styles.screen}
      data={rows}
      keyExtractor={(row) => row.key}
      contentContainerStyle={styles.content}
      keyboardShouldPersistTaps="handled"
      onEndReached={() => {
        if (!selectedCard && search.hasNextPage && !search.isFetchingNextPage) {
          void search.fetchNextPage();
        }
      }}
      ListHeaderComponent={
        <View style={styles.header}>
          <View style={styles.current}>
            <UserAvatar
              username={account?.username}
              avatarUrl={account?.avatarUrl}
              crop={account?.avatarCrop}
              size={64}
              borderColor={colors.lavender}
            />
            <View style={styles.flex}>
              <Text style={type.heading} numberOfLines={1}>
                {selectedCard ? selectedCard.name : 'Choose card art'}
              </Text>
              <Text style={type.label}>
                {selectedCard ? 'Pick an artwork to frame.' : 'Art from any Magic card.'}
              </Text>
            </View>
            {saving ? <ActivityIndicator color={colors.lavender} /> : null}
          </View>

          {account?.avatarUrl && account.avatarCardId && !selectedCard ? (
            <View style={styles.currentActions}>
              <Button
                variant="secondary"
                icon="crop"
                label="Adjust crop"
                disabled={saving}
                style={styles.flexButton}
                onPress={() =>
                  openCrop(
                    {
                      scryfallId: account.avatarCardId!,
                      artCrop: account.avatarUrl!,
                      label: 'Current picture',
                      fromArtworks: false,
                    },
                    account.avatarCrop,
                  )
                }
              />
              <Button
                variant="remove"
                label="Remove"
                disabled={saving}
                onPress={() => void save(null)}
              />
            </View>
          ) : null}

          {selectedCard ? (
            <Button
              variant="secondary"
              icon="arrow_back"
              label="Back to search"
              disabled={saving}
              onPress={() => {
                setSelectedCard(null);
                setArtworks(undefined);
              }}
            />
          ) : (
            <View style={styles.searchBox}>
              <Icon name="search" size={18} tintColor={colors.textDim} />
              <TextInput
                value={typed}
                onChangeText={setTyped}
                onSubmitEditing={() => setName(typed.trim())}
                placeholder="Search any Magic card"
                placeholderTextColor={colors.textDim}
                selectionColor={colors.lavender}
                accessibilityLabel="Search cards for profile picture"
                autoCorrect={false}
                returnKeyType="search"
                style={styles.input}
              />
              {typed.length > 0 ? (
                <Pressable
                  onPress={() => {
                    setTyped('');
                    setName('');
                  }}
                  accessibilityRole="button"
                  accessibilityLabel="Clear search"
                  hitSlop={8}
                >
                  <Icon name="close" size={18} tintColor={colors.textMuted} />
                </Pressable>
              ) : null}
            </View>
          )}
        </View>
      }
      ListEmptyComponent={
        selectedCard ? (
          artworks === undefined ? (
            <GridSkeleton />
          ) : artworks === null ? (
            <ErrorState
              message="Couldn't load artworks for this card."
              onRetry={() => void pickCard(selectedCard)}
            />
          ) : (
            <Text style={[type.body, styles.none]}>No artwork available for this card.</Text>
          )
        ) : search.isPending ? (
          <GridSkeleton />
        ) : search.isError ? (
          <ErrorState message={search.error.message} onRetry={() => void search.refetch()} />
        ) : (
          <Text style={[type.body, styles.none]}>No card called “{name}”.</Text>
        )
      }
      renderItem={({ item }) => (
        <View style={styles.row}>
          {item.cells.map((option, index) => {
            if (!option) return <View key={index} style={styles.cell} />;
            const isCurrent = account?.avatarCardId === option.id;
            return (
              <Pressable
                key={option.id}
                disabled={saving}
                onPress={() => {
                  if (option.card) {
                    void pickCard(option.card);
                  } else {
                    openCrop(
                      {
                        scryfallId: option.id,
                        artCrop: option.artCrop,
                        label: selectedCard?.name ?? option.label,
                        fromArtworks: true,
                      },
                      isCurrent ? account?.avatarCrop : null,
                    );
                  }
                }}
                accessibilityRole="button"
                accessibilityState={{ selected: isCurrent }}
                accessibilityLabel={option.sublabel ? `${option.label} (${option.sublabel})` : option.label}
                style={({ pressed }) => [styles.cell, styles.option, isCurrent && styles.selected, pressed && styles.pressed]}
              >
                <View style={[styles.circle, isCurrent && styles.circleSelected]}>
                  <Image source={option.artCrop} style={styles.art} contentFit="cover" accessibilityIgnoresInvertColors />
                </View>
                <Text style={styles.name} numberOfLines={2}>
                  {option.label}
                </Text>
                {option.sublabel ? (
                  <Text style={type.caption} numberOfLines={1}>
                    {option.sublabel}
                  </Text>
                ) : null}
              </Pressable>
            );
          })}
        </View>
      )}
    />
  );
}

// Facebook-style circular pan & zoom editor: drag the art with one finger, zoom with the slider or buttons.
function CropEditor({
  target,
  crop,
  aspect,
  saving,
  onAspect,
  onChange,
  onBack,
  onSave,
}: {
  target: CropTarget;
  crop: AvatarCrop;
  aspect: number;
  saving: boolean;
  onAspect: (aspect: number) => void;
  onChange: Dispatch<SetStateAction<AvatarCrop>>;
  onBack: () => void;
  onSave: () => void;
}) {
  const [trackWidth, setTrackWidth] = useState(1);
  const coverW = aspect >= 1 ? CIRCLE_SIZE * aspect : CIRCLE_SIZE;
  const coverH = aspect >= 1 ? CIRCLE_SIZE : CIRCLE_SIZE / aspect;
  const imgW = coverW * crop.zoom;
  const imgH = coverH * crop.zoom;
  const imgLeft = PAD + crop.x * (CIRCLE_SIZE - imgW);
  const imgTop = PAD + crop.y * (CIRCLE_SIZE - imgH);

  const stageGesture = Gesture.Simultaneous(
    Gesture.Pan()
      .runOnJS(true)
      .onChange((e) => {
        onChange((prev) => {
          const spanX = coverW * prev.zoom - CIRCLE_SIZE;
          const spanY = coverH * prev.zoom - CIRCLE_SIZE;
          return {
            ...prev,
            x: spanX > 0.5 ? clamp(prev.x - e.changeX / spanX, 0, 1) : 0.5,
            y: spanY > 0.5 ? clamp(prev.y - e.changeY / spanY, 0, 1) : 0.5,
          };
        });
      }),
    Gesture.Pinch()
      .runOnJS(true)
      .onChange((e) => {
        onChange((prev) => ({
          ...prev,
          zoom: clamp(prev.zoom * e.scaleChange, MIN_ZOOM, MAX_ZOOM),
        }));
      }),
  );

  const zoomGesture = Gesture.Pan()
    .runOnJS(true)
    .minDistance(0)
    .onBegin((e) => {
      const ratio = clamp(e.x / trackWidth, 0, 1);
      const z = Math.round((MIN_ZOOM + ratio * (MAX_ZOOM - MIN_ZOOM)) * 20) / 20;
      onChange((prev) => ({ ...prev, zoom: z }));
    })
    .onChange((e) => {
      const delta = (e.changeX / trackWidth) * (MAX_ZOOM - MIN_ZOOM);
      onChange((prev) => ({ ...prev, zoom: clamp(prev.zoom + delta, MIN_ZOOM, MAX_ZOOM) }));
    });

  const zoomRatio = (crop.zoom - MIN_ZOOM) / (MAX_ZOOM - MIN_ZOOM);
  const isModified = Math.abs(crop.x - 0.5) > 0.005 || Math.abs(crop.y - 0.5) > 0.005 || Math.abs(crop.zoom - 1) > 0.005;

  const stepZoom = (delta: number) =>
    onChange({ ...crop, zoom: clamp(Math.round((crop.zoom + delta) * 10) / 10, MIN_ZOOM, MAX_ZOOM) });

  return (
    <ScrollView style={styles.screen} contentContainerStyle={styles.cropContent}>
      <Text style={[type.heading, styles.center]} numberOfLines={1}>
        {target.label}
      </Text>
      <Text style={[type.label, styles.center]}>Drag or pinch to frame inside the circle.</Text>

      <GestureDetector gesture={stageGesture}>
        <View style={styles.stage} accessibilityLabel="Drag to reposition card art">
          <Image
            source={target.artCrop}
            style={[styles.stageImage, { width: imgW, height: imgH, left: imgLeft, top: imgTop }]}
            contentFit="fill"
            onLoad={(e) => {
              if (e.source.width > 0 && e.source.height > 0) {
                onAspect(e.source.width / e.source.height);
              }
            }}
            accessibilityIgnoresInvertColors
          />
          {/* Outer translucent vignette creating a circular cutout in the center of the stage. */}
          <View style={styles.maskOuter} pointerEvents="none" />
          <View style={styles.maskRing} pointerEvents="none" />
        </View>
      </GestureDetector>

      <View style={styles.zoomRow}>
        <Pressable
          onPress={() => stepZoom(-0.25)}
          accessibilityRole="button"
          accessibilityLabel="Zoom out"
          hitSlop={8}
          style={({ pressed }) => [styles.zoomButton, pressed && styles.pressed]}
        >
          <Icon name="zoom_out" size={20} tintColor={colors.textMuted} />
        </Pressable>

        <GestureDetector gesture={zoomGesture}>
          <View
            style={styles.sliderHit}
            onLayout={(e) => {
              setTrackWidth(Math.max(1, e.nativeEvent.layout.width));
            }}
            accessibilityRole="adjustable"
            accessibilityLabel="Zoom"
            accessibilityValue={{ min: MIN_ZOOM, max: MAX_ZOOM, now: crop.zoom }}
          >
            <View style={styles.sliderTrack}>
              <View style={[styles.sliderFill, { width: `${zoomRatio * 100}%` }]} />
            </View>
            <View style={[styles.sliderThumb, { left: `${zoomRatio * 100}%` }]} />
          </View>
        </GestureDetector>

        <Pressable
          onPress={() => stepZoom(0.25)}
          accessibilityRole="button"
          accessibilityLabel="Zoom in"
          hitSlop={8}
          style={({ pressed }) => [styles.zoomButton, pressed && styles.pressed]}
        >
          <Icon name="zoom_in" size={20} tintColor={colors.textMuted} />
        </Pressable>
      </View>

      <Text style={[type.caption, styles.center]}>{crop.zoom.toFixed(1)}×</Text>

      <View style={styles.cropButtons}>
        <Button label={saving ? 'Saving…' : 'Save picture'} disabled={saving} onPress={onSave} />
        <View style={styles.cropSecondaryRow}>
          <Button
            variant="secondary"
            icon="arrow_back"
            label={target.fromArtworks ? 'Back to artworks' : 'Other card'}
            disabled={saving}
            style={styles.flexButton}
            onPress={onBack}
          />
          {isModified ? (
            <Button
              variant="secondary"
              label="Reset"
              disabled={saving}
              onPress={() => onChange({ x: 0.5, y: 0.5, zoom: 1 })}
            />
          ) : null}
        </View>
      </View>
    </ScrollView>
  );
}

function GridSkeleton() {
  return (
    <View style={styles.skeletonGrid}>
      {[0, 1].map((r) => (
        <View key={r} style={styles.row}>
          {Array.from({ length: COLUMNS }, (_, col) => (
            <View key={col} style={styles.cell}>
              <Skeleton style={styles.skeletonCircle} />
              <Skeleton style={styles.skeletonLabel} />
            </View>
          ))}
        </View>
      ))}
    </View>
  );
}

function chunk(options: CardOption[], size: number): { key: string; cells: (CardOption | null)[] }[] {
  const rows: { key: string; cells: (CardOption | null)[] }[] = [];
  for (let i = 0; i < options.length; i += size) {
    const cells: (CardOption | null)[] = options.slice(i, i + size);
    while (cells.length < size) cells.push(null);
    rows.push({ key: options[i].id, cells });
  }
  return rows;
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.background },
  content: { padding: 16, paddingBottom: 48, gap: 10 },
  header: { gap: 12, marginBottom: 8 },
  current: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 14,
    padding: 14,
    borderRadius: radius.lg,
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  currentActions: { flexDirection: 'row', gap: 10 },
  flexButton: { flex: 1 },
  flex: { flex: 1, gap: 2 },
  searchBox: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
    minHeight: 48,
    paddingHorizontal: 16,
    borderRadius: radius.pill,
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  input: { flex: 1, fontFamily: fonts.body, fontSize: 16, color: colors.text, paddingVertical: 10 },
  row: { flexDirection: 'row', gap: 10 },
  cell: { flex: 1, alignItems: 'center', gap: 6 },
  option: {
    padding: 8,
    borderRadius: radius.md,
    borderWidth: 1,
    borderColor: 'transparent',
  },
  selected: {
    backgroundColor: 'rgba(121, 17, 203, 0.22)',
    borderColor: colors.violet,
  },
  pressed: { opacity: 0.75, transform: [{ scale: 0.97 }] },
  circle: {
    width: '100%',
    aspectRatio: 1,
    borderRadius: radius.pill,
    overflow: 'hidden',
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  circleSelected: { borderWidth: 2, borderColor: colors.violet },
  art: { width: '100%', height: '100%' },
  name: { fontFamily: fonts.body, fontSize: 12, color: colors.text, textAlign: 'center', lineHeight: 16 },
  none: { color: colors.textMuted, textAlign: 'center', paddingVertical: 24 },
  skeletonGrid: { gap: 16, paddingTop: 8 },
  skeletonCircle: { width: '100%', aspectRatio: 1, borderRadius: radius.pill },
  skeletonLabel: { height: 12, width: '75%' },

  // Crop editor
  cropContent: { padding: 20, paddingBottom: 48, alignItems: 'center', gap: 12 },
  center: { textAlign: 'center' },
  stage: {
    width: STAGE_SIZE,
    height: STAGE_SIZE,
    borderRadius: radius.lg,
    overflow: 'hidden',
    backgroundColor: '#07030B',
    borderWidth: 1,
    borderColor: colors.glassBorder,
    marginTop: 4,
  },
  stageImage: { position: 'absolute' },
  maskOuter: {
    position: 'absolute',
    width: CIRCLE_SIZE + MASK_THICKNESS * 2,
    height: CIRCLE_SIZE + MASK_THICKNESS * 2,
    left: PAD - MASK_THICKNESS,
    top: PAD - MASK_THICKNESS,
    borderRadius: (CIRCLE_SIZE + MASK_THICKNESS * 2) / 2,
    borderWidth: MASK_THICKNESS,
    borderColor: 'rgba(11, 6, 16, 0.72)',
  },
  maskRing: {
    position: 'absolute',
    width: CIRCLE_SIZE,
    height: CIRCLE_SIZE,
    left: PAD,
    top: PAD,
    borderRadius: CIRCLE_SIZE / 2,
    borderWidth: 2,
    borderColor: colors.violet,
  },
  zoomRow: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 12,
    width: STAGE_SIZE,
    marginTop: 4,
  },
  zoomButton: {
    width: 36,
    height: 36,
    borderRadius: radius.pill,
    alignItems: 'center',
    justifyContent: 'center',
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.glassBorder,
  },
  sliderHit: {
    flex: 1,
    height: 36,
    justifyContent: 'center',
  },
  sliderTrack: {
    height: 4,
    borderRadius: 2,
    backgroundColor: colors.glassBorder,
    overflow: 'hidden',
  },
  sliderFill: {
    height: '100%',
    backgroundColor: colors.violet,
  },
  sliderThumb: {
    position: 'absolute',
    width: 20,
    height: 20,
    marginLeft: -10,
    borderRadius: 10,
    backgroundColor: colors.text,
    borderWidth: 2,
    borderColor: colors.violet,
  },
  cropButtons: { alignSelf: 'stretch', gap: 10, marginTop: 8 },
  cropSecondaryRow: { flexDirection: 'row', gap: 10 },
});
