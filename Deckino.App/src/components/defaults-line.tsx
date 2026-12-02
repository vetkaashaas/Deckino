import { Pressable, StyleSheet, Text } from 'react-native';
import { useRouter } from 'expo-router';

import { finishLabel } from '@/components/card-sheet';
import { CONDITIONS, LANGUAGES, usePreferences } from '@/preferences';
import { colors, fonts, type } from '@/theme';

/**
 * How new cards go in, said once above a list of them: "Adding as Near Mint · English · Non-foil · Change". Cards in a
 * deck have only a finish.
 */
export function DefaultsLine({ finishOnly = false }: { finishOnly?: boolean }) {
  const router = useRouter();
  const { condition, language, finish } = usePreferences();
  const languageName = LANGUAGES.find((l) => l.value === language)?.label ?? language;
  const conditionName = CONDITIONS.find((c) => c.value === condition)?.label ?? condition;
  const values = finishOnly ? [finishLabel(finish)] : [conditionName, languageName, finishLabel(finish)];
  return (
    <Pressable
      onPress={() => router.push('/defaults')}
      accessibilityRole="button"
      accessibilityLabel={`Adding as ${values.join(', ')}. Change`}
      style={styles.line}
    >
      <Text style={type.label}>
        Adding as {values.join(' · ')} · <Text style={styles.change}>Change</Text>
      </Text>
    </Pressable>
  );
}

const styles = StyleSheet.create({
  line: { paddingVertical: 6 },
  change: { fontFamily: fonts.body, fontWeight: '600', color: colors.lavender },
});
