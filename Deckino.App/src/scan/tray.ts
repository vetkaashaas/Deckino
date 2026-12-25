import { useSyncExternalStore } from 'react';
import { File, Paths } from 'expo-file-system';
import { Image } from 'expo-image';
import * as SecureStore from 'expo-secure-store';
import { router } from 'expo-router';
import { isCancelledError } from '@tanstack/react-query';

import { addCards, cardCount, copyPrice, finishFor, removeCards, type BinderPrinting, type Condition, type Finish } from '@/api/binders';
import { printingsByArtworkQuery, type Printing } from '@/api/cards';
import { ApiError } from '@/api/client';
import { queryClient } from '@/api/query-client';
import { changeDeck, putEntry, takeEntry } from '@/api/decks';
import { changeWishlist, undoWishlist, type WishlistChange } from '@/api/wishlist';
import { attempt, showUndo } from '@/components/toast';
import type { NormalizedPoint } from '@/extraction/types';
import { getPreferences, type Preferences } from '@/preferences';
import type { RgbImage } from '@/recognition/artwork/recognition-crop';
import { cardPreview } from './card-preview';
import { appendRecord, decodeTray } from './tray-storage';
import { getSetIdentifier } from './models';

// The scan tray (AppPlan, Phases A5-A7): cards scanned and not yet saved to a binder, deck or the wishlist. Kept on the phone, so a session
// survives the app closing or losing signal, and signing in. Scans append a single line. Editing or removing cards writes a fresh snapshot.

export interface TrayCard {
  key: string;
  printing: BinderPrinting;
  copies: number;
  /** Set when changed in the card sheet; until then the "Adding as …" defaults apply, also when they change. */
  finish?: Finish;
  condition?: Condition;
  language?: string;
  purchasePrice?: number | null;
  purchaseCurrency?: 'usd' | 'eur' | null;
  /** Looked up once the signal came back: it joins quietly, as it was named when it was scanned. */
  late?: boolean;
}

/** A card recognized without signal: it joins the tray once its printing can be looked up. */
export interface WaitingCard {
  oracleId: string;
  name: string;
  illustrationId: string | null;
}

function fileFor(key: string) {
  return new File(Paths.document, `${key}.json`);
}

const KEY = 'deckino.tray';
const WAITING_KEY = 'deckino.tray.waiting';
const listeners = new Set<() => void>();
const needsSnapshot = new Set<string>();
let tray = read<TrayCard>(KEY);
let waiting = read<WaitingCard>(WAITING_KEY);

function read<T>(key: string): T[] {
  try {
    // A temp file that parses is the newest tray: left by a kill (or a failed move) after it was written (write below).
    // A half-written one doesn't parse, and the file is read instead.
    for (const file of [fileFor(`${key}.tmp`), fileFor(key)]) {
      if (!file.exists) continue;
      try {
        // Checked: the module's first lines (nextKey) would throw on anything else, on every start.
        const contents = file.textSync();
        const rows = decodeTray<T>(contents);
        // Promote a good temporary snapshot before appending. Compact journals on
        // restart to repair any torn final record, even if the file ended mid-scan.
        if (file.name.endsWith('.tmp.json') || contents.includes('\n')) needsSnapshot.add(key);
        return rows;
      } catch (error) {
        console.warn(`tray: could not read ${file.name}`, error);
      }
    }
    // Builds before 2026-11-16 kept the tray in SecureStore: move it over once. Kept there until the file is written,
    // so a failed write doesn't lose it.
    // Written even when empty, so later starts find the file and skip the SecureStore read.
    const raw = SecureStore.getItem(key);
    const parsed: unknown = raw ? JSON.parse(raw) : [];
    const value = Array.isArray(parsed) ? (parsed as T[]) : []; // as for the files: nextKey needs a list
    try {
      write(key, value);
      void SecureStore.deleteItemAsync(key).catch(() => {});
    } catch (error) {
      needsSnapshot.add(key);
      console.warn('tray: could not move the tray to a file', error);
    }
    return value;
  } catch {
    return [];
  }
}

// Written beside the file and moved over it, so an app killed mid-write leaves the old tray, not half a file.
function write(key: string, value: unknown) {
  const temp = fileFor(`${key}.tmp`);
  temp.write(JSON.stringify(value)); // creates it when missing
  temp.moveSync(fileFor(key), { overwrite: true });
}

