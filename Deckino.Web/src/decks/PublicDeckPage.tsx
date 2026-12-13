import { ActionIcon, Alert, Badge, Button, Container, Group, Menu, SegmentedControl, Skeleton, Stack, Text, Title } from '@mantine/core'
import { useMediaQuery } from '@mantine/hooks'
import { useEffect, useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router'
import { ApiError, getJson, sendJson } from '../api'
import { useAuth } from '../account/auth'
import { ArtHeader } from '../components/ArtHeader'
import { formatPrice, useCurrency } from '../components/currency'
import { ManaSymbols } from '../components/ManaSymbols'
import { countCards, deckLook, deckText, entryPrice, formatLabel, gameChangerCount, sectionLabel, toRequest, type DeckDetail, type PublicDeck } from './deck'
import { DeckHero, DeckJumps, DeckOrderMenu, DeckSection, LegalityAlert, useDeckOrder } from './DeckParts'
import { sticky, useStuck } from '../components/sticky'
import { DeckGallery, DeckTokens, GallerySizeControl, useDeckTokens, useGallerySize } from './DeckGallery'
import { DeckStacks } from './DeckStacks'
import { DeckStatsLine } from './DeckStats'
import { TextStyleBar, textStyleHint, useTextStyle } from './DeckTextEditor'
import classes from './DeckPage.module.css'
import { Icon } from '../components/Icon'
import { UserAvatar } from '../components/UserAvatar'
import { Playtest } from '../goldfish/Playtest'

// "Copy to my decks": the same cards, as a new private deck of the visitor's own.
function CopyDeck({ deck, size }: { deck: DeckDetail; size?: 'xs' | 'sm' }) {
  const { account } = useAuth()
  const navigate = useNavigate()
  const [copying, setCopying] = useState(false)
  const [error, setError] = useState(false)
  if (account === undefined) return null
  if (account === null) {
    return (
      <Button
        component={Link}
        to={`/login?returnTo=${encodeURIComponent(`/deck/${deck.id}`)}`}
        variant="gradient"
        size={size}
        px={size === 'xs' ? 'sm' : undefined}
        aria-label="Log in to copy this deck"
        leftSection={<Icon name="library_add" size={size === 'xs' ? 15 : 18} />}
        style={size === 'xs' ? { flex: 1, minWidth: 0 } : undefined}
      >
        {size === 'xs' ? 'Log in to copy' : 'Log in to copy this deck'}
      </Button>
    )
  }
  async function copy() {
    setCopying(true)
    setError(false)
    try {
      const name = `${deck.name} (copy)`.slice(0, 100)
      const created = await sendJson('POST', '/api/decks', toRequest({ ...deck, name }))
      navigate(`/decks/${created.id}`)
    } catch {
      setError(true)
      setCopying(false)
    }
  }
  return (
    <>
      <Button
        variant="gradient"
        size={size}
        px={size === 'xs' ? 'sm' : undefined}
        leftSection={<Icon name="library_add" size={size === 'xs' ? 15 : 18} />}
        style={size === 'xs' ? { flex: 1, minWidth: 0 } : undefined}
        loading={copying}
        onClick={copy}
      >
        Copy to my decks
      </Button>
      {error && (
        <Text size="sm" c="danger" role="alert">
          The deck wasn't copied. Try again.
        </Text>
      )}
    </>
  )
}

// The decklist as text on the clipboard, in the layout Arena, MTGO and the other deck builders read.
async function copyDecklistToClipboard(deckId: string) {
  const text = fetch(`/api/public/decks/${deckId}/export`).then((r) => (r.ok ? r.text() : Promise.reject(new Error(String(r.status)))))
  // Safari only allows a clipboard write started by the click itself, so the list goes in as a promise for it
  // (ClipboardItem); browsers without it copy once the text has loaded.
  if (typeof ClipboardItem !== 'undefined') {
    await navigator.clipboard.write([new ClipboardItem({ 'text/plain': text.then((t) => new Blob([t], { type: 'text/plain' })) })])
  } else {
    await navigator.clipboard.writeText(await text)
  }
}

function CopyDecklist({ deckId }: { deckId: string }) {
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle')
  async function copy() {
    try {
      await copyDecklistToClipboard(deckId)
      setState('copied')
      setTimeout(() => setState('idle'), 2000)
    } catch {
      setState('failed')
    }
  }
  return (
    <Button variant="default" leftSection={state === 'copied' ? <Icon name="check" size={16} /> : <Icon name="content_paste" size={16} />} onClick={copy}>
      {state === 'copied' ? 'Decklist copied' : state === 'failed' ? "Couldn't copy: try again" : 'Copy decklist'}
    </Button>
  )
}

function MoreExportMenu({ deckId }: { deckId: string }) {
  const [copied, setCopied] = useState(false)
  async function copy() {
    try {
      await copyDecklistToClipboard(deckId)
      setCopied(true)
      setTimeout(() => setCopied(false), 2000)
    } catch {
      // ignore clipboard errors in menu
    }
  }
  return (
    <Menu position="bottom-end" withinPortal>
      <Menu.Target>
        <ActionIcon variant="default" size="sm" radius="xl" aria-label="More deck actions">
          <Icon name="more_horiz" size={16} />
        </ActionIcon>
      </Menu.Target>
      <Menu.Dropdown>
        <Menu.Item leftSection={<Icon name={copied ? 'check' : 'content_paste'} size={16} />} onClick={copy}>
          {copied ? 'Decklist copied' : 'Copy decklist'}
        </Menu.Item>
        <Menu.Item component="a" href={`/api/public/decks/${deckId}/export`} download leftSection={<Icon name="download" size={16} />}>
          Download
        </Menu.Item>
      </Menu.Dropdown>
    </Menu>
  )
}

// A public deck, for anyone with the link or from search: read-only, with value and legality.
export default function PublicDeckPage() {
  const { id } = useParams()
  const { account } = useAuth()
  // undefined while loading; null when it doesn't exist or isn't public; 'failed' when the API didn't answer.
  const [found, setFound] = useState<PublicDeck | null | 'failed'>()
  const [currency] = useCurrency()
  const [gallerySize, setGallerySize] = useGallerySize()
  const deckOrder = useDeckOrder(currency)
  const { order } = deckOrder
  const [view, setView] = useState<'list' | 'gallery' | 'stacks' | 'text'>('gallery')
  const [textStyle, setTextStyle] = useTextStyle()
  const [bar, stuck] = useStuck<HTMLDivElement>()
  const phone = useMediaQuery('(max-width: 36em)')
  const tokens = useDeckTokens(found && found !== 'failed' ? found.deck : undefined)

  useEffect(() => {
    let current = true
    getJson(`/api/public/decks/${id}`)
      .then((d) => current && setFound(d))
      .catch((e) => current && setFound(e instanceof ApiError && e.status === 404 ? null : 'failed'))
    return () => {
      current = false
    }
  }, [id])

  if (found === undefined) {
    return (
      <Container size="lg" py="xl" aria-busy="true">
        <Skeleton height={48} width="50%" mb="xl" />
        <Skeleton height={300} />
      </Container>
    )
  }
  if (found === null || found === 'failed') {
    return (
      <Container size="lg" py="xl">
        <Alert color="danger" role="alert" title={found === null ? 'Deck not found' : "This deck didn't load"}>
          {found === null
            ? "There's no public deck at this address. Its owner may have made it private."
            : "Deckino didn't respond. Reload the page to try again."}
        </Alert>
      </Container>
    )
  }

  const { deck, owner, ownerAvatarUrl, ownerAvatarCrop, legality } = found
  const look = deckLook(deck)
  const all = [...deck.commander, ...deck.mainboard, ...deck.sideboard]
  const value = all.reduce((sum, e) => sum + (entryPrice(e, currency) ?? 0) * e.quantity, 0)
  const cardCount = countCards(deck.commander) + countCards(deck.mainboard)
  const gameChangers = deck.format === 'commander' ? gameChangerCount(deck) : 0
  const sections = (['commander', 'mainboard', 'sideboard'] as const).filter((s) => deck[s].length > 0)
  const isOwner = account?.username === owner

  return (
    <>
      <ArtHeader art={look.cover}>
        <DeckHero
          card={deck.commander[0]}
          actions={
            phone ? (
              <Group gap={6} wrap="nowrap" style={{ width: '100%' }}>
                <Playtest deck={deck} storageKey={`deck:${deck.id}`} href={`/deck/${deck.id}`} size="xs" />
                {!isOwner && <CopyDeck deck={deck} size="xs" />}
                <MoreExportMenu deckId={deck.id} />
              </Group>
            ) : (
              <Group gap="sm">
                <Playtest deck={deck} storageKey={`deck:${deck.id}`} href={`/deck/${deck.id}`} />
                <CopyDecklist deckId={deck.id} />
                <Button component="a" href={`/api/public/decks/${deck.id}/export`} download variant="subtle" color="gray" leftSection={<Icon name="download" size={16} />}>
                  Download
                </Button>
                {!isOwner && <CopyDeck deck={deck} />}
              </Group>
            )
          }
        >
          <Title order={1} className={classes.title}>
            {deck.name}
          </Title>
          <Group gap="md" mt="sm" className={classes.facts}>
            <Group gap={6} wrap="nowrap">
              {ownerAvatarUrl && <UserAvatar username={owner} avatarUrl={ownerAvatarUrl} crop={ownerAvatarCrop} size="xs" />}
              <span>by {owner}</span>
            </Group>
            <Badge variant="light" size="lg">
              {formatLabel(deck.format)}
            </Badge>
            {look.colors.length > 0 && (
              <span className={classes.pips} aria-label={`Colours: ${look.colors.join('')}`}>
                <ManaSymbols text={look.colors.map((c) => `{${c}}`).join('')} />
              </span>
            )}
            <span data-testid="deck-count">
              {cardCount} {cardCount === 1 ? 'card' : 'cards'}
              {deck.sideboard.length > 0 && ` + ${countCards(deck.sideboard)} ${sectionLabel('sideboard', deck.format).toLowerCase()}`}
            </span>
            <span data-testid="deck-value">≈ {formatPrice(value, currency)}</span>
            {gameChangers > 0 && (
              <Badge size="sm" color="warning" variant="light" leftSection={<Icon name="diamond" size={12} />}>
                {gameChangers} {gameChangers === 1 ? 'Game Changer' : 'Game Changers'}
              </Badge>
            )}
          </Group>
          {deck.format !== 'casual' && (
            <Group mt={phone ? 'xs' : 'md'}>
              <LegalityAlert format={deck.format} warnings={legality} />
            </Group>
          )}
        </DeckHero>
      </ArtHeader>

      <Container size="lg">
        {isOwner && (
          <Text size="sm" c="dimmed" mb="md">
            This is your deck as others see it. <Link to={`/decks/${deck.id}`}>Edit it</Link>.
          </Text>
        )}

        <DeckStatsLine deck={deck} />

        {/* The view and the jumps stay under the header while the deck scrolls. */}
        <div ref={bar} className={`${sticky} ${classes.toolbar}`} data-stuck={stuck || undefined}>
          <Group gap="sm" className={classes.viewGroup}>
            <SegmentedControl
              aria-label="View"
              size="xs"
              value={view}
              onChange={(v) => setView(v as typeof view)}
              data={[
                { label: 'Gallery', value: 'gallery' },
                { label: 'Stacks', value: 'stacks' },
                { label: 'List', value: 'list' },
                { label: 'Text', value: 'text' },
              ]}
            />
            {view !== 'text' && <DeckOrderMenu {...deckOrder} />}
            {view === 'gallery' && <GallerySizeControl size={gallerySize} onChange={setGallerySize} />}
          </Group>
          {view !== 'text' && <DeckJumps deck={deck} format={deck.format} order={order} tokens={tokens.length} />}
        </div>

        {/* The decklist to read or copy, in the layout of the site it's going to. */}
        {view === 'text' ? (
          <Stack gap="md" mb="xl">
            <TextStyleBar style={textStyle} onChange={setTextStyle} text={deckText(deck, textStyle)} />
            {textStyle !== 'deckino' && <Text size="sm" c="dimmed">{textStyleHint(textStyle)}</Text>}
            <pre className={classes.textList} aria-label="Decklist">
              {deckText(deck, textStyle)}
            </pre>
          </Stack>
        ) : sections.map((name) => (
          <DeckSection
            key={name}
            name={name}
            format={deck.format}
            entries={deck[name]}
            stacks={
              view === 'stacks' ? (
                <DeckStacks section={name} entries={deck[name]} order={order} />
              ) : view === 'gallery' ? (
                <DeckGallery section={name} format={deck.format} entries={deck[name]} order={order} size={gallerySize} />
              ) : undefined
            }
            order={order}
          />
        ))}
        {view !== 'text' && <DeckTokens tokens={tokens} currency={currency} size={gallerySize} />}
      </Container>
    </>
  )
}
