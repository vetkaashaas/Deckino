import {
  Alert,
  Anchor,
  Badge,
  Button,
  Checkbox,
  Group,
  Modal,
  Select,
  Skeleton,
  Stack,
  Text,
  TextInput,
} from '@mantine/core'
import { useEffect, useMemo, useRef, useState } from 'react'
import { Link } from 'react-router'
import { getJson, sendJson } from '../api'
import { CardImage } from '../components/CardImage'
import { formatPrice, useCurrency, type Currency } from '../components/currency'
import { EmptyState } from '../components/EmptyState'
import { Icon } from '../components/Icon'
import { showToast } from '../components/toast'
import { entryPrice, finishLabels, formatLabel, type DeckSummary } from '../decks/deck'
import type * as Api from '../generated'
import { languageLabel, type BinderSummary } from './binder'
import classes from './AllCards.module.css'

type CollectionCardGroup = Api.CollectionCardGroup
type CollectionCardCopy = Api.CollectionCardCopy

type SortOption = 'name:asc' | 'price:desc' | 'added:desc'

const sortOptions: { value: SortOption; label: string }[] = [
  { value: 'name:asc', label: 'Name (A–Z)' },
  { value: 'price:desc', label: 'Value (High–Low)' },
  { value: 'added:desc', label: 'Recently added' },
]

// Groups identical physical copies inside a single rolled-up card's breakdown modal.
function groupPhysicalCopies(copies: CollectionCardCopy[]) {
  const map = new Map<string, CollectionCardCopy[]>()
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
    ].join('|')
    map.set(key, [...(map.get(key) ?? []), copy])
  }
  return [...map.values()]
}

