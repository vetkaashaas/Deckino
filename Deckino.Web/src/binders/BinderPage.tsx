import {
  ActionIcon,
  Alert,
  Anchor,
  Badge,
  Button,
  Checkbox,
  Chip,
  CloseButton,
  Container,
  Group,
  Menu,
  Modal,
  SegmentedControl,
  Skeleton,
  Stack,
  Switch,
  Text,
  TextInput,
  UnstyledButton,
} from '@mantine/core'
import { useDisclosure } from '@mantine/hooks'
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Link, Navigate, useLocation, useNavigate, useParams } from 'react-router'
import { ApiError, getJson, sendJson } from '../api'
import { useAuth } from '../account/auth'
import type { CardDetail } from '../cards/api'
import { CardPicker } from '../cards/CardPicker'
import { CardPanel, type PanelValues } from '../components/CardPanel'
import { EditableTitle } from '../components/EditableTitle'
import { ArtHeader } from '../components/ArtHeader'
import { EmptyState } from '../components/EmptyState'
import { formatPrice, signed, useCurrency } from '../components/currency'
import { showToast } from '../components/toast'
import { entryPrice, toDeckCard, type Finish } from '../decks/deck'
import {
  binderProfitSummary,
  binderSortings,
  conditions,
  groupCopies,
  languages,
  sortGroups,
  useBinderSort,
  useDefaultCondition,
  useDefaultLanguage,
  type BinderDetail,
  type BinderSummary,
  type CardGroup,
} from './binder'
import classes from './BinderPage.module.css'
import { BinderTextEditor } from './BinderTextEditor'
import { CopyCells } from './CopyCells'
import { Icon } from '../components/Icon'

const failure = (e: unknown) => (e instanceof ApiError ? e.message : "Deckino didn't respond. Try again.")

// What the API takes for a copy, from the panel's values.
const toRequest = (v: PanelValues) => ({
  scryfallId: v.card.id,
  finish: v.finish!,
  condition: v.condition!,
  language: v.language!,
  notes: v.notes ?? '',
  purchasePrice: v.purchasePrice ?? null,
  purchaseCurrency: v.purchasePrice != null ? (v.purchaseCurrency ?? null) : null,
})

// What's being changed in the card panel: a row's copies, or a card about to go in.
type Editing = { kind: 'edit'; group: CardGroup } | { kind: 'add'; values: PanelValues } | null

const PAGE_SIZE = 60

// A row: its copies (all alike), which opens the card panel.
const CopyRow = memo(function CopyRow({
  group,
  selected,
  onSelect,
  onOpen,
}: {
  group: CardGroup
  selected: boolean
  onSelect: (key: string, selected: boolean) => void
  onOpen: (group: CardGroup) => void
}) {
  const copy = group.copies[0]
  return (
    <li className={classes.row} aria-label={copy.card.name}>
      <Checkbox aria-label={`Select ${copy.card.name}`} checked={selected} onChange={(e) => onSelect(group.key, e.currentTarget.checked)} />
      <UnstyledButton className={classes.open} onClick={() => onOpen(group)} aria-label={`Edit ${copy.card.name}`}>
        <CopyCells count={group.copies.length} {...copy} open />
      </UnstyledButton>
    </li>
  )
})

