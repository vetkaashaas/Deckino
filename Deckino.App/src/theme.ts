import { Platform } from 'react-native';

// Deckino brand tokens, as in STYLEGUIDE.md at the repo root (change it there first). Purple and its deep end are the
// app icon's gradient; violet is the bright accent that reads on the dark background (borders, highlights, small
// text), where the deep purples disappear.
export const colors = {
  purple: '#7911CB',
  purpleDeep: '#440780',
  violet: '#B059FF',
  lavender: '#C79BF2',

  background: '#0B0610',
  surface: '#160D1F',
  glass: 'rgba(20, 11, 28, 0.78)',
  glassBorder: 'rgba(255, 255, 255, 0.10)',
  washTop: '#1A082A', // the top bar over the wash: its first line, purple at 14% over the background

  text: '#FFFFFF',
  textMuted: '#B9AFC4',
  textDim: '#7D7287',

  success: '#5BE3A1',
  danger: '#FF5A7A',
  warning: '#F2D27A', // a check to make, not an error
} as const;

export const gradients = {
  brand: `linear-gradient(90deg, ${colors.purple} 0%, ${colors.purpleDeep} 100%)`,
  brandDiagonal: `linear-gradient(135deg, ${colors.purple} 0%, ${colors.purpleDeep} 100%)`,
  success: `linear-gradient(135deg, #2FB57A 0%, ${colors.success} 100%)`,
  danger: `linear-gradient(135deg, #C2304F 0%, ${colors.danger} 100%)`,
} as const;

export const radius = {
  sm: 10,
  md: 14,
  lg: 22,
  pill: 999,
} as const;

// Embedded by the expo-font plugin (app.json): Lexend for text, Bricolage Grotesque for headings, as on the website.
// iOS resolves embedded fonts by their TTF family name ("Bricolage Grotesque"); Android uses the XML alias ("Bricolage").
export const fonts = {
  body: 'Lexend',
  heading: Platform.OS === 'ios' ? 'Bricolage Grotesque' : 'Bricolage',
} as const;

export const type = {
  title: { fontFamily: fonts.heading, fontSize: 28, fontWeight: '600', color: colors.text },
  heading: { fontFamily: fonts.heading, fontSize: 20, fontWeight: '600', color: colors.text },
  body: { fontFamily: fonts.body, fontSize: 15, lineHeight: 22, color: colors.text },
  label: { fontFamily: fonts.body, fontSize: 13, fontWeight: '500', color: colors.textMuted },
  caption: { fontFamily: fonts.body, fontSize: 12, color: colors.textDim },
} as const;

// Set symbols in Scryfall's rarity colours.
export const rarityColors: Record<string, string> = {
  common: '#D8D2DE',
  uncommon: '#A9C4D6',
  rare: '#E3C46D',
  mythic: '#F07A2E',
  special: '#B28FE0',
  bonus: '#B28FE0',
};
