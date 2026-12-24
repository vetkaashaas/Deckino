export type AlertTier = 0 | 1 | 2 | 3;
export type AlertPrices = [number, number, number]; // minor units throughout, including comparisons
export const DEFAULT_ALERTS: AlertPrices = [500, 5000, 10000];

function ordered(values: number[]): values is AlertPrices {
  return values.length === 3 && values.every((v, i) =>
    Number.isInteger(v) && v > 0 && v <= 999999 && (!i || v > values[i - 1]));
}

export function parsePrices(fields: string[]): AlertPrices | null {
  const cents = fields.map(field => {
    const value = field.trim().replace(',', '.');
    return /^\d{1,4}(?:\.\d{1,2})?$/.test(value) ? Math.round(Number(value) * 100) : NaN;
  });
  return ordered(cents) ? cents : null;
}

// A previous $50 single alert remains the first alert, without emptying the middle tier.
export function alertPrices(saved: unknown, legacy?: number | null): AlertPrices {
  if (Array.isArray(saved) && ordered(saved)) return saved;
  if (legacy === 50) return [5000, 10000, 15000];
  return legacy && legacy > 0 && legacy < 50 ? [Math.round(legacy * 100), 5000, 10000] : DEFAULT_ALERTS;
}

export function alertTier(price: number | null, limits: AlertPrices | null): AlertTier {
  if (limits === null || price === null || !Number.isFinite(price)) return 0;
  const cents = Math.round(price * 100);
  return cents >= limits[2] ? 3 : cents >= limits[1] ? 2 : cents >= limits[0] ? 1 : 0;
}

/** Match screen positions even when the model changes which corner it calls top left.
 * Only the overlay uses this order. Recognition still needs the card's own orientation. */
export function alignCorners(previous: number[] | null, next: number[]): number[] | null {
  if (next.length !== 8 || !next.every(Number.isFinite)) return null;
  for (let i = 0; i < 8; i += 2) {
    const j = (i + 2) % 8;
    if (Math.hypot(next[j] - next[i], next[j + 1] - next[i + 1]) < 2) return null;
  }
  if (!previous) return next;
  let best = 0;
  let distance = Infinity;
  for (let offset = 0; offset < 8; offset += 2) {
    let sum = 0;
    for (let i = 0; i < 8; i++) sum += (previous[i] - next[(i + offset) % 8]) ** 2;
    if (sum < distance) {
      distance = sum;
      best = offset;
    }
  }
  return best ? next.slice(best).concat(next.slice(0, best)) : next;
}
