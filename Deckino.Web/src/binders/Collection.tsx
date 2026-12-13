import { ActionIcon, Alert, Button, CloseButton, Container, Group, Menu, Modal, Skeleton, Stack, Text, TextInput } from '@mantine/core'
import { useForm } from '@mantine/form'
import { useDisclosure } from '@mantine/hooks'
import { useEffect, useRef, useState } from 'react'
import { Link, Navigate, useLocation, useNavigate } from 'react-router'
import { getJson, sendJson } from '../api'
import { useAuth } from '../account/auth'
import { useApiSubmit } from '../account/forms'
import { ArtHeader } from '../components/ArtHeader'
import { CardImage } from '../components/CardImage'
import { formatPrice, signed, useCurrency, type Currency } from '../components/currency'
import { EmptyState } from '../components/EmptyState'
import { Icon } from '../components/Icon'
import { PageTabs } from '../components/PageTabs'
import { PageTitle } from '../components/PageTitle'
import { tileGrid } from '../components/Tile'
import { finishLabels } from '../decks/deck'
import type * as Api from '../generated'
import { Wishlist } from '../wishlist/WishlistPage'
import { AllCards } from './AllCards'
import { BinderTile } from './BinderTile'
import type { BinderSummary } from './binder'
import { CollectionValue } from './CollectionValue'
import classes from './Collection.module.css'

export function NewBinder({ label = 'New binder', variant = 'gradient' }: { label?: string; variant?: 'gradient' | 'default' }) {
  const navigate = useNavigate()
  const [open, dialog] = useDisclosure()
  const form = useForm({
    initialValues: { name: '' },
    validate: { name: (value) => (value.trim() ? null : 'Give the binder a name') },
  })
  const { submit, error, submitting } = useApiSubmit(form)

  return (
    <>
      <Button variant={variant} leftSection={<Icon name="add" size={18} />} onClick={dialog.open}>
        {label}
      </Button>
      <Modal opened={open} onClose={dialog.close} title="New binder" centered>
        <form
          onSubmit={submit(async (values) => {
            const binder = await sendJson('POST', '/api/binders', values)
            navigate(`/binders/${binder.id}`)
          })}
          noValidate
        >
          <Stack gap="md">
            {error && <Alert color="danger" role="alert">{error}</Alert>}
            <TextInput label="Binder name" maxLength={100} data-autofocus {...form.getInputProps('name')} />
            <Group justify="flex-end">
              <Button variant="default" onClick={dialog.close}>
                Cancel
              </Button>
              <Button type="submit" variant="gradient" loading={submitting}>
                Create binder
              </Button>
            </Group>
          </Stack>
        </form>
      </Modal>
    </>
  )
}

// The app's Collection tab: the title and value, then Binders (/collection), All cards (/collection/cards), how your
// cards' prices moved this week (/collection/prices) and the cards you want (/wishlist).
const tabs = [
  { to: '/collection', label: 'Binders' },
  { to: '/collection/cards', label: 'All cards' },
  { to: '/collection/prices', label: 'Prices' },
  { to: '/wishlist', label: 'Wishlist' },
]
export default function Collection() {
  const { account } = useAuth()
  const location = useLocation()
  const path = location.pathname.replace(/\/+$/, '').toLowerCase()
  const tab = path.endsWith('/prices') ? 'prices' : path.endsWith('/cards') ? 'cards' : path.endsWith('/wishlist') ? 'wishlist' : 'binders'
  const [binders, setBinders] = useState<BinderSummary[] | null>()
  const [refresh, setRefresh] = useState(0)
  const [currency] = useCurrency()

  useEffect(() => {
    if (!account) return
    getJson('/api/binders')
      .then(setBinders)
      .catch(() => setBinders(null))
  }, [account, refresh])

  if (account === undefined) return null
  if (account === null) return <Navigate to={`/login?returnTo=${encodeURIComponent(location.pathname)}`} replace />

  const some = binders && binders.length > 0
  return (
    <>
      {/* One row: the title, what the binders are worth (not on Wishlist, which has its own total), the actions. */}
      <ArtHeader>
        <div className={classes.header}>
          <PageTitle>Collection</PageTitle>
          {some && tab !== 'wishlist' && (
            <div className={classes.value}>
              <CollectionValue compact big={tab === 'prices'} currency={currency} cards={binders.reduce((sum, b) => sum + b.cardCount, 0)} />
            </div>
          )}
          <Group gap="sm" className={classes.actions}>
            <Button component={Link} to="/binders/import" variant="default" leftSection={<Icon name="playlist_add" size={18} />}>
              Import
            </Button>
            {some && tab === 'binders' && <NewBinder />}
          </Group>
        </div>
      </ArtHeader>

      <Container size="lg">
        <PageTabs label="Collection" tabs={tabs} />
        {tab === 'prices' ? (
          <Movers key={currency} currency={currency} />
        ) : tab === 'cards' ? (
          <AllCards binders={binders} onChanged={() => setRefresh((n) => n + 1)} />
        ) : tab === 'wishlist' ? (
          <Wishlist />
        ) : (
          <Binders binders={binders} />
        )}
      </Container>
    </>
  )
}

