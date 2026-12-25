import { useEffect, useState } from 'react';

import { usePrintingsByArtwork, type Printing } from '@/api/cards';
import { usePreferences } from '@/preferences';
import { getSetIdentifier } from './models';
import type { SetScanFrame } from './tray';

/**
 * The printing a locked scan starts on: when the beta set identifier is on and confident among 2+ printings of the
 * artwork, its pick; otherwise the newest normal printing with the matched artwork (the API's choice), or the card's
 * default printing when the artwork is unknown. Null while there is no lock or no answer yet.
 */
export function useScannedPrinting(
  oracleId: string | null,
  illustrationId: string | null,
  frame?: SetScanFrame,
): Printing | null {
  // The artwork of the first locked frame stays while the card does: later frames may match another of its
  // artworks, and each change would ask the API again.
  const [artwork, setArtwork] = useState<{ oracleId: string; illustrationId: string | null } | null>(null);
  if ((artwork?.oracleId ?? null) !== oracleId) {
    setArtwork(oracleId === null ? null : { oracleId, illustrationId });
  }
  const printings = usePrintingsByArtwork(artwork?.oracleId ?? null, artwork?.illustrationId ?? null);
  const { setIdentification } = usePreferences();
  const [matchedId, setMatchedId] = useState<{ oracleId: string; printingId: string } | null>(null);

  const frameImage = frame?.image;
  const frameCorners = frame?.corners;
  useEffect(() => {
    const candidates = printings.data;
    if (!setIdentification || !frameImage || !frameCorners || !oracleId || !candidates || candidates.length < 2) return;
    let cancelled = false;
    void (async () => {
      try {
        const identifier = await getSetIdentifier();
        if (identifier === null || cancelled) return;
        const match = await identifier.identify(
          frameImage,
          frameCorners,
          candidates.map((candidate) => candidate.id),
        );
        if (!cancelled && match !== null) setMatchedId({ oracleId, printingId: match.printingId });
      } catch (error) {
        console.warn('set identification failed on shared scan', error);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [setIdentification, frameImage, frameCorners, oracleId, printings.data]);

  const candidates = printings.data;
  if (!candidates || candidates.length === 0) return null;
  if (setIdentification && frame !== undefined && matchedId !== null && matchedId.oracleId === oracleId) {
    const matched = candidates.find((candidate) => candidate.id === matchedId.printingId);
    if (matched !== undefined) return matched;
  }
  return candidates[0];
}
