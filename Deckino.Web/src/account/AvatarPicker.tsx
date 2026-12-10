import { Alert, Badge, Button, Group, Modal, Skeleton, Slider, Stack, Text, TextInput, UnstyledButton } from '@mantine/core'
import { useEffect, useRef, useState, type PointerEvent } from 'react'
import { getJson, sendJson } from '../api'
import type { CardSummary, PrintingDetail } from '../cards/api'
import { Icon } from '../components/Icon'
import { UserAvatar } from '../components/UserAvatar'
import type { AvatarCrop } from '../generated'
import { useAuth, type Account } from './auth'
import classes from './AvatarPicker.module.css'

const STAGE_SIZE = 280
const CIRCLE_SIZE = 220
const PAD = (STAGE_SIZE - CIRCLE_SIZE) / 2
const MIN_ZOOM = 1
const MAX_ZOOM = 4

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value))

// Deduplicate a card's printings to one entry per unique artwork (keeping only printings with an art crop).
function uniqueArtworks(printings: PrintingDetail[]): PrintingDetail[] {
  const seen = new Set<string>()
  const result: PrintingDetail[] = []
  for (const p of printings) {
    if (!p.artCrop) continue
    const key = p.illustrationIds[0] ?? p.artCrop
    if (seen.has(key)) continue
    seen.add(key)
    result.push(p)
  }
  return result
}

type CropTarget = {
  scryfallId: string
  artCrop: string
  label: string
  fromArtworks: boolean
}

