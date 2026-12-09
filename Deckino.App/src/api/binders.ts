import { useInfiniteQuery, useQuery } from '@tanstack/react-query';

import { getJson, getText, send } from './client';
import type * as Api from './generated';
import { queryClient } from './query-client';
import { useSignedIn } from './session';

// Shapes returned by Deckino.Api/Binders/BinderEndpoints.cs (generated.ts: npm run gen:api).

export type Finish = Api.Finish;
export type Condition = Api.Condition;
type Currency = 'usd' | 'eur';

export type CardPrices = Api.CardPrices;
/** What a binder row uses of a printing (the API's DeckCard): the scanner makes these from a Printing too. */
export type BinderPrinting = Pick<
  Api.DeckCard,
  'id' | 'oracleId' | 'name' | 'setCode' | 'setName' | 'collectorNumber' | 'image' | 'smallImage' | 'finishes' | 'prices' | 'rarity' | 'illustrationId' | 'bannedFormats' | 'gameChanger'
>;

export function isBannedIn(card: { bannedFormats?: string[] | null }, format = 'commander'): boolean {
  return format !== 'casual' && (card.bannedFormats?.includes(format) ?? false);
}
export type BinderSummary = Api.BinderSummary; // value: in the currency asked for
export type BinderCard = Api.BinderCardDetail;
export type BinderDetail = Api.BinderDetail;
export type PriceMover = Api.PriceMover;
export type CollectionPrices = Api.CollectionPrices;
export type CollectionCardGroup = Api.CollectionCardGroup;
export type CollectionCardCopy = Api.CollectionCardCopy;
export type CopiedDeckToBinder = Api.CopiedDeckToBinder;

/** What a copy is: the printing and how the user holds it, as the API's request for one (notes: the website's). */
export type CopyValues = Pick<BinderCard, 'scryfallId' | 'finish' | 'condition' | 'language'> &
  Pick<Api.BinderCardRequest, 'notes' | 'printingConfirmed' | 'purchasePrice' | 'purchaseCurrency'>;

export function useBinders(currency: Currency = 'usd', enabled = true) {
  const signedIn = useSignedIn();
  return useQuery({
    queryKey: ['binders', currency],
    queryFn: () => send('GET', `/api/binders?currency=${currency}`),
    enabled: signedIn && enabled,
  });
}

export function useBinder(id: string) {
  return useQuery({ queryKey: ['binder', id], queryFn: ({ signal }) => getJson(`/api/binders/${id}`, signal) });
}

export function useCollectionPrices(currency: Currency) {
  return useQuery({
    queryKey: ['collection-prices', currency],
    queryFn: () => send('GET', `/api/collection/prices?currency=${currency}`),
    enabled: useSignedIn(),
  });
}

/** Every card of yours that moved this week, biggest change first, a page at a time. Under 'collection-prices', so it
 * refetches with the value when a binder changes. */
export function useCollectionMovers(currency: Currency) {
  return useInfiniteQuery({
    queryKey: ['collection-prices', 'movers', currency],
    queryFn: ({ pageParam, signal }) => getJson(`/api/collection/movers?currency=${currency}&page=${pageParam}`, signal),
    initialPageParam: 1,
    getNextPageParam: (last, _all, page) => (last.hasMore ? page + 1 : undefined),
    enabled: useSignedIn(),
  });
}

/** Every physical card across all binders, rolled up by Oracle card, paged and filtered server-side. */
export function useCollectionCards({
  currency,
  q = '',
  sort = 'name',
  dir = 'asc',
  binderId,
}: {
  currency: Currency;
  q?: string;
  sort?: 'name' | 'price' | 'added';
  dir?: 'asc' | 'desc';
  binderId?: string;
}) {
  return useInfiniteQuery({
    queryKey: ['collection-cards', currency, q, sort, dir, binderId ?? ''],
    queryFn: ({ pageParam, signal }) => {
      const params = new URLSearchParams({ currency, sort, dir, page: String(pageParam), pageSize: '60' });
      if (q) params.set('q', q);
      if (binderId) params.set('binderId', binderId);
      return getJson(`/api/collection/cards?${params.toString()}`, signal);
    },
    initialPageParam: 1,
    getNextPageParam: (last, _all, page) => (last.hasMore ? page + 1 : undefined),
    enabled: useSignedIn(),
  });
}

/** The whole market's biggest moves this week, rising or falling, a page at a time, by each card's default printing
 * (PriceEndpoints.LoadMarketAsync). */
