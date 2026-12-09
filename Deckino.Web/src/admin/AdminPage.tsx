import { Alert, Badge, Button, Container, CopyButton, Group, NumberInput, Paper, SimpleGrid, Stack, Switch, Table, Text, Title } from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { useCallback, useEffect, useState } from 'react'
import { Navigate, useLocation } from 'react-router'
import { getJson, sendJson } from '../api'
import { useAuth } from '../account/auth'
import { ArtHeader } from '../components/ArtHeader'
import type { AdminBetaStatus, CatalogueStatus, TrainingUploadSettings } from '../generated'

const time = (iso: string | null) => (iso ? new Date(iso).toLocaleString() : '—')

// For accounts with users.is_admin set in the database. The API checks it again for every call.
export default function AdminPage() {
  const { account } = useAuth()
  const location = useLocation()
  if (account === undefined) return null
  if (account === null) return <Navigate to={`/login?returnTo=${encodeURIComponent(location.pathname)}`} replace />
  if (!account.isAdmin) return <Navigate to="/" replace />
  return (
    <>
      <ArtHeader>
        <Title order={1}>Admin</Title>
      </ArtHeader>
      <Container size="lg" pb="xl">
        <Stack gap="xl">
          <TrainingUploads />
          <AndroidBeta />
          <Catalogue />
        </Stack>
      </Container>
    </>
  )
}

type TrainingDraft = {
  enabled: boolean
  clearMatchScore: number | ''
  clearMatchMargin: number | ''
  clearAuditPercent: number | ''
  cornerDisagreement: number | ''
  sameSubjectSeconds: number | ''
}

const toDraft = (s: Omit<TrainingUploadSettings, 'updatedAt'>): TrainingDraft => ({
  enabled: s.enabled,
  clearMatchScore: s.clearMatchScore,
  clearMatchMargin: s.clearMatchMargin,
  clearAuditPercent: Math.round(s.clearAuditRate * 1000) / 10,
  cornerDisagreement: s.cornerDisagreement,
  sameSubjectSeconds: Math.round((s.sameSubjectIntervalMs / 1000) * 10) / 10,
})

const defaultTrainingUploads: Omit<TrainingUploadSettings, 'updatedAt'> = {
  enabled: true,
  clearMatchScore: 0.58,
  clearMatchMargin: 0.15,
  clearAuditRate: 0.01,
  cornerDisagreement: 0.02,
  sameSubjectIntervalMs: 5000,
}

const numOrEmpty = (v: number | string): number | '' => (typeof v === 'number' ? v : '')