function save(key: string, value: unknown, addition?: object) {
  try {
    if (addition && !needsSnapshot.has(key) && fileFor(key).exists) {
      fileFor(key).write(appendRecord(addition), { append: true });
    } else {
      write(key, value);
      needsSnapshot.delete(key);
    }
  } catch (error) {
    needsSnapshot.add(key);
    console.warn('tray: could not save', error); // kept until the app closes
  }
  listeners.forEach((listener) => listener());
}

function set(next: TrayCard[]) {
  summary = null;
  tray = next;
  save(KEY, tray);
}

function setWaiting(next: WaitingCard[], addition?: WaitingCard) {
  waiting = next;
  save(WAITING_KEY, waiting, addition);
}

export const getTray = () => tray;

const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

export const useTray = (): TrayCard[] => useSyncExternalStore(subscribe, () => tray);

export const useWaitingCards = (): WaitingCard[] => useSyncExternalStore(subscribe, () => waiting);

export const useSavingTray = (): boolean => useSyncExternalStore(subscribe, () => saving);

/** The values a tray card goes in with: its own, else today's defaults. */
export function valuesOf(card: TrayCard, preferences: Preferences = getPreferences()) {
  const finish = card.finish ?? finishFor(card.printing.finishes, preferences.finish);
  const defaultPrice = copyPrice(card.printing.prices, finish, preferences.currency);
  const purchasePrice =
    card.purchasePrice !== undefined ? card.purchasePrice : defaultPrice !== null ? Number(defaultPrice.toFixed(2)) : null;
  const purchaseCurrency =
    purchasePrice !== null ? (card.purchasePrice !== undefined ? (card.purchaseCurrency ?? preferences.currency) : preferences.currency) : null;
  return {
    finish,
    condition: card.condition ?? preferences.condition,
    language: card.language ?? preferences.language,
    purchasePrice,
    purchaseCurrency,
  };
}

/** One copy's price in the finish it goes in with. The preferences are passed in, so a memoized caller sees a change. */
export const trayPrice = (card: TrayCard, preferences: Preferences) =>
  copyPrice(card.printing.prices, card.finish ?? finishFor(card.printing.finishes, preferences.finish), preferences.currency);

interface Summary {
  currency: Preferences['currency'];
  finish: Preferences['finish'];
  count: number;
  cents: number;
  unpriced: number;
}

let summary: Summary | null = null;
function accumulate(result: Summary, card: TrayCard, preferences: Preferences) {
  const price = trayPrice(card, preferences);
  result.count += card.copies;
  if (price === null) result.unpriced += card.copies;
  else result.cents += Math.round(price * 100) * card.copies;
}

export function traySummary(cards: TrayCard[], preferences: Preferences): Summary {
  const { currency, finish } = preferences;
  if (cards === tray && summary?.currency === currency && summary.finish === finish) return summary;
  const result = { currency, finish, count: 0, cents: 0, unpriced: 0 };
  for (const card of cards) accumulate(result, card, preferences);
  if (cards === tray) summary = result;
  return result;
}

let lastPreview: { key: string; uri: string } | null = null;
export function takePreview(key: string) {
  const uri = lastPreview?.key === key ? lastPreview.uri : null;
  lastPreview = null;
  return uri;
}

// Past the saved cards too: a clock set back since they were scanned mustn't reuse their keys.
let nextKey = tray.reduce((max, card) => Math.max(max, Number(card.key) + 1), Date.now());

/** A scanned card drops in at the end. */
export function addToTray(printing: BinderPrinting, late = false, preview?: string | null) {
  const card = { key: String(nextKey++), printing, copies: 1, ...(late && { late }) };
  if (!late) lastPreview = preview ? { key: card.key, uri: preview } : null;
  const prefs = getPreferences();
  if (summary && prefs.currency === summary.currency && prefs.finish === summary.finish) {
    summary = { ...summary };
    accumulate(summary, card, prefs);
  } else summary = null;
  tray = [...tray, card];
  save(KEY, tray, card);
  return card.key;
}

/** Frame and corners of a locked scan, for the temporary thumbnail and the optional set identifier (never persisted). */
export interface SetScanFrame {
  image: RgbImage;
  corners: readonly NormalizedPoint[];
}

/** Transient result of this visit. Never stored in the tray or sent as a label. */
export interface ScanResult {
  key: string;
  printingId: string;
  candidates: readonly Printing[];
  setDeclined: boolean;
}

