import { Alert, Button, CloseButton, Container, Group, Modal, Paper, Stack, Text, TextInput } from '@mantine/core'
import { useForm } from '@mantine/form'
import { useDisclosure } from '@mantine/hooks'
import { notifications } from '@mantine/notifications'
import { useState } from 'react'
import { sendJson } from '../api'
import { useAuth, type Account } from './auth'
import { rules, useApiSubmit } from './forms'

// Shown to signed-in web users who haven't signed into the mobile app yet (and haven't dismissed or signed up).
// Non-blocking banner so it never interrupts browsing; clicking "Join Android beta" opens the pre-filled modal.
export function AndroidBetaBanner({ account }: { account: Account }) {
  const { setAccount } = useAuth()
  const [opened, modal] = useDisclosure(false)
  const [dismissing, setDismissing] = useState(false)

  const form = useForm({
    initialValues: { googlePlayEmail: account.email, phoneModel: '' },
    validate: { googlePlayEmail: rules.email },
  })
  const { submit, error, submitting } = useApiSubmit(form)

  async function dismiss() {
    setDismissing(true)
    try {
      const updated = await sendJson('POST', '/api/account/beta-signup/dismiss')
      setAccount(updated)
    } catch {
      setDismissing(false)
    }
  }

  return (
    <>
      <Container size="lg" pt="sm">
        <Paper
          withBorder
          radius="md"
          px="md"
          py="xs"
          style={{
            background: 'linear-gradient(90deg, rgba(152, 29, 206, 0.14) 0%, rgba(222, 65, 144, 0.10) 100%)',
            borderColor: 'rgba(199, 155, 242, 0.28)',
          }}
        >
          <Group justify="space-between" gap="sm" wrap="wrap">
            <Group gap="sm" wrap="nowrap" style={{ flex: '1 1 260px' }}>
              <img src="/email/android.png" alt="" width={20} height={20} style={{ flexShrink: 0 }} />
              <Text size="sm">
                <Text span fw={600}>
                  Want to test the Deckino Android app?
                </Text>{' '}
                <Text span c="dimmed">
                  Fast card scanning, synced with your web account.
                </Text>
              </Text>
            </Group>
            <Group gap="xs" wrap="nowrap">
              <Button size="xs" variant="light" onClick={modal.open}>
                Join Android beta
              </Button>
              <CloseButton size="sm" aria-label="Dismiss Android beta banner" onClick={dismiss} disabled={dismissing} />
            </Group>
          </Group>
        </Paper>
      </Container>

      <Modal opened={opened} onClose={modal.close} title="Join the Android closed beta" centered>
        <form
          onSubmit={submit(async (values) => {
            const updated = await sendJson('POST', '/api/account/beta-signup', {
              googlePlayEmail: values.googlePlayEmail.trim(),
              phoneModel: values.phoneModel.trim() || null,
            })
            setAccount(updated)
            modal.close()
            notifications.show({
              color: 'success',
              message: "You're on the list! We'll email your Google Play invite soon.",
            })
          })}
          noValidate
        >
          <Stack gap="sm">
            <Text size="sm" c="dimmed">
              Enter the Google account you use on the Play Store. Once we add you to the closed test, we&apos;ll email you
              the opt-in and download links.
            </Text>
            {error && (
              <Alert color="danger" role="alert">
                {error}
              </Alert>
            )}
            <TextInput
              label="Google Play email"
              description="Must match the Gmail / Google account signed into Google Play on your phone."
              type="email"
              autoComplete="email"
              data-autofocus
              {...form.getInputProps('googlePlayEmail')}
            />
            <TextInput
              label="Phone model (optional)"
              description="Helpful for camera and scanner testing."
              placeholder="e.g. Samsung S23, Pixel 7"
              maxLength={100}
              {...form.getInputProps('phoneModel')}
            />
            <Group justify="flex-end" mt="xs">
              <Button variant="subtle" color="gray" onClick={modal.close} disabled={submitting}>
                Cancel
              </Button>
              <Button type="submit" loading={submitting}>
                Request invite
              </Button>
            </Group>
          </Stack>
        </form>
      </Modal>
    </>
  )
}