export function AllCards({
  binders,
  onChanged,
}: {
  binders: BinderSummary[] | null | undefined
  onChanged: () => void
}) {
  const [currency] = useCurrency()
  const [searchInput, setSearchInput] = useState('')
  const [q, setQ] = useState('')
  const [binderFilter, setBinderFilter] = useState<string>('')
  const [sortOption, setSortOption] = useState<SortOption>('name:asc')
  const [page, setPage] = useState(1)
  const [cards, setCards] = useState<CollectionCardGroup[]>([])
  const [totals, setTotals] = useState({ totalCards: 0, totalUnique: 0 })
  const [hasMore, setHasMore] = useState(false)
  const [state, setState] = useState<'loading' | 'ready' | 'failed'>('loading')
  const [reload, setReload] = useState(0)
  const loadMoreRef = useRef<HTMLDivElement | null>(null)

  const [selected, setSelected] = useState<Set<string>>(() => new Set())
  const [inspecting, setInspecting] = useState<CollectionCardGroup | null>(null)
  const [actionModal, setActionModal] = useState<{
    kind: 'deck' | 'binder'
    groups: CollectionCardGroup[]
    clearSelection: boolean
  } | null>(null)

  useEffect(() => {
    const t = setTimeout(() => {
      const next = searchInput.trim()
      if (next !== q) {
        setQ(next)
        setPage(1)
        setSelected(new Set())
        setState('loading')
      }
    }, 250)
    return () => clearTimeout(t)
  }, [searchInput, q])

  useEffect(() => {
    let current = true
    const [sort, dir] = sortOption.split(':')
    const params = new URLSearchParams({ sort, dir, currency, page: String(page), pageSize: '60' })
    if (q) params.set('q', q)
    if (binderFilter) params.set('binderId', binderFilter)
    getJson(`/api/collection/cards?${params.toString()}`)
      .then((res) => {
        if (!current) return
        setCards((prev) => (page === 1 ? res.cards : [...prev, ...res.cards]))
        setTotals({ totalCards: res.totalCards, totalUnique: res.totalUnique })
        setHasMore(res.hasMore)
        setState('ready')
      })
      .catch(() => current && setState('failed'))
    return () => {
      current = false
    }
  }, [q, binderFilter, sortOption, currency, page, reload])

  useEffect(() => {
    if (!hasMore || state !== 'ready') return
    const node = loadMoreRef.current
    if (!node || typeof IntersectionObserver === 'undefined') return
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) {
          setState('loading')
          setPage((p) => p + 1)
        }
      },
      { rootMargin: '400px 0px' },
    )
    observer.observe(node)
    return () => observer.disconnect()
  }, [hasMore, state])

  const selectedGroups = useMemo(() => cards.filter((c) => selected.has(c.oracleId)), [cards, selected])
  const selectedCopyCount = useMemo(() => selectedGroups.reduce((sum, g) => sum + g.count, 0), [selectedGroups])

  const toggleSelect = (oracleId: string) =>
    setSelected((prev) => {
      const next = new Set(prev)
      if (next.has(oracleId)) next.delete(oracleId)
      else next.add(oracleId)
      return next
    })

  const refresh = () => {
    setPage(1)
    setState('loading')
    setReload((n) => n + 1)
    onChanged()
  }

  const binderSelectData = useMemo(
    () => [{ value: '', label: 'All binders' }, ...(binders ?? []).map((b) => ({ value: b.id, label: b.name }))],
    [binders],
  )

  return (
    <>
      <div className={classes.controls}>
        <TextInput
          className={classes.search}
          placeholder="Search all your cards by name or set…"
          leftSection={<Icon name="search" size={16} />}
          value={searchInput}
          onChange={(e) => setSearchInput(e.currentTarget.value)}
          aria-label="Search all cards"
        />
        {binders && binders.length > 1 && (
          <Select
            w={200}
            aria-label="Filter by binder"
            data={binderSelectData}
            value={binderFilter}
            onChange={(v) => {
              setBinderFilter(v ?? '')
              setPage(1)
              setSelected(new Set())
              setState('loading')
            }}
            allowDeselect={false}
          />
        )}
        <Select
          w={190}
          aria-label="Sort cards"
          data={sortOptions}
          value={sortOption}
          onChange={(v) => {
            setSortOption((v as SortOption) ?? 'name:asc')
            setPage(1)
            setSelected(new Set())
            setState('loading')
          }}
          allowDeselect={false}
        />
      </div>

      {state === 'ready' && totals.totalCards > 0 && (
        <Text size="sm" c="dimmed" mb="sm">
          {totals.totalCards} {totals.totalCards === 1 ? 'card' : 'cards'} ({totals.totalUnique} unique) across your binders. Click a card to inspect individual copies, or select cards to add to a deck or move.
        </Text>
      )}

      {state === 'failed' && cards.length > 0 && (
        <Alert color="danger" mb="md" role="alert">
          <Group justify="space-between" align="center">
            <span>Couldn't update your cards.</span>
            <Button size="xs" variant="default" onClick={() => { setState('loading'); setReload((n) => n + 1) }}>
              Try again
            </Button>
          </Group>
        </Alert>
      )}

      {state === 'loading' && cards.length === 0 ? (
        <Stack gap="xs" aria-busy="true">
          {Array.from({ length: 6 }, (_, i) => (
            <Skeleton key={i} height={60} radius="md" />
          ))}
        </Stack>
      ) : state === 'failed' && cards.length === 0 ? (
        <Alert color="danger" title="Your cards didn't load" role="alert">
          Deckino didn't respond. Reload the page to try again.
        </Alert>
      ) : cards.length === 0 ? (
        <EmptyState title={q || binderFilter ? 'No matching cards' : 'No cards in your binders yet'}>
          {q || binderFilter ? 'Try a different search or binder filter.' : 'Add cards to a binder, import a list, or copy a deck to a binder.'}
        </EmptyState>
      ) : (
        <>
          <ul className={classes.list} aria-label="All owned cards">
            {cards.map((group) => {
              const isSelected = selected.has(group.oracleId)
              return (
                <li key={group.oracleId} className={classes.row} data-selected={isSelected}>
                  <Checkbox
                    checked={isSelected}
                    onChange={() => toggleSelect(group.oracleId)}
                    aria-label={`Select ${group.name}`}
                  />
                  <button type="button" className={classes.rowButton} onClick={() => setInspecting(group)}>
                    <CardImage src={group.card.smallImage ?? group.card.image} alt="" lazy className={classes.thumb} />
                    <div className={classes.info}>
                      <div className={classes.titleLine}>
                        <span className={classes.name}>{group.name}</span>
                        <Badge variant="light" size="sm">
                          ×{group.count}
                        </Badge>
                      </div>
                      <div className={classes.binders}>
                        {group.binders.map((b) => (
                          <Badge key={b.binderId} variant="default" size="xs" fw={500}>
                            {group.binders.length > 1 ? `${b.binderName} (${b.count})` : b.binderName}
                          </Badge>
                        ))}
                      </div>
                    </div>
                    <span className={classes.value}>{formatPrice(group.totalValue, currency)}</span>
                  </button>
                </li>
              )
            })}
          </ul>

          {hasMore && (
            <div ref={loadMoreRef}>
              <Button
                variant="default"
                mt="md"
                loading={state === 'loading'}
                onClick={() => {
                  setState('loading')
                  setPage((p) => p + 1)
                }}
              >
                Show more
              </Button>
            </div>
          )}
        </>
      )}

      {selectedGroups.length > 0 && (
        <div className={classes.actionBar} role="region" aria-label="Selected cards actions">
          <Group gap="sm">
            <Text fw={600} size="sm">
              {selectedGroups.length} {selectedGroups.length === 1 ? 'card' : 'cards'} selected ({selectedCopyCount}{' '}
              {selectedCopyCount === 1 ? 'copy' : 'copies'})
            </Text>
            <Button variant="subtle" size="xs" color="gray" onClick={() => setSelected(new Set())}>
              Clear
            </Button>
          </Group>
          <Group gap="xs">
            <Button
              variant="default"
              size="sm"
              leftSection={<Icon name="drive_file_move" size={16} />}
              onClick={() => setActionModal({ kind: 'binder', groups: selectedGroups, clearSelection: true })}
            >
              Move to binder
            </Button>
            <Button
              variant="gradient"
              size="sm"
              leftSection={<Icon name="style" size={16} />}
              onClick={() => setActionModal({ kind: 'deck', groups: selectedGroups, clearSelection: true })}
            >
              Add to deck
            </Button>
          </Group>
        </div>
      )}

      {inspecting && (
        <CardCopiesModal
          group={inspecting}
          currency={currency}
          onClose={() => setInspecting(null)}
          onAddToDeck={() => {
            const group = inspecting
            setInspecting(null)
            setActionModal({ kind: 'deck', groups: [group], clearSelection: false })
          }}
          onMove={() => {
            const group = inspecting
            setInspecting(null)
            setActionModal({ kind: 'binder', groups: [group], clearSelection: false })
          }}
        />
      )}

      {actionModal?.kind === 'deck' && (
        <AddSelectedToDeckModal
          groups={actionModal.groups}
          onClose={() => setActionModal(null)}
          onDone={() => {
            if (actionModal.clearSelection) setSelected(new Set())
            setActionModal(null)
          }}
        />
      )}

      {actionModal?.kind === 'binder' && (
        <MoveSelectedToBinderModal
          groups={actionModal.groups}
          binders={binders ?? []}
          onClose={() => setActionModal(null)}
          onDone={() => {
            if (actionModal.clearSelection) setSelected(new Set())
            setActionModal(null)
            refresh()
          }}
        />
      )}
    </>
  )
}