function Binders({ binders }: { binders: BinderSummary[] | null | undefined }) {
  if (binders === undefined) {
    return (
      <div className={tileGrid} aria-busy="true">
        {Array.from({ length: 3 }, (_, i) => (
          <Skeleton key={i} height={180} radius="lg" />
        ))}
      </div>
    )
  }
  if (binders === null) {
    return (
      <Alert color="danger" title="Your binders didn't load" role="alert">
        Deckino didn't respond. Reload the page to try again.
      </Alert>
    )
  }
  return binders.length === 0 ? (
    <EmptyState title="Make your first binder" action={<NewBinder label="New binder" />}>
      A binder holds your cards: one for trades, one per box, whatever suits you.
    </EmptyState>
  ) : (
    <ul className={tileGrid} aria-label="Binders">
      {binders.map((binder) => (
        <li key={binder.id}>
          <BinderTile binder={binder} />
        </li>
      ))}
    </ul>
  )
}

type PriceMover = Api.PriceMover

const moverSortings = [
  { value: 'impact', label: 'Biggest move', ascending: 'Smallest move first', descending: 'Biggest move first', startDescending: true },
  { value: 'change', label: 'Price change', ascending: 'Biggest drop first', descending: 'Biggest gain first', startDescending: true },
  { value: 'percent', label: '% change', ascending: 'Biggest % drop first', descending: 'Biggest % gain first', startDescending: true },
  { value: 'price', label: 'Current price', ascending: 'Lowest first', descending: 'Highest first', startDescending: true },
  { value: 'name', label: 'Name', ascending: 'A–Z', descending: 'Z–A', startDescending: false },
] as const

type MoverSorting = (typeof moverSortings)[number]['value']