export function useMarketMovers(currency: Currency, falling: boolean) {
  return useInfiniteQuery({
    queryKey: ['market-movers', currency, falling],
    queryFn: ({ pageParam, signal }) =>
      getJson(`/api/prices/movers?currency=${currency}&falling=${falling}&page=${pageParam}`, signal),
    initialPageParam: 1,
    getNextPageParam: (last, _all, page) => (last.hasMore ? page + 1 : undefined),
    staleTime: 60 * 60 * 1000, // worked out once a day
  });
}

/** The price of one copy in that finish, as the API's PriceEndpoints.Price. */
export function copyPrice(prices: CardPrices, finish: Finish, currency: Currency): number | null {
  if (currency === 'eur') return finish === 'nonfoil' ? prices.eur : finish === 'foil' ? prices.eurFoil : null;
  return finish === 'nonfoil' ? prices.usd : finish === 'foil' ? prices.usdFoil : prices.usdEtched;
}

/** The finish to add a printing in: the preferred one when it comes in it, else non-foil, else what it has. */
export function finishFor(finishes: Finish[], preferred: Finish): Finish {
  if (finishes.includes(preferred)) return preferred;
  return finishes.includes('nonfoil') ? 'nonfoil' : (finishes[0] ?? 'nonfoil');
}

// Identical copies (same printing, finish, condition, language, notes) shown as one row with a count.
export interface CardGroup {
  key: string;
  copies: BinderCard[];
}

export function groupCopies(cards: BinderCard[]): CardGroup[] {
  const groups = new Map<string, BinderCard[]>();
  for (const c of cards) {
    const key = [c.scryfallId, c.finish, c.condition, c.language, c.notes ?? '', c.purchasePrice ?? '', c.purchaseCurrency ?? ''].join('|');
    groups.set(key, [...(groups.get(key) ?? []), c]);
  }
  return [...groups]
    .map(([key, copies]) => ({ key, copies }))
    .sort((a, b) => a.copies[0].card.name.localeCompare(b.copies[0].card.name) || a.key.localeCompare(b.key));
}

export function copyProfit(
  copy: { finish: Finish; card: { prices: CardPrices }; purchasePrice?: number | null; purchaseCurrency?: Currency | null },
  currency: Currency,
): number | null {
  if (copy.purchasePrice == null || copy.purchaseCurrency !== currency) return null;
  const market = copyPrice(copy.card.prices, copy.finish, currency);
  return market === null ? null : market - copy.purchasePrice;
}

export function binderProfitSummary(cards: BinderCard[], currency: Currency): { tracked: number; costBasis: number; profit: number } {
  let tracked = 0;
  let costBasis = 0;
  let profit = 0;
  for (const c of cards) {
    const delta = copyProfit(c, currency);
    if (delta === null) continue;
    tracked += 1;
    costBasis += c.purchasePrice!;
    profit += delta;
  }
  return { tracked, costBasis, profit };
}

export const BINDER_SORTS = [
  { value: 'name', label: 'Name', startDescending: false },
  { value: 'added', label: 'Date added', startDescending: true },
  { value: 'price', label: 'Price', startDescending: true },
  { value: 'profit', label: 'Profit / Loss', startDescending: true },
  { value: 'manaValue', label: 'Mana value', startDescending: false },
] as const;

export type BinderSort = (typeof BINDER_SORTS)[number]['value'];

export function sortGroups(groups: CardGroup[], sort: BinderSort, descending: boolean, currency: Currency): CardGroup[] {
  const dir = descending ? -1 : 1;
  const keyOf = (g: CardGroup): number | string | null => {
    const first = g.copies[0];
    if (sort === 'name') return first.card.name;
    if (sort === 'added') {
      let newest = 0;
      for (const c of g.copies) {
        const t = Date.parse(c.createdAt);
        if (t > newest) newest = t;
      }
      return newest;
    }
    if (sort === 'price') return copyPrice(first.card.prices, first.finish, currency);
    if (sort === 'profit') {
      const unit = copyProfit(first, currency);
      return unit === null ? null : unit * g.copies.length;
    }
    return first.card.manaValue;
  };
  return [...groups].sort((a, b) => {
    const ka = keyOf(a);
    const kb = keyOf(b);
    if (ka === null && kb === null) return a.copies[0].card.name.localeCompare(b.copies[0].card.name);
    if (ka === null) return 1;
    if (kb === null) return -1;
    const cmp = typeof ka === 'string' && typeof kb === 'string' ? ka.localeCompare(kb) : (ka as number) - (kb as number);
    return cmp * dir || a.copies[0].card.name.localeCompare(b.copies[0].card.name) || a.key.localeCompare(b.key);
  });
}