function BinderEditor({ initial }: { initial: BinderDetail }) {
  const navigate = useNavigate()
  const [binder, setBinder] = useState(initial)
  const [others, setOthers] = useState<BinderSummary[]>([])
  const [selected, setSelected] = useState<Set<string>>(new Set())
  const [editing, setEditing] = useState<Editing>(null)
  const [view, setView] = useState<'cards' | 'text'>('cards')
  const [query, setQuery] = useState('')
  const [visibleCount, setVisibleCount] = useState(PAGE_SIZE)
  const loadMoreRef = useRef<HTMLDivElement | null>(null)
  const [deleting, setDeleting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [copied, copiedNote] = useDisclosure()
  const [currency] = useCurrency()
  const binderSort = useBinderSort()

  useEffect(() => {
    getJson('/api/binders')
      .then((all) => setOthers(all.filter((b) => b.id !== initial.id)))
      .catch(() => setOthers([]))
  }, [initial.id])

  const allGroups = useMemo(
    () => sortGroups(groupCopies(binder.cards), binderSort.sort, binderSort.descending, currency),
    [binder.cards, binderSort.sort, binderSort.descending, currency],
  )
  const trimmedQuery = query.trim().toLowerCase()
  const groups = useMemo(() => {
    if (!trimmedQuery) return allGroups
    return allGroups.filter((g) => {
      const c = g.copies[0]
      return (
        c.card.name.toLowerCase().includes(trimmedQuery) ||
        c.card.setName.toLowerCase().includes(trimmedQuery) ||
        c.card.setCode.toLowerCase().includes(trimmedQuery) ||
        c.card.collectorNumber.toLowerCase().includes(trimmedQuery) ||
        (c.notes?.toLowerCase().includes(trimmedQuery) ?? false)
      )
    })
  }, [allGroups, trimmedQuery])
  const visibleGroups = useMemo(() => groups.slice(0, visibleCount), [groups, visibleCount])
  const hasMore = visibleCount < groups.length

  useEffect(() => {
    setVisibleCount(PAGE_SIZE)
  }, [trimmedQuery, binderSort.sort, binderSort.descending])

  useEffect(() => {
    if (view !== 'cards' || !hasMore) return
    const node = loadMoreRef.current
    if (!node || typeof IntersectionObserver === 'undefined') return
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) {
          setVisibleCount((n) => Math.min(n + PAGE_SIZE, groups.length))
        }
      },
      { rootMargin: '400px 0px' },
    )
    observer.observe(node)
    return () => observer.disconnect()
  }, [view, hasMore, groups.length])

  const handleSelect = useCallback((key: string, on: boolean) => {
    setSelected((s) => {
      const next = new Set(s)
      if (on) next.add(key)
      else next.delete(key)
      return next
    })
  }, [])
  const handleOpen = useCallback((group: CardGroup) => setEditing({ kind: 'edit', group }), [])

  const activeSort = binderSortings.find((s) => s.value === binderSort.sort)!
  const url = `/api/binders/${binder.id}` as const

  // Every change saves straight away and returns the binder as it now is. One at a time: each waits for the one
  // before (quick adds can come faster than the API answers), so responses can't arrive out of order and show an
  // older binder.
  const queue = useRef<Promise<unknown>>(Promise.resolve())
  function enqueue<T>(task: () => Promise<T>): Promise<T> {
    const next = queue.current.then(task)
    queue.current = next.catch(() => {}) // a failed change doesn't stop the ones after it
    return next
  }
  // A change from the page: its failure shows above the cards. (The panel shows its own, so it enqueues directly.)
  function run(action: () => Promise<BinderDetail>): Promise<boolean> {
    return enqueue(async () => {
      setBusy(true)
      setError(null)
      try {
        setBinder(await action())
        return true
      } catch (e) {
        setError(failure(e))
        return false
      } finally {
        setBusy(false)
      }
    })
  }

  // Copies moved out, then back on Undo (they keep their ids). This binder reloads afterwards.
  async function move(ids: string[], to: string, name: string) {
    if (!(await run(() => sendJson('POST', `${url}/cards/move`, { cardIds: ids, toBinderId: to })))) return false
    const target = others.find((o) => o.id === to)?.name ?? 'the other binder'
    showToast({
      message: `Moved ${name} to ${target}`,
      undo: () =>
        void run(async () => {
          await sendJson('POST', `/api/binders/${to}/cards/move`, { cardIds: ids, toBinderId: binder.id })
          return getJson(`/api/binders/${binder.id}`)
        }),
    })
    return true
  }

  // Removed copies come back as they were on Undo (with new ids). A row's copies are alike, so each row goes back as
  // one line, split at the API's 100 copies a line.
  async function remove(rows: CardGroup[]) {
    const ids = rows.flatMap((g) => g.copies.map((c) => c.id))
    if (!(await run(() => sendJson('POST', `${url}/cards/remove`, { cardIds: ids })))) return false
    const cards = rows.flatMap(({ copies }) => {
      const { scryfallId, finish, condition, language, notes, purchasePrice, purchaseCurrency } = copies[0]
      const card = { scryfallId, finish, condition, language, notes, purchasePrice, purchaseCurrency }
      return Array.from({ length: Math.ceil(copies.length / 100) }, (_, i) => ({ card, copies: Math.min(100, copies.length - i * 100) }))
    })
    showToast({
      message: rows.length === 1 ? `Removed ${rows[0].copies[0].card.name}` : `Removed ${ids.length} cards`,
      undo: () => void run(async () => (await sendJson('POST', `${url}/cards/batch`, { cards })).binder),
    })
    return true
  }

  // A row's copies changed together: fewer copies drop the last ones, more add alike ones.
  async function saveGroup(group: CardGroup, values: PanelValues) {
    const copies = group.copies
    const first = copies[0]
    const card = toRequest(values)
    const same =
      card.scryfallId === first.scryfallId &&
      card.finish === first.finish &&
      card.condition === first.condition &&
      card.language === first.language &&
      card.notes === (first.notes ?? '') &&
      card.purchasePrice === (first.purchasePrice ?? null) &&
      card.purchaseCurrency === (first.purchaseCurrency ?? null)
    await enqueue(async () => {
      let latest: BinderDetail | undefined
      try {
        const drop = copies.slice(values.copies)
        if (drop.length > 0) latest = await sendJson('POST', `${url}/cards/remove`, { cardIds: drop.map((c) => c.id) })
        if (!same) for (const c of copies.slice(0, values.copies)) latest = await sendJson('PUT', `${url}/cards/${c.id}`, card)
        if (values.copies > copies.length) latest = await sendJson('POST', `${url}/cards`, { card, copies: values.copies - copies.length })
      } finally {
        if (latest) setBinder(latest) // what did save shows, even when a later request failed
      }
    })
    setEditing(null)
  }

  // How quick-added cards go in: the condition and language set on the Account page (as the app's Preferences),
  // and Foil and "Pick printing & notes" kept for this visit, so a stack of cards from the same box goes in fast.
  const [condition] = useDefaultCondition()
  const [language] = useDefaultLanguage()
  const [addAs, setAddAs] = useState({ foil: false, detailed: false })
  async function quickAdd(scryfallId: string, copies: number) {
    let card: CardDetail
    try {
      card = await getJson(`/api/cards/${scryfallId}`)
    } catch {
      setError("That card didn't load. Try again.")
      return
    }
    const finishes = card.finishes
    // Foil asked for: the printing's foil (or etched) finish; otherwise its normal one, if it has one.
    const finish: Finish = addAs.foil
      ? (finishes.find((f) => f !== 'nonfoil') ?? finishes[0])
      : finishes.includes('nonfoil')
        ? 'nonfoil'
        : finishes[0]
    const deckCard = toDeckCard(card)
    const market = entryPrice({ finish, card: deckCard }, currency)
    const purchasePrice = market !== null ? Number(market.toFixed(2)) : null
    const purchaseCurrency = purchasePrice !== null ? currency : null
    const values: PanelValues = { card: deckCard, finish, condition, language, notes: '', purchasePrice, purchaseCurrency, copies }
    if (addAs.detailed) {
      setEditing({ kind: 'add', values })
      return
    }
    if (await run(() => sendJson('POST', `${url}/cards`, { card: toRequest(values), copies }))) {
      const added = `Added ${copies > 1 ? `${copies}× ` : ''}${card.name}`
      // Foil asked for, but this printing isn't made in foil: say what went in instead.
      showToast({ message: addAs.foil && finish === 'nonfoil' ? `${added} as Normal: this printing isn't made in foil.` : `${added}.` })
    }
  }

  const selectedGroups = useMemo(() => allGroups.filter((g) => selected.has(g.key)), [allGroups, selected])
  const selectedIds = useMemo(() => selectedGroups.flatMap((g) => g.copies.map((c) => c.id)), [selectedGroups])
  const cover = binder.cards[0]?.card
  const count = binder.cards.length
  const value = useMemo(() => binder.cards.reduce((sum, c) => sum + (entryPrice(c, currency) ?? 0), 0), [binder.cards, currency])
  const pnl = useMemo(() => binderProfitSummary(binder.cards, currency), [binder.cards, currency])
  const pnlPercent = pnl.costBasis > 0 ? (pnl.profit / pnl.costBasis) * 100 : null
  const publicPath = `/binder/${binder.id}`
  // The row being edited as it is now (a save or Undo may have changed the binder); gone once it's removed.
  const editedGroup = editing?.kind === 'edit' ? allGroups.find((g) => g.key === editing.group.key) : undefined
  const targets = others.map((o) => ({ value: o.id, label: o.name }))

  return (
    <>
      <ArtHeader art={cover?.artCrop ?? cover?.image}>
        <div className={classes.hero}>
          <div className={classes.heroText}>
            <Anchor component={Link} to="/collection" size="sm" c="dark.1">
              Collection
            </Anchor>
            <EditableTitle
              name={binder.name}
              label="Binder name"
              renameLabel="Rename binder"
              onRename={(name) => run(() => sendJson('PUT', url, { name }))}
            />
            <Group gap="md" mt="sm" className={classes.facts}>
              {binder.isPublic && (
                <Badge variant="light" size="lg">
                  Public
                </Badge>
              )}
              {binder.isSelling && (
                <Badge variant="gradient" size="lg">
                  Selling
                </Badge>
              )}
              <span data-testid="binder-count">
                {count} {count === 1 ? 'card' : 'cards'}
              </span>
              <span data-testid="binder-value">≈ {formatPrice(value, currency)}</span>
              {pnl.tracked > 0 && (
                <Badge
                  size="sm"
                  variant="light"
                  color={pnl.profit >= 0 ? 'teal' : 'red'}
                  title={`Paid ${formatPrice(pnl.costBasis, currency)} across ${pnl.tracked} tracked ${pnl.tracked === 1 ? 'card' : 'cards'}`}
                >
                  {signed(pnl.profit, currency)}
                  {pnlPercent !== null ? ` (${pnlPercent >= 0 ? '+' : ''}${pnlPercent.toFixed(1)}%)` : ''} · {pnl.tracked} tracked
                </Badge>
              )}
            </Group>
          </div>
          <div className={classes.heroActions}>
            <Group gap="sm" className={classes.switches}>
              <Switch
                label="Public"
                description="Anyone with the link can see it"
                checked={binder.isPublic}
                disabled={busy}
                onChange={(e) => {
                  const isPublic = e.currentTarget.checked
                  run(() => sendJson('PUT', url, { isPublic }))
                }}
              />
              <Switch
                label="Selling"
                description="Marks the cards as for sale"
                checked={binder.isSelling}
                disabled={busy}
                onChange={(e) => {
                  const isSelling = e.currentTarget.checked
                  run(() => sendJson('PUT', url, { isSelling }))
                }}
              />
            </Group>
            <Group gap="xs" wrap="nowrap">
              {binder.isPublic && (
                <>
                  <Button
                    variant="default"
                    leftSection={<Icon name="content_copy" size={16} />}
                    onClick={() => {
                      navigator.clipboard?.writeText(new URL(publicPath, window.location.origin).href).catch(() => {})
                      copiedNote.open()
                      setTimeout(copiedNote.close, 2000)
                    }}
                  >
                    {copied ? 'Link copied' : 'Copy link'}
                  </Button>
                  <Button component={Link} to={publicPath} variant="subtle" leftSection={<Icon name="open_in_new" size={16} />}>
                    Public page
                  </Button>
                </>
              )}
              <Menu position="bottom-end" withinPortal>
                <Menu.Target>
                  <ActionIcon variant="default" size="lg" aria-label="Binder actions">
                    <Icon name="more_horiz" size={18} />
                  </ActionIcon>
                </Menu.Target>
                <Menu.Dropdown>
                  <Menu.Item component="a" href={`${url}/export`} download leftSection={<Icon name="download" size={16} />}>
                    Export CSV
                  </Menu.Item>
                  <Menu.Divider />
                  <Menu.Item color="danger" leftSection={<Icon name="delete" size={16} />} onClick={() => setDeleting(true)}>
                    Delete binder
                  </Menu.Item>
                </Menu.Dropdown>
              </Menu>
            </Group>
          </div>
        </div>
      </ArtHeader>

      <Container size="lg">
        {error && (
          <Alert color="danger" role="alert" mb="lg" withCloseButton onClose={() => setError(null)}>
            {error}
          </Alert>
        )}

        {/* Quick add: the card goes straight in with these details; opening its row changes it afterwards. */}
        <div className={classes.addBar} role="group" aria-label="Add cards">
          <div className={classes.search}>
            <CardPicker label="Add a card" placeholder={'Add a card: type "4 sol ring" for four copies'} onPick={quickAdd} />
          </div>
          <Group gap="xs" wrap="nowrap" className={classes.addAs}>
            {/* What they go in as, and where that's set. */}
            <Anchor component={Link} to="/account" size="sm" c="dimmed" title="Change on the Account page">
              {conditions.find((c) => c.value === condition)?.label} · {languages.find((l) => l.value === language)?.label}
            </Anchor>
            <Chip checked={addAs.foil} onChange={(foil) => setAddAs((a) => ({ ...a, foil }))} size="md">
              Foil
            </Chip>
            <Chip checked={addAs.detailed} onChange={(detailed) => setAddAs((a) => ({ ...a, detailed }))} size="md">
              Pick printing & notes
            </Chip>
          </Group>
        </div>

        <Group mb="md" justify="space-between" wrap="wrap" gap="sm">
          <Group gap="sm" wrap="wrap">
            <SegmentedControl
              aria-label="View"
              size="xs"
              value={view}
              onChange={(v) => {
                setView(v as typeof view)
                setSelected(new Set())
              }}
              data={[
                { label: 'Cards', value: 'cards' },
                { label: 'Text', value: 'text' },
              ]}
            />
            {view === 'cards' && trimmedQuery && (
              <Text size="xs" c="dimmed">
                {groups.length} {groups.length === 1 ? 'match' : 'matches'}
              </Text>
            )}
          </Group>
          {view === 'cards' && allGroups.length > 0 && (
            <Group gap="xs" wrap="wrap" className={classes.listControls}>
              <TextInput
                size="xs"
                className={classes.filterInput}
                aria-label="Search this binder"
                placeholder="Filter cards by name, set or notes…"
                leftSection={<Icon name="search" size={14} />}
                rightSection={
                  query ? <CloseButton size="xs" aria-label="Clear search" onClick={() => setQuery('')} /> : null
                }
                value={query}
                onChange={(e) => setQuery(e.currentTarget.value)}
              />
              {groups.length > 1 && (
                <Group gap={4} wrap="nowrap">
                  <Menu position="bottom-end" withinPortal>
                    <Menu.Target>
                      <Button
                        variant="subtle"
                        color="gray"
                        size="xs"
                        aria-label={`Sort by ${activeSort.label.toLowerCase()}`}
                        leftSection={<Icon name="sort" size={16} />}
                        rightSection={<Icon name="keyboard_arrow_down" size={14} />}
                      >
                        {activeSort.label}
                      </Button>
                    </Menu.Target>
                    <Menu.Dropdown>
                      <Menu.Label>Sort by</Menu.Label>
                      {binderSortings.map((s) => (
                        <Menu.Item
                          key={s.value}
                          leftSection={s.value === binderSort.sort ? <Icon name="check" size={14} /> : <span style={{ width: 14, display: 'inline-block' }} />}
                          onClick={() => binderSort.setSort(s.value)}
                        >
                          {s.label}
                        </Menu.Item>
                      ))}
                    </Menu.Dropdown>
                  </Menu>
                  <ActionIcon
                    variant="subtle"
                    color="gray"
                    size="sm"
                    aria-label={`Order: ${binderSort.descending ? activeSort.descending : activeSort.ascending}. Reverse`}
                    title={binderSort.descending ? activeSort.descending : activeSort.ascending}
                    onClick={binderSort.reverse}
                  >
                    <Icon name={binderSort.descending ? 'arrow_downward' : 'arrow_upward'} size={16} />
                  </ActionIcon>
                </Group>
              )}
            </Group>
          )}
        </Group>

        {view === 'text' ? (
          <BinderTextEditor binder={binder} condition={condition} language={language} run={run} />
        ) : allGroups.length === 0 ? (
          <EmptyState title="This binder is empty">
            Search for a card above to add it, with its printing, finish, condition and language.
          </EmptyState>
        ) : groups.length === 0 ? (
          <EmptyState
            title="No matching cards"
            action={
              <Button variant="default" size="sm" onClick={() => setQuery('')}>
                Clear search
              </Button>
            }
          >
            No cards in this binder match "{query.trim()}".
          </EmptyState>
        ) : (
          <>
            <ul className={classes.rows} aria-label="Cards" data-selecting={selectedIds.length > 0 || undefined}>
              {visibleGroups.map((group) => (
                <CopyRow
                  key={group.key}
                  group={group}
                  selected={selected.has(group.key)}
                  onSelect={handleSelect}
                  onOpen={handleOpen}
                />
              ))}
            </ul>
            {hasMore && (
              <div ref={loadMoreRef} className={classes.loadMore}>
                <Button variant="default" size="sm" onClick={() => setVisibleCount((n) => Math.min(n + PAGE_SIZE, groups.length))}>
                  Show more ({groups.length - visibleGroups.length} remaining)
                </Button>
              </div>
            )}
          </>
        )}
      </Container>

      {/* The app's selection bar, at the bottom of the screen (over the phone's tab bar): Move N, Remove N. */}
      {selectedIds.length > 0 && (
        <div className={classes.selection} role="region" aria-label="Selection" data-selection-bar>
          <Text fw={600} className={classes.selectionCount}>
            {selectedIds.length} {selectedIds.length === 1 ? 'card' : 'cards'} selected
          </Text>
          <Menu position="top-end" withinPortal>
            <Menu.Target>
              <Button
                variant="default"
                leftSection={<Icon name="drive_file_move" size={18} />}
                disabled={others.length === 0 || busy}
                title={others.length === 0 ? 'Make another binder to move cards to' : undefined}
              >
                Move {selectedIds.length}
              </Button>
            </Menu.Target>
            <Menu.Dropdown mah={320} style={{ overflowY: 'auto', overscrollBehavior: 'contain' }}>
              <Menu.Label>Move to</Menu.Label>
              {others.map((o) => (
                <Menu.Item
                  key={o.id}
                  leftSection={<Icon name="collections_bookmark" size={16} />}
                  onClick={async () => {
                    const n = selectedIds.length
                    if (await move(selectedIds, o.id, `${n} ${n === 1 ? 'card' : 'cards'}`)) setSelected(new Set())
                  }}
                >
                  {o.name}
                </Menu.Item>
              ))}
            </Menu.Dropdown>
          </Menu>
          <Button
            variant="default"
            leftSection={<Icon name="delete" size={18} />}
            disabled={busy}
            onClick={async () => {
              if (await remove(selectedGroups)) setSelected(new Set())
            }}
          >
            Remove {selectedIds.length}
          </Button>
          <CloseButton aria-label="Clear the selection" icon={<Icon name="close" size={20} />} onClick={() => setSelected(new Set())} />
        </div>
      )}

      {editedGroup && (
        <CardPanel
          key={editedGroup.key}
          initial={{
            card: editedGroup.copies[0].card,
            copies: editedGroup.copies.length,
            finish: editedGroup.copies[0].finish,
            condition: editedGroup.copies[0].condition,
            language: editedGroup.copies[0].language,
            notes: editedGroup.copies[0].notes ?? '',
            purchasePrice: editedGroup.copies[0].purchasePrice ?? null,
            purchaseCurrency: editedGroup.copies[0].purchaseCurrency ?? null,
          }}
          maxCopies={() => editedGroup.copies.length + 100} // never fewer than it has; the API adds 100 at a time
          removeLabel="Remove from binder"
          moveTo={targets}
          onSave={(values) => saveGroup(editedGroup, values)}
          onMove={async (to) => {
            const ids = editedGroup.copies.map((c) => c.id)
            if (await move(ids, to, editedGroup.copies[0].card.name)) setEditing(null)
          }}
          onRemove={() => {
            setEditing(null)
            void remove([editedGroup])
          }}
          onClose={() => setEditing(null)}
        />
      )}
      {editing?.kind === 'add' && (
        <CardPanel
          initial={editing.values}
          saveLabel="Add to binder"
          maxCopies={() => 100}
          onSave={async (values) => {
            await enqueue(async () => setBinder(await sendJson('POST', `${url}/cards`, { card: toRequest(values), copies: values.copies })))
            setEditing(null)
          }}
          onClose={() => setEditing(null)}
        />
      )}

      {/* Deleting a binder can't be undone, so it asks first. */}
      <Modal opened={deleting} onClose={() => setDeleting(false)} title={`Delete ${binder.name}?`} centered>
        <Stack gap="md">
          <Text>This permanently deletes the binder and the {count === 1 ? 'card' : `${count} cards`} in it. It can't be undone.</Text>
          <Group justify="flex-end">
            <Button variant="default" onClick={() => setDeleting(false)}>
              Keep binder
            </Button>
            <Button
              color="danger"
              loading={busy}
              onClick={async () => {
                setBusy(true)
                try {
                  await sendJson('DELETE', url)
                  navigate('/collection', { replace: true })
                } catch {
                  setDeleting(false)
                  setError("The binder wasn't deleted. Try again.")
                  setBusy(false)
                }
              }}
            >
              Delete binder
            </Button>
          </Group>
        </Stack>
      </Modal>
    </>
  )
}