function CardCopiesModal({
  group,
  currency,
  onClose,
  onAddToDeck,
  onMove,
}: {
  group: CollectionCardGroup
  currency: Currency
  onClose: () => void
  onAddToDeck: () => void
  onMove: () => void
}) {
  const physicalGroups = useMemo(() => groupPhysicalCopies(group.copies), [group.copies])
  return (
    <Modal opened onClose={onClose} title={`${group.name} (×${group.count})`} centered size="lg">
      <Stack gap="md">
        <Text size="sm" c="dimmed">
          Every physical copy you own across your binders. Open a binder to edit condition, notes or purchase price.
        </Text>
        <ul className={classes.copyList}>
          {physicalGroups.map((copies) => {
            const first = copies[0]
            const unit = entryPrice({ card: first.card, finish: first.finish }, currency)
            const details = [
              `${first.card.setName} (${first.card.setCode.toUpperCase()} #${first.card.collectorNumber})`,
              finishLabels[first.finish],
              first.condition,
              first.language !== 'en' ? languageLabel(first.language) : null,
              first.purchasePrice != null ? `Paid ${formatPrice(first.purchasePrice, first.purchaseCurrency ?? 'usd')}` : null,
            ]
              .filter(Boolean)
              .join(' · ')
            return (
              <li key={first.id} className={classes.copyRow}>
                <CardImage src={first.card.smallImage ?? first.card.image} alt="" className={classes.copyThumb} />
                <div className={classes.copyInfo}>
                  <Group gap="xs" wrap="wrap">
                    <Text fw={600} size="sm">
                      ×{copies.length}
                    </Text>
                    <Anchor component={Link} to={`/binders/${first.binderId}`} size="sm" fw={600}>
                      {first.binderName}
                    </Anchor>
                  </Group>
                  <Text size="xs" c="dimmed">
                    {details}
                  </Text>
                  {first.notes && (
                    <Text size="xs" c="dimmed" fs="italic">
                      {first.notes}
                    </Text>
                  )}
                </div>
                <Text size="sm" fw={600} style={{ whiteSpace: 'nowrap' }}>
                  {unit !== null ? formatPrice(unit * copies.length, currency) : '—'}
                </Text>
              </li>
            )
          })}
        </ul>
        <Group justify="space-between" pt="xs">
          <Anchor component={Link} to={`/cards/${group.card.id}`} size="sm">
            View card page
          </Anchor>
          <Group gap="xs">
            <Button variant="default" size="sm" leftSection={<Icon name="drive_file_move" size={16} />} onClick={onMove}>
              Move all copies
            </Button>
            <Button variant="gradient" size="sm" leftSection={<Icon name="style" size={16} />} onClick={onAddToDeck}>
              Add to deck
            </Button>
          </Group>
        </Group>
      </Stack>
    </Modal>
  )
}