function TrainingUploads() {
  const [saved, setSaved] = useState<TrainingUploadSettings>()
  const [draft, setDraft] = useState<TrainingDraft>(() => toDraft(defaultTrainingUploads))
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string>()

  const load = useCallback(
    () =>
      getJson('/api/admin/training-uploads')
        .then((next) => {
          setSaved(next)
          setDraft(toDraft(next))
          setError(undefined)
        })
        .catch((e: Error) => setError(e.message)),
    [],
  )
  useEffect(() => void load(), [load])

  const complete =
    draft.clearMatchScore !== '' &&
    draft.clearMatchMargin !== '' &&
    draft.clearAuditPercent !== '' &&
    draft.cornerDisagreement !== '' &&
    draft.sameSubjectSeconds !== ''

  const payload = complete
    ? {
        enabled: draft.enabled,
        clearMatchScore: draft.clearMatchScore as number,
        clearMatchMargin: draft.clearMatchMargin as number,
        clearAuditRate: Math.round((draft.clearAuditPercent as number) * 100) / 10000,
        cornerDisagreement: draft.cornerDisagreement as number,
        sameSubjectIntervalMs: Math.round((draft.sameSubjectSeconds as number) * 1000),
      }
    : null

  const dirty =
    saved !== undefined &&
    payload !== null &&
    (payload.enabled !== saved.enabled ||
      payload.clearMatchScore !== saved.clearMatchScore ||
      payload.clearMatchMargin !== saved.clearMatchMargin ||
      payload.clearAuditRate !== saved.clearAuditRate ||
      payload.cornerDisagreement !== saved.cornerDisagreement ||
      payload.sameSubjectIntervalMs !== saved.sameSubjectIntervalMs)

  async function save() {
    if (!payload) return
    setSaving(true)
    setError(undefined)
    try {
      const next = await sendJson('PUT', '/api/admin/training-uploads', payload)
      setSaved(next)
      setDraft(toDraft(next))
      notifications.show({ color: 'success', message: 'Training upload settings saved.' })
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setSaving(false)
    }
  }

  return (
    <Stack gap="md" component="section" aria-label="Scanner training uploads">
      <div>
        <Title order={2}>Scanner training uploads</Title>
        <Text c="dimmed" size="sm">
          Controls which scans opted-in phones upload (enforced immediately on the server for all app builds, and cached 15 min on newer builds via /api/app/config).
          Unidentified cards, OCR title fallbacks and corner disagreements always upload while enabled.
          {saved?.updatedAt ? ` Last saved ${time(saved.updatedAt)}.` : ' Using defaults.'}
        </Text>
      </div>
      {error && (
        <Alert color="danger" role="alert">
          {error}
        </Alert>
      )}
      <Paper withBorder p="lg" radius="md">
        <Stack gap="md">
          <Switch
            label="Accept training uploads"
            description="Turn off to stop storing automatic phone scan uploads immediately across all app versions."
            checked={draft.enabled}
            onChange={(e) => setDraft((d) => ({ ...d, enabled: e.currentTarget.checked }))}
            disabled={!saved}
          />
          <SimpleGrid cols={{ base: 1, sm: 2, md: 3 }} spacing="md">
            <NumberInput
              label="Clear-match score"
              description="Embeddings score at or above this (with margin) counts as an easy match."
              min={0}
              max={1}
              step={0.01}
              decimalScale={2}
              value={draft.clearMatchScore}
              onChange={(v) => setDraft((d) => ({ ...d, clearMatchScore: numOrEmpty(v) }))}
              disabled={!saved}
            />
            <NumberInput
              label="Clear-match margin"
              description="Lead over 2nd-best candidate required for an easy match."
              min={0}
              max={1}
              step={0.01}
              decimalScale={2}
              value={draft.clearMatchMargin}
              onChange={(v) => setDraft((d) => ({ ...d, clearMatchMargin: numOrEmpty(v) }))}
              disabled={!saved}
            />
            <NumberInput
              label="Easy-card audit sample"
              description="Percentage of clear matches still uploaded (0% = struggles only)."
              min={0}
              max={100}
              step={0.5}
              decimalScale={1}
              suffix="%"
              value={draft.clearAuditPercent}
              onChange={(v) => setDraft((d) => ({ ...d, clearAuditPercent: numOrEmpty(v) }))}
              disabled={!saved}
            />
            <NumberInput
              label="Corner disagreement"
              description="Extractor vs. refiner corner gap (fraction of frame) that forces upload."
              min={0}
              max={0.5}
              step={0.005}
              decimalScale={3}
              value={draft.cornerDisagreement}
              onChange={(v) => setDraft((d) => ({ ...d, cornerDisagreement: numOrEmpty(v) }))}
              disabled={!saved}
            />
            <NumberInput
              label="Same-card cooldown"
              description="Minimum wait before uploading another frame of the same card/failure."
              min={0.5}
              max={60}
              step={0.5}
              decimalScale={1}
              suffix=" s"
              value={draft.sameSubjectSeconds}
              onChange={(v) => setDraft((d) => ({ ...d, sameSubjectSeconds: numOrEmpty(v) }))}
              disabled={!saved}
            />
          </SimpleGrid>
          <Group justify="flex-end">
            <Button variant="default" disabled={!saved} onClick={() => setDraft(toDraft(defaultTrainingUploads))}>
              Reset defaults
            </Button>
            <Button variant="gradient" loading={saving} disabled={!saved || !dirty} onClick={() => void save()}>
              Save settings
            </Button>
          </Group>
        </Stack>
      </Paper>
    </Stack>
  )
}