export function AvatarPicker({
  opened,
  onClose,
  account,
  onSaved,
}: {
  opened: boolean
  onClose: () => void
  account: Account
  onSaved: (removed: boolean) => void
}) {
  const { setAccount } = useAuth()
  const [search, setSearch] = useState('')
  const [cards, setCards] = useState<CardSummary[] | null>()
  const [selectedCard, setSelectedCard] = useState<CardSummary | null>(null)
  const [artworks, setArtworks] = useState<PrintingDetail[] | null>()
  const [cropTarget, setCropTarget] = useState<CropTarget | null>(null)
  const [crop, setCrop] = useState<AvatarCrop>({ x: 0.5, y: 0.5, zoom: 1 })
  const [aspect, setAspect] = useState(626 / 457)
  const [saving, setSaving] = useState(false)
  const [removing, setRemoving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const dragRef = useRef<{ startX: number; startY: number; originX: number; originY: number } | null>(null)
  const stageRef = useRef<HTMLDivElement | null>(null)

  useEffect(() => {
    const el = stageRef.current
    if (!el) return
    const handleWheel = (e: globalThis.WheelEvent) => {
      e.preventDefault()
      const delta = -e.deltaY * 0.0025
      setCrop((prev) => ({
        ...prev,
        zoom: clamp(Math.round((prev.zoom + delta) * 100) / 100, MIN_ZOOM, MAX_ZOOM),
      }))
    }
    el.addEventListener('wheel', handleWheel, { passive: false })
    return () => el.removeEventListener('wheel', handleWheel)
  }, [cropTarget])

  const handleClose = () => {
    setSearch('')
    setSelectedCard(null)
    setArtworks(undefined)
    setCropTarget(null)
    setCrop({ x: 0.5, y: 0.5, zoom: 1 })
    setSaving(false)
    setRemoving(false)
    setError(null)
    onClose()
  }

  // Search cards as the user types (empty query browses popular cards immediately).
  useEffect(() => {
    if (!opened) return
    let current = true
    const q = search.trim()
    const wait = setTimeout(
      () => {
        const request = q ? getJson(`/api/cards?q=${encodeURIComponent(q)}`) : getJson('/api/cards')
        request
          .then((r) => current && setCards(r.cards.filter((c) => Boolean(c.artCrop))))
          .catch(() => current && setCards(null))
      },
      q ? 200 : 0,
    )
    return () => {
      current = false
      clearTimeout(wait)
    }
  }, [opened, search])

  function openCrop(target: CropTarget, initial?: AvatarCrop | null) {
    setError(null)
    setCropTarget(target)
    setCrop(initial ? { x: initial.x, y: initial.y, zoom: initial.zoom } : { x: 0.5, y: 0.5, zoom: 1 })
    setAspect(626 / 457)
  }

  async function saveAvatar(scryfallId: string | null, nextCrop?: AvatarCrop) {
    setError(null)
    if (scryfallId === null) setRemoving(true)
    else setSaving(true)
    try {
      const body =
        scryfallId === null
          ? { scryfallId: null }
          : { scryfallId, x: nextCrop?.x ?? 0.5, y: nextCrop?.y ?? 0.5, zoom: nextCrop?.zoom ?? 1 }
      const updated = await sendJson('PUT', '/api/account/avatar', body)
      setAccount(updated)
      onSaved(scryfallId === null)
      handleClose()
    } catch {
      setError("Couldn't save your profile picture. Try again.")
    } finally {
      setSaving(false)
      setRemoving(false)
    }
  }

  async function pickCard(card: CardSummary) {
    if (saving || removing) return
    setError(null)
    setSelectedCard(card)
    setArtworks(undefined)
    try {
      const printings = await getJson(`/api/cards/${card.id}/printings`)
      const unique = uniqueArtworks(printings)
      if (unique.length <= 1) {
        const chosen = unique[0]
        const id = chosen?.id ?? card.id
        const artCrop = chosen?.artCrop ?? card.artCrop!
        openCrop(
          { scryfallId: id, artCrop, label: card.name, fromArtworks: false },
          account.avatarCardId === id ? account.avatarCrop : null,
        )
      } else {
        setArtworks(unique)
      }
    } catch {
      setArtworks(null)
    }
  }

  const coverW = aspect >= 1 ? CIRCLE_SIZE * aspect : CIRCLE_SIZE
  const coverH = aspect >= 1 ? CIRCLE_SIZE : CIRCLE_SIZE / aspect
  const imgW = coverW * crop.zoom
  const imgH = coverH * crop.zoom
  const imgLeft = PAD + crop.x * (CIRCLE_SIZE - imgW)
  const imgTop = PAD + crop.y * (CIRCLE_SIZE - imgH)

  function onPointerDown(e: PointerEvent<HTMLDivElement>) {
    e.currentTarget.setPointerCapture(e.pointerId)
    dragRef.current = { startX: e.clientX, startY: e.clientY, originX: crop.x, originY: crop.y }
  }

  function onPointerMove(e: PointerEvent<HTMLDivElement>) {
    const drag = dragRef.current
    if (!drag) return
    const dx = e.clientX - drag.startX
    const dy = e.clientY - drag.startY
    const spanX = imgW - CIRCLE_SIZE
    const spanY = imgH - CIRCLE_SIZE
    setCrop((prev) => ({
      ...prev,
      x: spanX > 0.5 ? clamp(drag.originX - dx / spanX, 0, 1) : 0.5,
      y: spanY > 0.5 ? clamp(drag.originY - dy / spanY, 0, 1) : 0.5,
    }))
  }

  function onPointerUp(e: PointerEvent<HTMLDivElement>) {
    if (dragRef.current) {
      e.currentTarget.releasePointerCapture(e.pointerId)
      dragRef.current = null
    }
  }

  const modalTitle = cropTarget
    ? `Position & zoom — ${cropTarget.label}`
    : selectedCard
      ? `Choose artwork — ${selectedCard.name}`
      : 'Choose a profile picture'

  const isModified = Math.abs(crop.x - 0.5) > 0.005 || Math.abs(crop.y - 0.5) > 0.005 || Math.abs(crop.zoom - 1) > 0.005

  return (
    <Modal
      opened={opened}
      onClose={handleClose}
      title={modalTitle}
      size="lg"
      centered
      classNames={{ body: classes.body }}
    >
      <Stack gap="md">
        {error && (
          <Alert color="danger" role="alert">
            {error}
          </Alert>
        )}

        {cropTarget ? (
          <Stack gap="md" align="center">
            <Text size="sm" c="dimmed" ta="center">
              Drag the artwork to position it inside the circle, and use the slider to zoom in.
            </Text>

            <div
              ref={stageRef}
              className={classes.stage}
              style={{ width: STAGE_SIZE, height: STAGE_SIZE }}
              role="application"
              aria-label="Drag to reposition card art"
              onPointerDown={onPointerDown}
              onPointerMove={onPointerMove}
              onPointerUp={onPointerUp}
              onPointerCancel={onPointerUp}
            >
              <img
                src={cropTarget.artCrop}
                alt=""
                draggable={false}
                className={classes.stageImage}
                style={{
                  width: imgW,
                  height: imgH,
                  left: imgLeft,
                  top: imgTop,
                }}
                onLoad={(e) => {
                  const { naturalWidth, naturalHeight } = e.currentTarget
                  if (naturalWidth > 0 && naturalHeight > 0) setAspect(naturalWidth / naturalHeight)
                }}
              />
              <div
                className={classes.stageMask}
                style={{ width: CIRCLE_SIZE, height: CIRCLE_SIZE }}
                aria-hidden="true"
              />
            </div>

            <div className={classes.zoomBar}>
              <Icon name="zoom_out" size={18} />
              <Slider
                thumbLabel="Zoom"
                min={MIN_ZOOM}
                max={MAX_ZOOM}
                step={0.05}
                value={crop.zoom}
                onChange={(zoom) => setCrop((prev) => ({ ...prev, zoom }))}
                label={(v) => `${v.toFixed(1)}×`}
                style={{ flex: 1 }}
              />
              <Icon name="zoom_in" size={18} />
            </div>

            <Group justify="space-between" w="100%" className={classes.cropActions}>
              <Group gap="xs">
                <Button
                  variant="subtle"
                  color="gray"
                  size="sm"
                  leftSection={<Icon name="arrow_back" size={16} />}
                  disabled={saving}
                  onClick={() => {
                    if (cropTarget.fromArtworks) {
                      setCropTarget(null)
                    } else {
                      setCropTarget(null)
                      setSelectedCard(null)
                      setArtworks(undefined)
                    }
                  }}
                >
                  {cropTarget.fromArtworks ? 'Back to artworks' : 'Choose another card'}
                </Button>
                {isModified && (
                  <Button
                    variant="subtle"
                    color="gray"
                    size="sm"
                    disabled={saving}
                    onClick={() => setCrop({ x: 0.5, y: 0.5, zoom: 1 })}
                  >
                    Reset
                  </Button>
                )}
              </Group>
              <Button loading={saving} onClick={() => void saveAvatar(cropTarget.scryfallId, crop)}>
                Save picture
              </Button>
            </Group>
          </Stack>
        ) : !selectedCard ? (
          <>
            {account.avatarUrl && account.avatarCardId && (
              <Group justify="space-between" className={classes.currentBar} wrap="nowrap">
                <Group gap="sm" wrap="nowrap">
                  <UserAvatar
                    username={account.username}
                    avatarUrl={account.avatarUrl}
                    crop={account.avatarCrop}
                    size="md"
                  />
                  <div>
                    <Text size="sm" fw={500}>
                      Current picture
                    </Text>
                    <Text size="xs" c="dimmed">
                      Re-frame your current art or pick a new card below.
                    </Text>
                  </div>
                </Group>
                <Button
                  variant="default"
                  size="xs"
                  onClick={() =>
                    openCrop(
                      {
                        scryfallId: account.avatarCardId!,
                        artCrop: account.avatarUrl!,
                        label: 'Current picture',
                        fromArtworks: false,
                      },
                      account.avatarCrop,
                    )
                  }
                >
                  Adjust crop
                </Button>
              </Group>
            )}
            <Text size="sm" c="dimmed">
              Pick art from any Magic card as your profile picture.
            </Text>
            <TextInput
              aria-label="Search cards for profile picture"
              placeholder="Search any Magic card…"
              leftSection={<Icon name="search" size={16} />}
              value={search}
              onChange={(e) => setSearch(e.currentTarget.value)}
              data-autofocus
            />
            {cards === null && (
              <Alert color="danger" role="alert">
                Cards didn't load. Close this and try again.
              </Alert>
            )}
            {cards === undefined && (
              <div className={classes.grid} aria-busy="true">
                {Array.from({ length: 12 }, (_, i) => (
                  <div key={i} className={classes.skeletonCell}>
                    <Skeleton circle height={96} width={96} />
                    <Skeleton height={12} width="80%" />
                  </div>
                ))}
              </div>
            )}
            {cards && cards.length === 0 && (
              <Text c="dimmed" ta="center" py="lg">
                No cards found for “{search.trim()}”.
              </Text>
            )}
            {cards && cards.length > 0 && (
              <ul className={classes.grid} aria-label="Card artworks">
                {cards.map((card) => {
                  const isCurrent = account.avatarCardId === card.id
                  return (
                    <li key={card.id}>
                      <UnstyledButton
                        className={classes.option}
                        data-current={isCurrent || undefined}
                        aria-label={card.name}
                        disabled={saving || removing}
                        onClick={() => void pickCard(card)}
                      >
                        <span className={classes.circle}>
                          <img src={card.artCrop!} alt="" className={classes.art} loading="lazy" />
                        </span>
                        <span className={classes.name}>{card.name}</span>
                      </UnstyledButton>
                    </li>
                  )
                })}
              </ul>
            )}
          </>
        ) : (
          <>
            <Group justify="space-between" align="center">
              <Button
                variant="subtle"
                color="gray"
                size="xs"
                leftSection={<Icon name="arrow_back" size={16} />}
                onClick={() => {
                  setSelectedCard(null)
                  setArtworks(undefined)
                }}
                disabled={saving}
              >
                Back to search
              </Button>
            </Group>
            {artworks === null && (
              <Alert color="danger" role="alert">
                Artworks didn't load. Go back and try again.
              </Alert>
            )}
            {artworks === undefined && (
              <div className={classes.grid} aria-busy="true">
                {Array.from({ length: 6 }, (_, i) => (
                  <div key={i} className={classes.skeletonCell}>
                    <Skeleton circle height={96} width={96} />
                    <Skeleton height={12} width="70%" />
                  </div>
                ))}
              </div>
            )}
            {artworks && artworks.length > 0 && (
              <ul className={classes.grid} aria-label="Artworks">
                {artworks.map((p) => {
                  const isCurrent = account.avatarCardId === p.id
                  return (
                    <li key={p.id}>
                      <UnstyledButton
                        className={classes.option}
                        data-current={isCurrent || undefined}
                        aria-label={`${p.setName} (${p.releasedAt.slice(0, 4)})`}
                        aria-current={isCurrent || undefined}
                        disabled={saving || removing}
                        onClick={() =>
                          openCrop(
                            { scryfallId: p.id, artCrop: p.artCrop!, label: selectedCard.name, fromArtworks: true },
                            isCurrent ? account.avatarCrop : null,
                          )
                        }
                      >
                        <span className={classes.circle}>
                          <img src={p.artCrop!} alt="" className={classes.art} loading="lazy" />
                          {isCurrent && (
                            <Badge size="xs" variant="gradient" className={classes.badge}>
                              Current
                            </Badge>
                          )}
                        </span>
                        <span className={classes.name}>{p.setName}</span>
                        <span className={classes.meta}>{p.releasedAt.slice(0, 4)}</span>
                      </UnstyledButton>
                    </li>
                  )
                })}
              </ul>
            )}
          </>
        )}

        {account.avatarUrl && !cropTarget && (
          <Group justify="space-between" className={classes.footer}>
            <Text size="xs" c="dimmed">
              Or revert to your username initial.
            </Text>
            <Button
              variant="subtle"
              color="danger"
              size="xs"
              loading={removing}
              disabled={saving}
              onClick={() => void saveAvatar(null)}
            >
              Remove picture
            </Button>
          </Group>
        )}
      </Stack>
    </Modal>
  )
}
