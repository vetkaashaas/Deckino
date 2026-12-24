import { useLocalSearchParams, useRouter } from 'expo-router';

import {
  addCards,
  removeCards,
  restoreCards,
  updateCard,
  useBinder,
} from '@/api/binders';
import { CardSheet, type SheetValues } from '@/components/card-sheet';
import { attempt, showUndo } from '@/components/toast';

// The card sheet for a binder row: the row's copies (ids), changed together.
export default function BinderCardScreen() {
  const { id, ids } = useLocalSearchParams<{ id: string; ids: string }>();
  const router = useRouter();
  const binder = useBinder(id).data;
  const wanted = ids.split(',');
  const copies = binder?.cards.filter((c) => wanted.includes(c.id)) ?? [];
  if (copies.length === 0) return null; // loading, or just removed
  const first = copies[0];

  async function save(values: SheetValues) {
    const card = {
      scryfallId: values.printing.id,
      finish: values.finish!,
      condition: values.condition!,
      language: values.language!,
      notes: first.notes,
      purchasePrice: values.purchasePrice ?? null,
      purchaseCurrency: values.purchasePrice != null ? (values.purchaseCurrency ?? null) : null,
    };
    const same =
      card.scryfallId === first.scryfallId &&
      card.finish === first.finish &&
      card.condition === first.condition &&
      card.language === first.language &&
      card.purchasePrice === (first.purchasePrice ?? null) &&
      card.purchaseCurrency === (first.purchaseCurrency ?? null);
    const saved = await attempt(async () => {
      const drop = copies.slice(values.copies);
      if (drop.length > 0) await removeCards(id, drop.map((c) => c.id));
      if (!same) for (const c of copies.slice(0, values.copies)) await updateCard(id, c.id, card);
      if (values.copies > copies.length) await addCards(id, [{ card, copies: values.copies - copies.length }]);
    });
    if (!saved) return;
    router.back();
  }

  async function remove() {
    if (await attempt(() => removeCards(id, copies.map((c) => c.id)))) {
      router.back();
      showUndo(`/binder/${id}`, 'Undo removal', { message: `Removed ${first.card.name}`, undo: () => void attempt(() => restoreCards(id, copies)) });
    }
  }

  return (
    <CardSheet
      key={ids}
      initial={{
        printing: first.card,
        finish: first.finish,
        condition: first.condition,
        language: first.language,
        purchasePrice: first.purchasePrice ?? null,
        purchaseCurrency: first.purchaseCurrency ?? null,
        copies: copies.length,
      }}
      removeLabel="Remove from binder"
      onSave={(values) => void save(values)}
      onRemove={() => void remove()}
      move={() => router.push({ pathname: '/binder/[id]/move', params: { id, ids } })}
    />
  );
}