// The Scryfall import: it runs by itself every few hours when Scryfall has new data; "Import now" runs it anyway.
function Catalogue() {
  const [status, setStatus] = useState<CatalogueStatus>()
  const [error, setError] = useState<string>()
  const load = useCallback(
    () =>
      getJson('/api/admin/catalogue')
        .then((next) => {
          setStatus(next)
          setError(undefined)
        })
        .catch((e: Error) => setError(e.message)),
    [],
  )
  useEffect(() => void load(), [load])
  // Every few seconds while an import runs, to show when it's done.
  useEffect(() => {
    if (!status?.running) return
    const timer = setInterval(() => void load(), 5000)
    return () => clearInterval(timer)
  }, [status?.running, load])

  async function importNow() {
    let failed: string | undefined
    try {
      await sendJson('POST', '/api/admin/catalogue/sync')
    } catch (e) {
      failed = (e as Error).message
    }
    await load()
    if (failed) setError(failed) // after load, which clears it
  }

  return (
    <Stack gap="md" component="section" aria-label="Card catalogue">
      <Group justify="space-between" align="flex-end">
        <div>
          <Title order={2}>Card catalogue</Title>
          <Text c="dimmed" size="sm">
            Imported from Scryfall by itself when it has new data. Last checked {time(status?.lastCheckedAt ?? null)}.
          </Text>
        </div>
        <Button onClick={importNow} loading={status?.running} disabled={!status}>
          Import now
        </Button>
      </Group>
      {error && <Alert color="danger" role="alert">{error}</Alert>}
      <Table.ScrollContainer minWidth={720}>
        <Table striped>
          <Table.Thead>
            <Table.Tr>
              <Table.Th>Started</Table.Th>
              <Table.Th>Finished</Table.Th>
              <Table.Th>Scryfall data from</Table.Th>
              <Table.Th>Cards</Table.Th>
              <Table.Th>New</Table.Th>
              <Table.Th>Changed</Table.Th>
              <Table.Th>Result</Table.Th>
            </Table.Tr>
          </Table.Thead>
          <Table.Tbody>
            {status?.runs.map((run) => (
              <Table.Tr key={run.startedAt}>
                <Table.Td>{time(run.startedAt)}</Table.Td>
                <Table.Td>{time(run.finishedAt)}</Table.Td>
                <Table.Td>{time(run.bulkUpdatedAt)}</Table.Td>
                <Table.Td>{run.cardsRead}</Table.Td>
                <Table.Td>{run.inserted}</Table.Td>
                <Table.Td>{run.updated}</Table.Td>
                <Table.Td>
                  {run.error ? (
                    <Text c="danger" size="sm">{run.error}</Text>
                  ) : run.finishedAt ? (
                    <Badge color="success" variant="light">Done</Badge>
                  ) : (
                    <Badge variant="light">Running</Badge>
                  )}
                </Table.Td>
              </Table.Tr>
            ))}
          </Table.Tbody>
        </Table>
      </Table.ScrollContainer>
    </Stack>
  )
}

