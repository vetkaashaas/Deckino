import { useState } from 'react';
import { Text } from 'react-native';
import { useLocalSearchParams, useRouter } from 'expo-router';

import { createBinder } from '@/api/binders';
import { Field, FormMessage, FormScreen, useSubmit } from '@/components/form';
import { Button } from '@/components/ui';
import { setPreferences } from '@/preferences';
import { saveTray } from '@/scan/tray';
import { colors, type } from '@/theme';

// A new binder needs only a name. `then`: open it (from Collection), go back (from Move), or make it where the
// scanner saves (from the scan tray; `save`: add the tray right away).
export default function NewBinderScreen() {
  const { then = 'open', save } = useLocalSearchParams<{ then?: 'open' | 'back' | 'scan'; save?: string }>();
  const router = useRouter();
  const [name, setName] = useState('');
  const form = useSubmit();

  async function submit() {
    const trimmed = name.trim();
    let id = '';
    const created = await form.submit(async () => {
      id = (await createBinder(trimmed)).id;
    });
    if (!created) return;
    if (then === 'open') {
      router.replace({ pathname: '/binder/[id]', params: { id } });
      return;
    }
    if (then === 'scan') {
      setPreferences({ defaultBinderId: id, scanTo: null });
      router.dismiss(2); // and the destination picker it came from: back to the scanned cards
      if (save) void saveTray({ kind: 'binder', id, name: trimmed });
      return;
    }
    router.back();
  }

  return (
    <FormScreen actions={<Button label={form.busy ? 'Creating…' : 'Create binder'} onPress={() => void submit()} />}>
      <Text style={[type.body, { color: colors.textMuted }]}>Name it after what’s in it, like Trades or Red deck.</Text>
      <FormMessage message={form.message} />
      <Field
        label="Binder name"
        value={name}
        onChangeText={setName}
        error={form.fields.name}
        autoCapitalize="sentences"
        autoFocus
        maxLength={100}
        onSubmitEditing={() => void submit()}
      />
    </FormScreen>
  );
}
