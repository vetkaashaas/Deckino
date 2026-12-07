import { useEffect, useState } from 'react';
import { BackHandler, Text } from 'react-native';
import { Stack, useRouter } from 'expo-router';

import { changeUsername, useAccount } from '@/api/account';
import { Field, FormMessage, FormScreen, useSubmit } from '@/components/form';
import { Button } from '@/components/ui';
import { colors, type } from '@/theme';

export default function UsernameScreen() {
  const router = useRouter();
  const account = useAccount().data;
  const [edited, setUsername] = useState<string | null>(null);
  const username = edited ?? account?.username ?? ''; // the current name until it's edited, once it has loaded
  const form = useSubmit();
  const pick = account?.pickUsername; // just signed up with Google: confirm or change the suggested name

  useEffect(() => {
    if (!pick) return;
    const sub = BackHandler.addEventListener('hardwareBackPress', () => true);
    return () => sub.remove();
  }, [pick]);

  async function submit() {
    if (await form.submit(() => changeUsername(username.trim()))) router.back();
  }

  return (
    <FormScreen
      actions={<Button label={form.busy ? 'Saving…' : pick ? 'Continue' : 'Save username'} onPress={() => void submit()} />}
    >
      {pick ? <Stack.Screen options={{ title: 'Pick a username', headerBackVisible: false, gestureEnabled: false }} /> : null}
      <Text style={[type.body, { color: colors.textMuted }]}>
        {pick
          ? 'Your username shows on your public decks and binders. Keep this one or type your own. You can change it later in your profile.'
          : 'Your username shows on your public decks and binders. Changing it signs you out of Deckino on your other devices.'}
      </Text>
      <FormMessage message={form.message} />
      <Field
        label="Username"
        value={username}
        onChangeText={setUsername}
        error={form.fields.username}
        autoComplete="username"
        onSubmitEditing={() => void submit()}
      />
    </FormScreen>
  );
}
