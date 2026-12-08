import { useState } from 'react';
import { useLocalSearchParams, useRouter } from 'expo-router';

import { createDeck } from '@/api/decks';
import { Field, FormMessage, FormScreen, useSubmit } from '@/components/form';
import { FormatChoice } from '@/components/format-choice';
import { Button } from '@/components/ui';
import { setPreferences } from '@/preferences';
import { saveTray } from '@/scan/tray';

// A new deck needs a name and a format (Commander unless you pick another). `then`: open it (from Decks), or make it
// where the scanner saves (from the scan tray; `save`: add the tray right away).
export default function NewDeckScreen() {
  const { then = 'open', save } = useLocalSearchParams<{ then?: 'open' | 'scan'; save?: string }>();
  const router = useRouter();
  const [name, setName] = useState('');
  const [format, setFormat] = useState('commander');
  const form = useSubmit();

  async function submit() {
    const trimmed = name.trim();
    let id = '';
    if (!(await form.submit(async () => void (id = (await createDeck(trimmed, format)).id)))) return;
    if (then === 'scan') {
      setPreferences({ scanTo: { kind: 'deck', id } });
      router.dismiss(2); // and the destination picker it came from: back to the scanned cards
      if (save) void saveTray({ kind: 'deck', id, name: trimmed });
      return;
    }
    router.replace({ pathname: '/deck/[id]', params: { id } });
  }

  return (
    <FormScreen actions={<Button label={form.busy ? 'Creating…' : 'Create deck'} onPress={() => void submit()} />}>
      <FormMessage message={form.message} />
      <Field
        label="Deck name"
        value={name}
        onChangeText={setName}
        error={form.fields.name}
        autoCapitalize="sentences"
        autoFocus
        maxLength={100}
      />
      <FormatChoice value={format} onChange={setFormat} />
    </FormScreen>
  );
}
