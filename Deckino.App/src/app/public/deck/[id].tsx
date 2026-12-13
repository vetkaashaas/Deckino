import { useEffect, useState } from 'react';
import { Pressable, SectionList, Share, StyleSheet, Text, View } from 'react-native';
import { Stack, useLocalSearchParams, useRouter } from 'expo-router';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { useAccount, type AvatarCrop } from '@/api/account';
import { ApiError } from '@/api/client';
import { copyDeck, exportPublicDeck, publicDeckUrl, useDecks, useDeckTokens, usePublicDeck, type DeckDetail } from '@/api/decks';
import { useSignedIn } from '@/api/session';
import { DeckFacts, deckParts, EntryRow, PartTitle } from '@/components/deck-parts';
import { Icon } from '@/components/icon';
import { fileName, shareFile } from '@/components/share-file';
import { attempt, showToast } from '@/components/toast';
import { Backdrop, LATER_TITLE, Button, EmptyState, ErrorState, ListRow, Sheet, Skeleton, UserAvatar } from '@/components/ui';
import { colors, type } from '@/theme';

// Someone's public deck, from Decks › Public or a deckino.com/deck link (AppPlan, Phase A8): read-only, with one main
// action, Copy to my decks. The owner is sent on to their own deck screen.
export default function PublicDeckScreen() {
  const { id } = useLocalSearchParams<{ id: string }>();
  const router = useRouter();
  const found = usePublicDeck(id);
  const [sharing, setSharing] = useState(false);
  const account = useAccount();
  const username = account.data?.username;
  // Theirs even when it's private now (a 404 here, so only then): their own deck list has it.
  const gone = found.error instanceof ApiError && found.error.status === 404;
  const mineQuery = useDecks(gone);
  const mine = mineQuery.data;
  const own = (found.data !== undefined && found.data.owner === username) || (mine?.some((d) => d.id === id) ?? false);
  useEffect(() => {
    if (own) router.replace(`/deck/${id}`);
  }, [own, id, router]);

  return (
    <View style={styles.screen}>
      <Backdrop />
      <Stack.Screen
        options={{
          title: found.data?.deck.name ?? LATER_TITLE,
          headerRight: () =>
            found.data ? (
              <Pressable
                onPress={() => setSharing(true)}
                accessibilityRole="button"
                accessibilityLabel="Share"
                hitSlop={12}
              >
                <Icon name="share" size={22} tintColor={colors.text} />
              </Pressable>
            ) : null,
        }}
      />
      {found.isPending || own || mineQuery.isLoading || account.isLoading ? (
        <View style={styles.list}>
          <Skeleton style={{ height: 120 }} />
          <Skeleton style={{ height: 56 }} />
          <Skeleton style={{ height: 56 }} />
        </View>
      ) : found.isError && !found.data ? (
        found.error instanceof ApiError && found.error.status === 404 ? (
          <EmptyState
            icon="visibility_off"
            title="Deck not found"
            body="There's no public deck here. Its owner may have made it private."
          />
        ) : (
          <ErrorState message={found.error.message} onRetry={() => void found.refetch()} />
        )
      ) : (
        <Deck
          owner={found.data.owner}
          ownerAvatarUrl={found.data.ownerAvatarUrl}
          ownerAvatarCrop={found.data.ownerAvatarCrop}
          legality={found.data.legality}
          deck={found.data.deck}
        />
      )}
      {/* One share button, as on your own deck's settings: the link, or the list as a file. */}
      <Sheet visible={sharing} title="Share" onClose={() => setSharing(false)}>
        <ListRow
          title="Share link"
          detail={publicDeckUrl(id).replace('https://', '')}
          onPress={() => void Share.share({ message: publicDeckUrl(id) })}
        />
        <ListRow
          title="Share the decklist"
          detail="As a text file"
          onPress={() =>
            void attempt(async () =>
              shareFile(fileName(found.data?.deck.name ?? 'deck', 'txt'), await exportPublicDeck(id), 'text/plain'),
            )
          }
        />
      </Sheet>
    </View>
  );
}

function Deck({
  owner,
  ownerAvatarUrl,
  ownerAvatarCrop,
  legality,
  deck,
}: {
  owner: string;
  ownerAvatarUrl: string | null;
  ownerAvatarCrop: AvatarCrop | null;
  legality: string[];
  deck: DeckDetail;
}) {
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const signedIn = useSignedIn();
  const [copying, setCopying] = useState(false);
  const tokens = useDeckTokens(deck);

  async function copy() {
    if (copying) return;
    setCopying(true);
    let created: Awaited<ReturnType<typeof copyDeck>> | undefined;
    if (await attempt(async () => void (created = await copyDeck(deck)))) {
      router.replace(`/deck/${created!.id}`);
      showToast({ message: `Copied to your decks as ${created!.name}` });
    }
    setCopying(false);
  }

  return (
    <>
      <SectionList
        sections={deckParts(deck, tokens.data)}
        keyExtractor={(entry) => `${entry.scryfallId}-${entry.finish}`}
        contentContainerStyle={[styles.list, { paddingBottom: 120 + insets.bottom }]}
        stickySectionHeadersEnabled={false}
        ListHeaderComponent={
          <View style={styles.header}>
            <DeckFacts deck={deck} warnings={legality} />
            <View style={styles.ownerRow}>
              {ownerAvatarUrl ? <UserAvatar username={owner} avatarUrl={ownerAvatarUrl} crop={ownerAvatarCrop} size={22} /> : null}
              <Text style={[type.body, { color: colors.textMuted }]}>by {owner}</Text>
            </View>
          </View>
        }
        renderSectionHeader={({ section }) => <PartTitle title={section.title} />}
        renderItem={({ item }) => <EntryRow entry={item} format={deck.format} onPress={() => router.push(`/card/${item.scryfallId}`)} />}
      />
      <View style={[styles.bar, { paddingBottom: 12 + insets.bottom }]}>
        {signedIn ? (
          <Button
            label={copying ? 'Copying…' : 'Copy to my decks'}
            icon="library_add"
            onPress={() => void copy()}
          />
        ) : (
          <Button label="Sign in to copy this deck" onPress={() => router.push('/sign-in')} />
        )}
      </View>
    </>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: colors.background },
  list: { padding: 20, gap: 4 },
  header: { gap: 12, marginBottom: 4 },
  ownerRow: { flexDirection: 'row', alignItems: 'center', gap: 8 },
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
});