// Every card of yours whose price changed this week, filterable and sortable, a page at a time.
function Movers({ currency }: { currency: Currency }) {
  const [movers, setMovers] = useState<PriceMover[]>([])
  const [searchInput, setSearchInput] = useState('')
  const [q, setQ] = useState('')
  const [sort, setSort] = useState<MoverSorting>('impact')
  const [descending, setDescending] = useState(true)
  const [page, setPage] = useState(1)
  const [more, setMore] = useState(false)
  const [state, setState] = useState<'loading' | 'ready' | 'failed'>('loading')
  const [attempt, setAttempt] = useState(0) // a retry of the same page
  const loadMoreRef = useRef<HTMLDivElement | null>(null)
  const activeSort = moverSortings.find((s) => s.value === sort)!

  useEffect(() => {
    const t = setTimeout(() => {
      const next = searchInput.trim()
      if (next !== q) {
        setQ(next)
        setPage(1)
        setMovers([])
        setMore(false)
        setState('loading')
      }
    }, 250)
    return () => clearTimeout(t)
  }, [searchInput, q])

  useEffect(() => {
    let current = true
    const params = new URLSearchParams({
      currency,
      page: String(page),
      sort,
      dir: descending ? 'desc' : 'asc',
    })
    if (q) params.set('q', q)
    getJson(`/api/collection/movers?${params.toString()}`)
      .then((result) => {
        if (!current) return
        setMovers((shown) => (page === 1 ? result.movers : [...shown, ...result.movers]))
        setMore(result.hasMore)
        setState('ready')
      })
      .catch(() => current && setState('failed'))
    return () => {
      current = false
    }
  }, [currency, q, sort, descending, page, attempt])

  useEffect(() => {
    if (!more || state !== 'ready') return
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
  }, [more, state])

  const controls = (
    <div className={classes.moverControls}>
      <TextInput
        className={classes.moverSearch}
        size="sm"
        aria-label="Search price changes"
        placeholder="Search price changes by card or set…"
        leftSection={<Icon name="search" size={16} />}
        rightSection={
          searchInput ? (
            <CloseButton
              size="sm"
              aria-label="Clear search"
              onClick={() => setSearchInput('')}
            />
          ) : null
        }
        value={searchInput}
        onChange={(e) => setSearchInput(e.currentTarget.value)}
      />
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
            {moverSortings.map((s) => (
              <Menu.Item
                key={s.value}
                leftSection={s.value === sort ? <Icon name="check" size={14} /> : <span style={{ width: 14, display: 'inline-block' }} />}
                onClick={() => {
                  setSort(s.value)
                  setDescending(s.startDescending)
                  setPage(1)
                  setMovers([])
                  setMore(false)
                  setState('loading')
                }}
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
          aria-label={`Order: ${descending ? activeSort.descending : activeSort.ascending}. Reverse`}
          title={descending ? activeSort.descending : activeSort.ascending}
          onClick={() => {
            setDescending((d) => !d)
            setPage(1)
            setMovers([])
            setMore(false)
            setState('loading')
          }}
        >
          <Icon name={descending ? 'arrow_downward' : 'arrow_upward'} size={16} />
        </ActionIcon>
      </Group>
    </div>
  )

  if (state === 'loading' && movers.length === 0) {
    return (
      <>
        {controls}
        <Stack gap="xs" aria-busy="true">
          {Array.from({ length: 4 }, (_, i) => (
            <Skeleton key={i} height={56} />
          ))}
        </Stack>
      </>
    )
  }
  if (state === 'failed' && movers.length === 0) {
    return (
      <>
        {controls}
        <Alert color="danger" title="The price changes didn't load" role="alert">
          Deckino didn't respond. Reload the page to try again.
        </Alert>
      </>
    )
  }
  if (movers.length === 0) {
    return (
      <>
        {q ? (
          <>
            {controls}
            <EmptyState
              title="No matching price changes"
              action={
                <Button variant="default" size="sm" onClick={() => setSearchInput('')}>
                  Clear search
                </Button>
              }
            >
              No cards that changed price this week match "{q}".
            </EmptyState>
          </>
        ) : (
          <Text c="dimmed">None of your cards changed price this week.</Text>
        )}
      </>
    )
  }

  return (
    <>
      {controls}
      <Text size="sm" c="dimmed" mb="sm">
        This week's changes to your cards, {descending ? activeSort.descending.toLowerCase() : activeSort.ascending.toLowerCase()}.
      </Text>
      <ul className={classes.movers} aria-label="Price changes">
        {movers.map((m) => (
          <li key={`${m.card.id}:${m.finish}`} aria-label={m.card.name}>
            <Link to={`/cards/${m.card.id}`} className={classes.mover}>
              <CardImage src={m.card.smallImage ?? m.card.image} alt="" lazy className={classes.thumb} />
              <span className={classes.what}>
                <span className={classes.name}>{m.card.name}</span>
                <Text span size="sm" c="dimmed">
                  {[
                    `${m.count > 1 ? `${m.count} × ` : ''}${formatPrice(m.now, currency)}`,
                    m.finish !== 'nonfoil' ? finishLabels[m.finish] : null,
                    m.card.setName,
                  ]
                    .filter(Boolean)
                    .join(' · ')}
                </Text>
              </span>
              <span className={classes.change} data-down={m.change < 0 || undefined}>
                {signed(m.change, currency)}
              </span>
            </Link>
          </li>
        ))}
      </ul>
      {more && (
        <div ref={loadMoreRef}>
          <Button
            variant="default"
            mt="md"
            loading={state === 'loading'}
            onClick={() => {
              setState('loading')
              if (state === 'failed') setAttempt((a) => a + 1)
              else setPage((p) => p + 1)
            }}
          >
            {state === 'failed' ? "Couldn't load more. Try again" : 'Show more'}
          </Button>
        </div>
      )}
    </>
  )
}