export default function BinderPage() {
  const { id } = useParams()
  const { account } = useAuth()
  const location = useLocation()
  // undefined while loading; null when there's no such binder of this user's; 'signed-out' on a 401; 'failed' otherwise.
  const [binder, setBinder] = useState<BinderDetail | null | 'signed-out' | 'failed'>()

  useEffect(() => {
    if (!account) return
    let current = true
    getJson(`/api/binders/${id}`)
      .then((b) => current && setBinder(b))
      .catch((e) => {
        if (!current) return
        const status = e instanceof ApiError ? e.status : 0
        setBinder(status === 404 ? null : status === 401 ? 'signed-out' : 'failed')
      })
    return () => {
      current = false
    }
  }, [id, account])

  if (account === undefined) return null
  if (account === null || binder === 'signed-out') {
    return <Navigate to={`/login?returnTo=${encodeURIComponent(location.pathname)}`} replace />
  }
  if (binder === undefined) {
    return (
      <Container size="lg" py="xl" aria-busy="true">
        <Skeleton height={48} width="50%" mb="xl" />
        <Skeleton height={300} />
      </Container>
    )
  }
  if (binder === 'failed') {
    return (
      <Container size="lg" py="xl">
        <Alert color="danger" title="Your binder didn't load" role="alert">
          Deckino didn't respond. Reload the page to try again.
        </Alert>
      </Container>
    )
  }
  if (binder === null) {
    return (
      <Container size="lg" py="xl">
        <Alert color="danger" title="Binder not found" role="alert">
          No binder of yours has this address. <Anchor component={Link} to="/collection">See your collection</Anchor>.
        </Alert>
      </Container>
    )
  }
  return <BinderEditor key={binder.id} initial={binder} />
}