/** Looks a recognized card's printing up (the price, picture and set) and adds it; 'waiting' when there is no signal. */
async function lookUp(card: WaitingCard, late = false, frame?: SetScanFrame): Promise<ScanResult | 'waiting' | 'dropped'> {
  try {
    // No retries here: without signal the card should be saved as waiting at once, not after a minute of backoff.
    const printings = await queryClient.fetchQuery({
      ...printingsByArtworkQuery(card.oracleId, card.illustrationId),
      retry: false,
    });
    let printing = printings[0];
    if (printing === undefined) throw new Error('no printing');
    let setDeclined = false;
    if (frame !== undefined && printings.length > 1 && getPreferences().setIdentification) {
      try {
        const identifier = await getSetIdentifier();
        if (identifier !== null) {
          const match = await identifier.identify(
            frame.image,
            frame.corners,
            printings.map((candidate) => candidate.id),
          );
          // A model that ran but declined (including missing references) needs examples.
          // A disabled model, download in progress or network failure tells us nothing about this card.
          setDeclined = match === null;
          if (match !== null) {
            const matched = printings.find((candidate) => candidate.id === match.printingId);
            if (matched !== undefined) {
              printing = matched;
              console.debug(
                `set: ${card.name} → ${matched.setCode.toUpperCase()} #${matched.collectorNumber} (${(match.confidence * 100).toFixed(0)}%, ${match.inferMs} ms)`,
              );
            }
          }
        }
      } catch (error) {
        // Optional beta step: any failure keeps the API's default printing.
        console.warn('set identification failed, using default printing', error);
      }
    }
    const smallImage = printing.smallImage ?? printing.image;
    const preview = frame ? await cardPreview(frame, smallImage) : null;
    const key = addToTray(
      { ...printing, ...card, smallImage },
      late,
      preview,
    );
    return { key, printingId: printing.id, candidates: printings, setDeclined };
  } catch (error) {
    // No signal, a timeout, rate limiting, a server hiccup, or the cache cleared mid-request (signing in or out): try
    // again later. Only a card the catalogue has no printing for is dropped.
    const status = error instanceof ApiError ? error.status : null;
    if (isCancelledError(error) || status === 0 || status === 408 || status === 429 || (status ?? 0) >= 500) {
      return 'waiting';
    }
    console.warn(`tray: no printing for ${card.name}`, error);
    return 'dropped';
  }
}

/**
 * Starts looking a card up as soon as the recognizer first names it, a few frames before the scanner is sure: by the
 * time it is, the printing and its pictures are usually on the phone, and it flies in with its own picture.
 */
export function preloadScan(card: Omit<WaitingCard, 'name'>) {
  const query = printingsByArtworkQuery(card.oracleId, card.illustrationId);
  // Once per card, not on every frame: skipped while it is being looked up or once it has been.
  const state = queryClient.getQueryState(query.queryKey);
  if (state?.data !== undefined || state?.fetchStatus === 'fetching') return;
  queryClient
    .fetchQuery({ ...query, retry: false }) // scanToTray shares this request, and must hear "no signal" at once
    .then(([printing]) => {
      const picture = printing?.smallImage ?? printing?.image;
      if (picture) void Image.prefetch(picture, 'memory-disk');
    })
    .catch(() => {}); // scanToTray tries again, and keeps the card if there is no signal
}

/** A recognized card goes in the tray. An offline retry has no original frame or sampling result. */
export async function scanToTray(card: WaitingCard, frame?: SetScanFrame): Promise<ScanResult | null> {
  const result = await lookUp(card, false, frame);
  if (result === 'waiting') setWaiting([...waiting, card], card);
  return typeof result === 'string' ? null : result;
}

// ponytail: polls every 10 s instead of listening for the connection (no NetInfo here); add expo-network if this
// ever shows up in battery use.
let retrying = false;
const retry = globalThis as { deckinoTrayRetry?: ReturnType<typeof setInterval> };
clearInterval(retry.deckinoTrayRetry); // Fast Refresh re-runs this module; one loop is enough
retry.deckinoTrayRetry = setInterval(async () => {
  if (retrying || waiting.length === 0) return;
  retrying = true;
  try {
    for (const card of waiting) {
      // Each card on its own, so one the server keeps failing on doesn't hold the others back.
      if ((await lookUp(card, true)) !== 'waiting') setWaiting(waiting.filter((other) => other !== card));
    }
  } finally {
    retrying = false;
  }
}, 10000);