// Every change answers with the whole binder: it replaces the cached one, and the lists and totals refetch.
function changed(binder: BinderDetail): BinderDetail {
  queryClient.setQueryData(['binder', binder.id], binder);
  void queryClient.invalidateQueries({ queryKey: ['binders'] });
  void queryClient.invalidateQueries({ queryKey: ['collection-cards'] });
  void queryClient.invalidateQueries({ queryKey: ['collection-prices'] });
  // What you own changed: decks' comparisons need to refetch.
  void queryClient.invalidateQueries({ queryKey: ['deck-comparison'] });
  return binder;
}

function forgotten(id: string) {
  queryClient.removeQueries({ queryKey: ['binder', id] });
  void queryClient.invalidateQueries({ queryKey: ['binders'] });
  void queryClient.invalidateQueries({ queryKey: ['collection-cards'] });
  void queryClient.invalidateQueries({ queryKey: ['collection-prices'] });
  void queryClient.invalidateQueries({ queryKey: ['deck-comparison'] });
}

export async function createBinder(name: string): Promise<BinderDetail> {
  return changed(await send('POST', '/api/binders', { body: { name } }));
}

export async function updateBinder(id: string, change: Api.SaveBinderRequest) {
  return changed(await send('PUT', `/api/binders/${id}`, { body: change }));
}

export async function deleteBinder(id: string): Promise<void> {
  await send('DELETE', `/api/binders/${id}`);
  forgotten(id);
}

/** Adds every line in one request, all or nothing; answers with the new copies' ids (for undo). */
export async function addCards(binderId: string, lines: Api.AddBinderCardsRequest[]): Promise<string[]> {
  const answer = await send('POST', `/api/binders/${binderId}/cards/batch`, {
    body: { cards: lines },
  });
  changed(answer.binder);
  return answer.added;
}

export async function removeCards(binderId: string, cardIds: string[]) {
  return changed(await send('POST', `/api/binders/${binderId}/cards/remove`, { body: { cardIds } }));
}

/** Saving a copy also marks its printing checked. */
export async function updateCard(binderId: string, cardId: string, values: CopyValues) {
  return changed(await send('PUT', `/api/binders/${binderId}/cards/${cardId}`, { body: values }));
}

export async function moveCards(binderId: string, cardIds: string[], toBinderId: string) {
  const binder = changed(
    await send('POST', `/api/binders/${binderId}/cards/move`, { body: { cardIds, toBinderId } }),
  );
  void queryClient.invalidateQueries({ queryKey: ['binder', toBinderId] });
  return binder;
}

export async function moveCollectionCards(cardIds: string[], toBinderId: string) {
  const result = await send('POST', '/api/collection/cards/move', { body: { cardIds, toBinderId } });
  void queryClient.invalidateQueries({ queryKey: ['binders'] });
  void queryClient.invalidateQueries({ queryKey: ['binder'] });
  void queryClient.invalidateQueries({ queryKey: ['collection-cards'] });
  void queryClient.invalidateQueries({ queryKey: ['collection-prices'] });
  return result;
}

export async function copyDeckToBinder(deckId: string, body: Api.CopyDeckToBinderRequest): Promise<CopiedDeckToBinder> {
  const result = await send('POST', `/api/decks/${deckId}/copy-to-binder`, { body });
  void queryClient.invalidateQueries({ queryKey: ['binders'] });
  void queryClient.invalidateQueries({ queryKey: ['binder'] });
  void queryClient.invalidateQueries({ queryKey: ['collection-cards'] });
  void queryClient.invalidateQueries({ queryKey: ['collection-prices'] });
  void queryClient.invalidateQueries({ queryKey: ['deck-comparison'] });
  return result;
}

export const publicBinderUrl = (id: string) => `https://deckino.com/binder/${id}`;

/** A public binder as anyone sees it: the cards and how many, without the owner's notes. */
export type PublicBinder = Api.PublicBinder;

export function usePublicBinder(id: string) {
  return useQuery({ queryKey: ['public-binder', id], queryFn: ({ signal }) => getJson(`/api/public/binders/${id}`, signal) });
}

/** The binder as a CSV that ManaBox, Deckbox and Deckino's import read. */
export const exportBinder = (id: string) => getText(`/api/binders/${id}/export`);

/** Puts removed copies back as they were (undo); they come back with new ids. */
export function restoreCards(binderId: string, copies: BinderCard[]) {
  return addCards(
    binderId,
    copies.map((c) => ({
      card: {
        scryfallId: c.scryfallId,
        finish: c.finish,
        condition: c.condition,
        language: c.language,
        notes: c.notes,
        printingConfirmed: c.printingConfirmed,
        purchasePrice: c.purchasePrice,
        purchaseCurrency: c.purchaseCurrency,
      },
      copies: 1,
    })),
  );
}

export const cardCount = (n: number) => `${n} ${n === 1 ? 'card' : 'cards'}`;
