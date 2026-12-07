// Shapes returned by Deckino.Api/Binders/BinderEndpoints.cs (generated.ts), and how binder pages show physical cards.
import { useRemembered } from '../components/useRemembered'
import type { Currency } from '../components/currency'
import { entryPrice, type DeckCard, type Finish } from '../decks/deck'
import type * as Api from '../generated'

export type Condition = Api.Condition

export const conditions: { value: Condition; label: string }[] = [
  { value: 'NM', label: 'Near Mint' },
  { value: 'LP', label: 'Lightly Played' },
  { value: 'MP', label: 'Moderately Played' },
  { value: 'HP', label: 'Heavily Played' },
  { value: 'DMG', label: 'Damaged' },
]

// The API's BinderEndpoints.Languages (Scryfall language codes).
export const languages = [
  { value: 'en', label: 'English' },
  { value: 'es', label: 'Spanish' },
  { value: 'fr', label: 'French' },
  { value: 'de', label: 'German' },
  { value: 'it', label: 'Italian' },
  { value: 'pt', label: 'Portuguese' },
  { value: 'ja', label: 'Japanese' },
  { value: 'ko', label: 'Korean' },
  { value: 'ru', label: 'Russian' },
  { value: 'zhs', label: 'Simplified Chinese' },
  { value: 'zht', label: 'Traditional Chinese' },
  { value: 'ph', label: 'Phyrexian' },
]

export const languageLabel = (code: string) => languages.find((l) => l.value === code)?.label ?? code

export type BinderSummary = Api.BinderSummary // value: in the currency asked for (?currency=), USD by default
export type BinderCard = Api.BinderCardDetail
export type BinderDetail = Api.BinderDetail
export type PublicBinderCard = Api.PublicBinderCard
export type PublicBinder = Api.PublicBinder

// Identical physical cards (same printing, finish, condition, language and notes) shown as one row with a count.
export interface CardGroup {
  key: string
  copies: BinderCard[]
}

export function groupCopies(cards: BinderCard[]): CardGroup[] {
  const groups = new Map<string, BinderCard[]>()
  for (const c of cards) {
    const key = [c.scryfallId, c.finish, c.condition, c.language, c.notes ?? '', c.purchasePrice ?? '', c.purchaseCurrency ?? ''].join('|')
    groups.set(key, [...(groups.get(key) ?? []), c])
  }
  return [...groups]
    .map(([key, copies]) => ({ key, copies }))
    .sort((a, b) => a.copies[0].card.name.localeCompare(b.copies[0].card.name) || a.key.localeCompare(b.key))
}

export function copyProfit(
  copy: { finish: Finish; card: DeckCard; purchasePrice?: number | null; purchaseCurrency?: Currency | null },
  currency: Currency,
): number | null {
  if (copy.purchasePrice == null || copy.purchaseCurrency !== currency) return null
  const market = entryPrice(copy, currency)
  return market === null ? null : market - copy.purchasePrice
}

export function binderProfitSummary(cards: BinderCard[], currency: Currency): { tracked: number; costBasis: number; profit: number } {
  let tracked = 0
  let costBasis = 0
  let profit = 0
  for (const c of cards) {
    const delta = copyProfit(c, currency)
    if (delta === null) continue
    tracked += 1
    costBasis += c.purchasePrice!
    profit += delta
  }
  return { tracked, costBasis, profit }
}

export const binderSortings = [
  { value: 'name', label: 'Name', ascending: 'A–Z', descending: 'Z–A', startDescending: false },
  { value: 'added', label: 'Date added', ascending: 'Oldest first', descending: 'Newest first', startDescending: true },
  { value: 'price', label: 'Price', ascending: 'Lowest first', descending: 'Highest first', startDescending: true },
  { value: 'profit', label: 'Profit / Loss', ascending: 'Lowest first', descending: 'Highest first', startDescending: true },
  { value: 'manaValue', label: 'Mana value', ascending: 'Low to high', descending: 'High to low', startDescending: false },
] as const

export type BinderSorting = (typeof binderSortings)[number]['value']

export function useBinderSort() {
  const [sort, setSort] = useRemembered<BinderSorting>('deckino.binderSort', binderSortings.map((s) => s.value), 'name')
  const [direction, setDirection] = useRemembered('deckino.binderSortDirection', ['ascending', 'descending'] as const, 'ascending')
  return {
    sort,
    descending: direction === 'descending',
    setSort: (next: BinderSorting) => {
      setSort(next)
      setDirection(binderSortings.find((s) => s.value === next)!.startDescending ? 'descending' : 'ascending')
    },
    reverse: () => setDirection(direction === 'descending' ? 'ascending' : 'descending'),
  }
}

export function sortGroups(groups: CardGroup[], sort: BinderSorting, descending: boolean, currency: Currency): CardGroup[] {
  const dir = descending ? -1 : 1
  const keyOf = (g: CardGroup): number | string | null => {
    const first = g.copies[0]
    if (sort === 'name') return first.card.name
    if (sort === 'added') {
      let newest = 0
      for (const c of g.copies) {
        const t = Date.parse(c.createdAt)
        if (t > newest) newest = t
      }
      return newest
    }
    if (sort === 'price') return entryPrice(first, currency)
    if (sort === 'profit') {
      const unit = copyProfit(first, currency)
      return unit === null ? null : unit * g.copies.length
    }
    return first.card.manaValue
  }
  return [...groups].sort((a, b) => {
    const ka = keyOf(a)
    const kb = keyOf(b)
    if (ka === null && kb === null) return a.copies[0].card.name.localeCompare(b.copies[0].card.name)
    if (ka === null) return 1
    if (kb === null) return -1
    const cmp = typeof ka === 'string' && typeof kb === 'string' ? ka.localeCompare(kb) : (ka as number) - (kb as number)
    return cmp * dir || a.copies[0].card.name.localeCompare(b.copies[0].card.name) || a.key.localeCompare(b.key)
  })
}

// What cards added to a binder start as (set on the Account page, remembered in this browser), as the app's
// Preferences: most cards are Near Mint English, and the card panel changes any one.
export const useDefaultCondition = () => useRemembered<Condition>('deckino.condition', conditions.map((c) => c.value), 'NM')
export const useDefaultLanguage = () => useRemembered<string>('deckino.language', languages.map((l) => l.value), 'en')

export { printingLabel } from '../cards/api'