/** The + and − on the tray: one copy more or fewer of the last card (never below one; the tray screen removes it). */
export function stepLast(by: 1 | -1) {
  const last = tray.at(-1);
  if (last) changeTrayCard(last.key, { copies: Math.min(99, Math.max(1, last.copies + by)) });
}

export function changeTrayCard(key: string, change: Partial<TrayCard>) {
  set(tray.map((card) => (card.key === key ? { ...card, ...change } : card)));
}

/** Takes cards out (all of them without `keys`), with an Undo that puts them back where they were. */
export function removeFromTray(keys?: string[]) {
  const removed = keys ? tray.filter((card) => keys.includes(card.key)) : tray;
  if (removed.length === 0) return;
  set(keys ? tray.filter((card) => !keys.includes(card.key)) : []);
  showUndo(tray.length ? '/tray' : '/scan', `Restore ${cardCount(trayCount(removed))}`, {
    message: removed.length === 1 ? `Removed ${removed[0].printing.name}` : `Removed ${cardCount(trayCount(removed))}`,
    // Keys count up in scanning order.
    undo: () => set([...tray, ...removed].sort((a, b) => Number(a.key) - Number(b.key))),
  });
}

export const trayCount = (cards: TrayCard[]) => cards.reduce((sum, card) => sum + card.copies, 0);

let saving = false;

function setSaving(next: boolean) {
  saving = next;
  listeners.forEach((listener) => listener());
}

/** Where the tray goes: a binder, a deck's main deck (A6: no condition or language) or the wishlist (A7: printings only). */
export interface TrayTarget {
  kind: 'binder' | 'deck' | 'wishlist';
  id: string; // '' for the wishlist
  name: string;
}

/** Adds the whole tray in one request, then empties it. Undo takes the cards out and puts the tray back. */
export async function saveTray(target: TrayTarget): Promise<boolean> {
  if (saving || tray.length === 0) return false;
  setSaving(true);
  const cards = tray;
  const entries = cards.map((card) => ({ scryfallId: card.printing.id, quantity: card.copies, finish: valuesOf(card).finish }));
  let added: string[] = [];
  let applied: WishlistChange[] = [];
  try {
    const saved = await attempt(async () => {
      try {
        if (target.kind === 'wishlist') {
          applied = await changeWishlist(entries.map(({ scryfallId, quantity }) => ({ scryfallId, quantity })));
        } else if (target.kind === 'deck') {
          await changeDeck(target.id, (s) => ({ cards: { ...s, mainboard: entries.reduce(putEntry, s.mainboard) } }));
        } else {
          added = await addCards(
            target.id,
            cards.map((card) => ({
              card: { scryfallId: card.printing.id, ...valuesOf(card) },
              copies: card.copies,
            })),
          );
        }
      } catch (error) {
        // Deleted elsewhere (the website): refresh the lists so the picker drops it.
        if (!(error instanceof ApiError) || error.status !== 404) throw error;
        void queryClient.invalidateQueries({ queryKey: [target.kind === 'deck' ? 'decks' : 'binders'] });
        throw new Error(`${target.name} is gone. Choose where to add the cards.`);
      }
    });
    if (!saved) return false;
    set(tray.filter((card) => !cards.includes(card))); // anything scanned meanwhile stays
    showUndo(tray.length ? '/tray' : '/scan', 'Undo save', {
      message: `Added ${cardCount(trayCount(cards))} to ${target.name}`,
      onPress: () =>
        router.push(
          target.kind === 'wishlist'
            ? '/wishlist'
            : target.kind === 'deck'
              ? { pathname: '/deck/[id]', params: { id: target.id } }
              : { pathname: '/binder/[id]', params: { id: target.id } },
        ),
      undo: () =>
        void attempt(async () => {
          if (target.kind === 'wishlist') {
            await undoWishlist(applied);
          } else if (target.kind === 'deck') {
            await changeDeck(target.id, (s) => ({ cards: { ...s, mainboard: entries.reduce(takeEntry, s.mainboard) } }));
          } else {
            await removeCards(target.id, added);
          }
          set([...cards, ...tray]);
        }),
    });
    return true;
  } finally {
    setSaving(false);
  }
}
