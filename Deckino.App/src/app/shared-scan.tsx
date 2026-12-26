import { useEffect, useRef, useState } from 'react';
import { StyleSheet, Text, View } from 'react-native';
import { Image } from 'expo-image';
import { clearSharedPayloads, useIncomingShare } from 'expo-sharing';
import { useRouter } from 'expo-router';
import { SafeAreaView } from 'react-native-safe-area-context';

import { formatPrice } from '@/components/card-visuals';
import { ExtractionOverlay } from '@/components/extraction-overlay';
import type { ScanTone } from '@/components/scan-frame';
import { ScanResultCard } from '@/components/scan-result-card';
import { isSharedList } from '@/components/share-file';
import { usePreferences } from '@/preferences';
import { scanStill, type StillScan } from '@/scan/scan-still';
import { useScannedPrinting } from '@/scan/use-scanned-printing';
import { colors, radius } from '@/theme';
import { upload, useTrainingUploads } from '@/training/training-upload';

export default function SharedScanScreen() {
  const { resolvedSharedPayloads, isResolving, error: shareError } = useIncomingShare();
  const sharedUri =
    resolvedSharedPayloads.find((payload) => payload.contentType === 'image')?.contentUri ?? null;
  // A decklist shared as text or a .txt file is an import, not a photo to scan. Anything else (a web page, a PDF) is
  // neither.
  const sharedList = sharedUri === null && resolvedSharedPayloads.some(isSharedList);
  const router = useRouter();
  useEffect(() => {
    if (sharedList) router.dismissTo('/import'); // the Import already open, if there is one
  }, [sharedList, router]);
  const [scan, setScan] = useState<StillScan | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [uploadStatus, setUploadStatus] = useState<string | null>(null);
  const [area, setArea] = useState({ width: 0, height: 0 });
  const { currency } = usePreferences();
  const uploadEnabled = useTrainingUploads();
  const uploads = useRef(uploadEnabled);
  useEffect(() => {
    uploads.current = uploadEnabled;
  }, [uploadEnabled]);

  // Clearing a handled share removes the URI. Keep its result until the next share arrives.
  const [previousUri, setPreviousUri] = useState(sharedUri);
  if (sharedUri !== previousUri) {
    setPreviousUri(sharedUri);
    if (sharedUri !== null) {
      setScan(null);
      setError(null);
      setUploadStatus(null);
    }
  }

  useEffect(() => {
    if (sharedUri === null) {
      return;
    }
    let cancelled = false;
    void (async () => {
      try {
        const result = await scanStill(sharedUri);
        if (cancelled) {
          return;
        }
        setScan(result);
        const corners = result.extraction.corners;
        const identified = result.identification;
        if (!result.extraction.accepted || corners === null || identified === null) {
          setUploadStatus(
            result.extraction.artworkRetry ? 'Uncertain outline, nothing uploaded' : 'No card extracted, nothing uploaded',
          );
          return;
        }
        if (!uploads.current) {
          setUploadStatus('Not uploaded: sign in and turn on Help improve recognition in Profile');
          return;
        }
        setUploadStatus('Uploading…');
        const predicted = identified.oracleId;
        const uploaded = await upload({
          image: result.image,
          corners,
          kind: predicted !== null ? 'locked' : 'unidentified',
          subject: predicted ?? 'unidentified',
          candidates: identified.recognition.decision.candidates,
          predictedOracleId: predicted,
          recognitionMethod: identified.method,
          titleText: identified.titleText,
          modelVersion: result.modelVersion,
          extractorVersion: result.extractorVersion,
          upsideDown: false,
          source: 'shared',
        }, () => uploads.current && !cancelled).then(
          (stored) => stored ? 'Uploaded for training' : 'Training upload skipped',
          // The scan itself worked; only the upload failed, so say so under the photo.
          (failure: unknown) =>
            `Upload failed: ${failure instanceof Error ? failure.message : String(failure)}`,
        );
        if (!cancelled) setUploadStatus(uploaded);
      } catch (failure) {
        console.error('shared scan failed', failure);
        if (!cancelled) setError("Deckino couldn't read this photo. Try another one.");
      } finally {
        // Handled: a later launch of the app must not scan the same share again. Cleared only now,
        // because clearing drops sharedUri and cancels this effect.
        if (!cancelled) clearSharedPayloads();
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [sharedUri]);

  const identified = scan?.identification ?? null;
  const setFrame =
    scan !== null && scan.extraction.accepted && scan.extraction.corners !== null
      ? { image: scan.image, corners: scan.extraction.corners }
      : undefined;
  const printing = useScannedPrinting(identified?.oracleId ?? null, identified?.illustrationId ?? null, setFrame);
  const result: {
    tone: ScanTone;
    title: string;
    detail: string;
    confidence?: number;
    action?: { label: string; onPress: () => void };
  } =
    error !== null || shareError !== null
      ? { tone: 'rejected', title: 'Scan failed', detail: error ?? "Deckino couldn't open the shared photo." }
      : scan === null
        ? {
            tone: 'detecting',
            title: sharedUri === null && !isResolving ? 'No photo shared' : 'Scanning…',
            detail: sharedUri === null && !isResolving ? 'Share a photo of a card, or a decklist, to Deckino.' : '',
          }
        : identified === null
          ? scan.extraction.corners === null
            ? { tone: 'rejected', title: 'No card found', detail: 'Try a photo with the whole card in it.' }
            : {
                tone: 'rejected',
                title: 'Card unclear',
                detail: 'Try a sharper photo, with the whole card and nothing else in it.',
              }
          : identified.oracleId === null
            ? {
                tone: 'rejected',
                title: 'Not sure',
                detail: `It might be ${identified.name}. Try a sharper photo.`,
              }
            : {
                tone: 'locked',
                title: identified.name,
                detail:
                  printing === null
                    ? 'Finding the printing…'
                    : `${printing.setName} · ${formatPrice(printing[currency], currency)}`,
                // A card found by its printed name has no artwork score worth showing.
                confidence: identified.method === 'embeddings' ? identified.confidence : undefined,
                action:
                  printing === null
                    ? undefined
                    : { label: 'View card', onPress: () => router.push(`/card/${printing.id}`) },
              };

  // The photo is fitted into the area by hand so the overlay shares its exact box.
  const fit = scan === null ? 0 : Math.min(area.width / scan.image.width, area.height / scan.image.height);
  const box = { width: (scan?.image.width ?? 0) * fit, height: (scan?.image.height ?? 0) * fit };
  // Corners are normalized to the photo.
  const points =
    scan?.extraction.corners?.map((corner) => ({
      x: corner.x * box.width,
      y: corner.y * box.height,
      name: corner.name,
    })) ?? null;

  return (
    <SafeAreaView style={styles.container} edges={['bottom']}>
      <View style={styles.photoArea} onLayout={(event) => setArea(event.nativeEvent.layout)}>
        {scan !== null && fit > 0 ? (
          <View style={box}>
            <Image source={{ uri: scan.uri }} style={styles.image} contentFit="fill" />
            <ExtractionOverlay points={points} tone={result.tone} />
          </View>
        ) : null}
      </View>
      {uploadStatus !== null ? <Text style={styles.status}>{uploadStatus}</Text> : null}
      <ScanResultCard {...result} />
    </SafeAreaView>
  );
}

const styles = StyleSheet.create({
  container: {
    flex: 1,
    backgroundColor: colors.background,
    padding: 16,
    gap: 12,
  },
  photoArea: {
    flex: 1,
    alignItems: 'center',
    justifyContent: 'center',
  },
  // Rounded on the image, not its box: clipping the box would cut off corner labels near the edges.
  image: {
    ...StyleSheet.absoluteFill,
    borderRadius: radius.md,
  },
  status: {
    color: colors.textMuted,
    fontSize: 13,
    textAlign: 'center',
  },
});
