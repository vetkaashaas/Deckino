import { useLocalSearchParams } from 'expo-router';

import { addCards, removeCards } from '@/api/binders';
import { CardSearch } from '@/components/card-search';
import { attempt, showUndo } from '@/components/toast';
import { getPreferences } from '@/preferences';

// Add to a binder by name, with the Profile's condition and language.
export default function AddToBinderScreen() {
  const { id } = useLocalSearchParams<{ id: string }>();
  return (
    <CardSearch
      onAdd={async (card, finish) => {
        const { condition, language, currency } = getPreferences();
        const market = currency === 'eur' ? card.eur : card.usd;
        const purchasePrice = market !== null ? Number(market.toFixed(2)) : null;
        const purchaseCurrency = purchasePrice !== null ? currency : null;
        const added = await addCards(id, [
          { card: { scryfallId: card.id, condition, language, finish, purchasePrice, purchaseCurrency }, copies: 1 },
        ]);
        showUndo(`/binder/${id}/add`, 'Undo', { message: `Added ${card.name}`, undo: () => void attempt(() => removeCards(id, added)) });
      }}
    />
  );
}