function AddSelectedToDeckModal({
  groups,
  onClose,
  onDone,
}: {
  groups: CollectionCardGroup[]
  onClose: () => void
  onDone: () => void
}) {
  const [decks, setDecks] = useState<DeckSummary[] | null>()
  const [deckId, setDeckId] = useState<string>('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let current = true
    getJson('/api/decks')
      .then((list) => {
        if (!current) return
        setDecks(list)
        if (list.length > 0) setDeckId(list[0].id)
      })
      .catch(() => current && setDecks(null))
    return () => {
      current = false
    }
  }, [])

  async function submit() {
    if (!deckId) return
    setBusy(true)
    setError(null)
    try {
      const payload = groups.map((g) => ({
        scryfallId: g.copies[0].scryfallId,
        finish: g.copies[0].finish,
        quantity: 1,
      }))
      const updated = await sendJson('POST', `/api/decks/${deckId}/cards/add`, { cards: payload })
      showToast({ message: `Added ${groups.length} ${groups.length === 1 ? 'card' : 'cards'} to ${updated.name}.` })
      onDone()
    } catch {
      setError("The cards couldn't be added to that deck. Try again.")
    } finally {
      setBusy(false)
    }
  }

  return (
    <Modal opened onClose={onClose} title="Add to deck" centered>
      <Stack gap="md">
        <Text size="sm" c="dimmed">
          Adds 1 copy of each selected card ({groups.length}) to the deck's mainboard. Your binder copies stay where they are.
        </Text>
        {decks === undefined && <Skeleton height={40} />}
        {decks === null && <Alert color="danger">Your decks didn't load.</Alert>}
        {decks && decks.length === 0 && (
          <Alert color="warning">
            You don't have any decks yet.{' '}
            <Anchor component={Link} to="/decks">
              Create a deck first
            </Anchor>
            .
          </Alert>
        )}
        {decks && decks.length > 0 && (
          <Select
            label="Deck"
            data={decks.map((d) => ({ value: d.id, label: `${d.name} (${formatLabel(d.format)})` }))}
            value={deckId}
            onChange={(v) => setDeckId(v ?? '')}
            allowDeselect={false}
          />
        )}
        {error && <Alert color="danger">{error}</Alert>}
        <Group justify="flex-end">
          <Button variant="default" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="gradient" disabled={!deckId} loading={busy} onClick={submit}>
            Add to deck
          </Button>
        </Group>
      </Stack>
    </Modal>
  )
}

function MoveSelectedToBinderModal({
  groups,
  binders,
  onClose,
  onDone,
}: {
  groups: CollectionCardGroup[]
  binders: BinderSummary[]
  onClose: () => void
  onDone: () => void
}) {
  const [targetId, setTargetId] = useState<string>(binders[0]?.id ?? '')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const copyIds = useMemo(() => groups.flatMap((g) => g.copies.map((c) => c.id)), [groups])

  async function submit() {
    if (!targetId) return
    setBusy(true)
    setError(null)
    try {
      const res = await sendJson('POST', '/api/collection/cards/move', { cardIds: copyIds, toBinderId: targetId })
      const targetName = binders.find((b) => b.id === targetId)?.name ?? 'binder'
      showToast({
        message: res.moved === 0 ? `Already in ${targetName}.` : `Moved ${res.moved} ${res.moved === 1 ? 'copy' : 'copies'} to ${targetName}.`,
      })
      onDone()
    } catch {
      setError("The cards couldn't be moved. Try again.")
    } finally {
      setBusy(false)
    }
  }

  return (
    <Modal opened onClose={onClose} title="Move to binder" centered>
      <Stack gap="md">
        <Text size="sm" c="dimmed">
          Moves all {copyIds.length} physical {copyIds.length === 1 ? 'copy' : 'copies'} of the selected cards into the chosen binder (no duplicates created).
        </Text>
        <Select
          label="Destination binder"
          data={binders.map((b) => ({ value: b.id, label: b.name }))}
          value={targetId}
          onChange={(v) => setTargetId(v ?? '')}
          allowDeselect={false}
        />
        {error && <Alert color="danger">{error}</Alert>}
        <Group justify="flex-end">
          <Button variant="default" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="gradient" disabled={!targetId} loading={busy} onClick={submit}>
            Move cards
          </Button>
        </Group>
      </Stack>
    </Modal>
  )
}