function AndroidBeta() {
  const [status, setStatus] = useState<AdminBetaStatus>()
  const [error, setError] = useState<string>()
  const [sendingId, setSendingId] = useState<string | null>(null)

  const load = useCallback(
    () =>
      getJson('/api/admin/beta-signups')
        .then((next) => {
          setStatus(next)
          setError(undefined)
        })
        .catch((e: Error) => setError(e.message)),
    [],
  )
  useEffect(() => void load(), [load])

  async function sendInvite(id: string, email: string) {
    setSendingId(id)
    setError(undefined)
    try {
      await sendJson('POST', `/api/admin/beta-signups/${id}/invite`)
      notifications.show({ color: 'success', message: `Beta invite emailed to ${email}.` })
      await load()
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setSendingId(null)
    }
  }

  const pendingCount = status?.signups.filter((s) => !s.invitedAt && !s.hasUsedApp).length ?? 0

  return (
    <Stack gap="md" component="section" aria-label="Android beta">
      <Group justify="space-between" align="flex-end">
        <div>
          <Title order={2}>Android beta</Title>
          <Text c="dimmed" size="sm">
            {status
              ? `${status.signups.length} requests · ${pendingCount} pending · ${status.webOnlyUsers} web-only accounts`
              : 'Loading…'}
          </Text>
        </div>
        <Button variant="default" onClick={() => void load()} disabled={!status}>
          Refresh
        </Button>
      </Group>
      {error && (
        <Alert color="danger" role="alert">
          {error}
        </Alert>
      )}
      {status && status.signups.length === 0 ? (
        <Text c="dimmed" size="sm">
          No beta requests yet.
        </Text>
      ) : (
        <Table.ScrollContainer minWidth={760}>
          <Table striped>
            <Table.Thead>
              <Table.Tr>
                <Table.Th>User</Table.Th>
                <Table.Th>Google Play email</Table.Th>
                <Table.Th>Phone</Table.Th>
                <Table.Th>Requested</Table.Th>
                <Table.Th>Status</Table.Th>
                <Table.Th />
              </Table.Tr>
            </Table.Thead>
            <Table.Tbody>
              {status?.signups.map((s) => (
                <Table.Tr key={s.id}>
                  <Table.Td>
                    <Text size="sm" fw={600}>
                      {s.username}
                    </Text>
                    {s.accountEmail.toLowerCase() !== s.googlePlayEmail.toLowerCase() && (
                      <Text size="xs" c="dimmed">
                        {s.accountEmail}
                      </Text>
                    )}
                  </Table.Td>
                  <Table.Td>
                    <Group gap="xs" wrap="nowrap">
                      <Text size="sm">{s.googlePlayEmail}</Text>
                      <CopyButton value={s.googlePlayEmail}>
                        {({ copied, copy }) => (
                          <Button size="compact-xs" variant="subtle" color={copied ? 'success' : 'gray'} onClick={copy}>
                            {copied ? 'Copied' : 'Copy'}
                          </Button>
                        )}
                      </CopyButton>
                    </Group>
                  </Table.Td>
                  <Table.Td>
                    <Text size="sm" c={s.phoneModel ? undefined : 'dimmed'}>
                      {s.phoneModel ?? '—'}
                    </Text>
                  </Table.Td>
                  <Table.Td>
                    <Text size="sm">{time(s.createdAt)}</Text>
                  </Table.Td>
                  <Table.Td>
                    {s.hasUsedApp ? (
                      <Badge color="success" variant="light">
                        Active in app
                      </Badge>
                    ) : s.invitedAt ? (
                      <Badge variant="light" title={`Invited ${time(s.invitedAt)}`}>
                        Invited
                      </Badge>
                    ) : (
                      <Badge color="yellow" variant="light">
                        Pending
                      </Badge>
                    )}
                  </Table.Td>
                  <Table.Td>
                    <Button
                      size="xs"
                      variant={s.invitedAt ? 'subtle' : 'filled'}
                      loading={sendingId === s.id}
                      onClick={() => void sendInvite(s.id, s.googlePlayEmail)}
                    >
                      {s.invitedAt ? 'Resend' : 'Send invite'}
                    </Button>
                  </Table.Td>
                </Table.Tr>
              ))}
            </Table.Tbody>
          </Table>
        </Table.ScrollContainer>
      )}
    </Stack>
  )
}
