import { useState } from 'react';
import { ScrollView, StyleSheet, Text, TextInput, View } from 'react-native';
import { Stack, useRouter } from 'expo-router';
import Svg, { Path } from 'react-native-svg';

import { Button, SwitchRow } from '@/components/ui';
import { usePreferences, setPreferences } from '@/preferences';
import { DEFAULT_ALERTS, parsePrices } from '@/scan/feedback';
import { colors, fonts, radius, type } from '@/theme';

const names = ['Gold flash', 'Starburst', 'Supernova'];
const fieldsFor = (values: number[]) => values.map(cents => String(cents / 100));

export function AlertSettings() {
  const router = useRouter();
  const preferences = usePreferences();
  const [fields, setFields] = useState(() => fieldsFor(preferences.alertPrices));
  const [enabled, setEnabled] = useState(preferences.alertsEnabled);
  const symbol = preferences.currency === 'usd' ? '$' : '€';
  const prices = parsePrices(fields);
  const amount = (cents: number) => symbol + (cents / 100).toFixed(cents % 100 ? 2 : 0);
  const invalid = enabled && !prices;
  return (
    <ScrollView contentContainerStyle={styles.content} keyboardShouldPersistTaps="handled" automaticallyAdjustKeyboardInsets>
      <Stack.Screen options={{ title: 'Valuable card alerts' }} />
      <View style={styles.box}>
        <SwitchRow title="Celebrate valuable cards" value={enabled} onChange={setEnabled} />
      </View>
      <Text style={type.heading}>Starting prices</Text>
      <Text style={[type.body, styles.note]}>Each card gets the highest alert it qualifies for. Changing the copy count won’t replay it.</Text>
      <View style={[styles.box, !enabled && styles.dim]}>
        {names.map((name, i) => (
          <View key={name} style={[styles.row, i > 0 && styles.divider]}>
            <View style={[styles.gem, i === 2 && styles.best]}>
              <Svg width={36} height={36} viewBox="0 0 38 38">
                {[[18,21,1],[29,9,0.52],[7,8,0.36]].slice(0,i + 1).map(([x,y,scale], j) => (
                  <Path key={j} d="M0 -13 Q1 -1 13 0 Q1 1 0 13 Q-1 1 -13 0 Q-1 -1 0 -13"
                    fill={j ? colors.text : colors.warning} transform={`translate(${x} ${y}) scale(${scale})`} />
                ))}
              </Svg>
            </View>
            <View style={styles.copy}>
              <Text style={styles.name}>{name}</Text>
              {prices && <Text style={styles.range}>{amount(prices[i])}{i === 2 ? '+' : ' – ' + amount(prices[i + 1] - 1)}</Text>}
            </View>
            <View style={styles.input}>
              <Text style={styles.symbol}>{symbol}</Text>
              <TextInput accessibilityLabel={name + ' starting price'} style={styles.field} value={fields[i]}
                keyboardType="decimal-pad" editable={enabled} maxLength={7} selectTextOnFocus
                onChangeText={value => setFields(old => old.map((text, j) => i === j ? value : text))} />
            </View>
          </View>
        ))}
      </View>
      <Text accessibilityLiveRegion="polite" style={[type.label, invalid && styles.error]}>
        {invalid ? 'Enter increasing prices from ' + amount(1) + ' to ' + amount(999999) + ', with up to two decimal places.' :
          'Each tier must start above the previous one.'}
      </Text>
      <Button label="Save alerts" disabled={invalid} onPress={() => {
        if (invalid) return;
        setPreferences({ alertsEnabled: enabled, alertPrices: prices ?? preferences.alertPrices });
        router.back();
      }} />
      <Button variant="secondary" label="Restore defaults" onPress={() => {
        setFields(fieldsFor(DEFAULT_ALERTS));
        setEnabled(true);
      }} />
    </ScrollView>
  );
}

const styles = StyleSheet.create({
  content: { padding: 18, gap: 14, paddingBottom: 64 },
  box: { backgroundColor: colors.surface, borderRadius: radius.lg, borderColor: colors.glassBorder, borderWidth: 1, overflow: 'hidden' },
  row: { flexDirection: 'row', alignItems: 'center', paddingVertical: 18, paddingHorizontal: 12, gap: 10 },
  divider: { borderTopWidth: 1, borderColor: colors.glassBorder },
  gem: { width: 40, height: 40, borderRadius: radius.md, backgroundColor: '#38243C', alignItems: 'center', justifyContent: 'center' },
  best: { backgroundColor: colors.purple },
  copy: { flex: 1, gap: 3 },
  name: { color: colors.text, fontFamily: fonts.heading, fontSize: 18, fontWeight: '600' },
  range: { color: colors.textMuted, fontFamily: fonts.body, fontSize: 12 },
  input: { flexDirection: 'row', alignItems: 'center', backgroundColor: colors.background, borderRadius: radius.md, paddingHorizontal: 9, borderWidth: 1, borderColor: colors.glassBorder },
  field: { color: colors.text, fontFamily: fonts.body, fontSize: 16, width: 75, height: 46, textAlign: 'right', padding: 0 },
  symbol: { color: colors.lavender, fontFamily: fonts.body },
  note: { color: colors.textMuted },
  error: { color: colors.danger },
  dim: { opacity: 0.45 },
});
