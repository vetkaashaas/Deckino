import type { ScanResult, TrayCard, WaitingCard } from '@/scan/tray';
import type { TrainingCapture } from './training-upload';

const CORRECTION_WINDOW_MS = 60_000;

// The catalogue is already fetched for the tray, even when Identify set is off.
// A group can be valuable even when the model confidently chose the regular card.
function needsSetExample({ candidates, setDeclined }: ScanResult): boolean {
  if (setDeclined || candidates.length >= 5) return true;
  const numbers = new Set<string>();
  for (const { setCode, setName, collectorNumber } of candidates) {
    if (setCode.toLowerCase() === 'plst' || /\b(promos?|prerelease)\b/i.test(setName)) return true;
    // Reprints like 176, 176p and 176s can differ by a tiny stamp. A second
    // collector number in the same set alone isn't evidence of a hard match.
    const number = collectorNumber.toLowerCase().replace(/^(\d+)[ps]$/, '$1');
    if (numbers.has(number)) return true;
    numbers.add(number);
  }
  return false;
}

interface Visit {
  card: WaitingCard;
  priority: boolean;
  sent: boolean;
  // Undefined while looking up, null when there is no printing choice to correct.
  selection?: { key: string; printingId: string } | null;
}

/** The tray lookup and first steady camera frame may finish in either order. */
export function createSetSampler(send: (capture: TrainingCapture) => boolean) {
  let current: Visit | null = null;
  // At most one otherwise skipped steady frame, in RAM only, for a slow result or immediate tray correction.
  let pending: { visit: Visit; capture: TrainingCapture; expires: number } | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;

  function forget() {
    clearTimeout(timer);
    timer = undefined;
    pending = null;
  }

  function promote(visit: Visit) {
    visit.priority = true;
    if (pending?.visit !== visit) return;
    const { capture, expires } = pending;
    forget();
    if (!visit.sent && Date.now() < expires) visit.sent = send(capture);
  }

  function begin(card: WaitingCard, lookup: Promise<ScanResult | null>) {
    const visit: Visit = { card, priority: false, sent: false };
    current = visit;
    void lookup.catch(() => null).then((result) => {
      // The next card can lock while this one's fingerprint is still being calculated.
      // Resolve the original visit even when it is no longer the current one.
      if (visit.sent) return;
      if (!result || result.candidates.length < 2) {
        visit.selection = null;
        if (pending?.visit === visit) forget();
        return;
      }
      visit.selection = { key: result.key, printingId: result.printingId };
      if (needsSetExample(result)) promote(visit);
    });
  }

  function matching(capture: TrainingCapture, visit = current): Visit | null {
    if (
      !visit || visit.sent || capture.kind !== 'locked' ||
      visit.card.oracleId !== capture.subject ||
      visit.card.illustrationId !== capture.candidates[0]?.illustrationId
    ) return null;
    return visit;
  }

  function skipped(capture: TrainingCapture, atLock = current) {
    const visit = matching(capture, atLock);
    if (!visit || visit.selection === null || pending?.visit === visit) return;
    forget();
    pending = { visit, capture, expires: Date.now() + CORRECTION_WINDOW_MS };
    timer = setTimeout(forget, CORRECTION_WINDOW_MS);
  }

  function sent(capture: TrainingCapture, atLock = current) {
    const visit = matching(capture, atLock);
    if (visit) visit.sent = true;
    if (pending?.visit === visit) forget();
  }

  function trayChanged(tray: readonly TrayCard[]) {
    const selection = pending?.visit.selection;
    if (!pending || !selection) return;
    const row = tray.find((item) => item.key === selection.key);
    if (!row) {
      pending.visit.selection = null;
      forget();
    } else if (row.printing.id !== selection.printingId) {
      promote(pending.visit);
    }
  }

  function dispose() {
    current = null;
    forget();
  }

  return {
    begin,
    trayChanged,
    skipped,
    sent,
    // Fingerprinting is asynchronous. Never attribute a result to a later visit.
    visit: () => current,
    priority: (capture: TrainingCapture, visit = current) => matching(capture, visit)?.priority === true,
    dispose,
  };
}
