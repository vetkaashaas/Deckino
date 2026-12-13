import { useQuery } from '@tanstack/react-query';

import GoogleSignIn from '../../modules/google-sign-in';
import { useBinders, useCollectionPrices } from './binders';
import { send } from './client';
import type * as Api from './generated';
import { queryClient } from './query-client';
import { getTokens, setTokens, useSignedIn } from './session';

// The account endpoints the website uses (Deckino.Api/Accounts), plus the app's token sign-in.

export type Account = Api.AccountResponse;
export type AvatarCrop = Api.AvatarCrop;

export function useAccount() {
  return useQuery({ queryKey: ['account'], queryFn: () => send('GET', '/api/account/me'), enabled: useSignedIn() });
}

/** The profile header's numbers, from the endpoints the website's dashboard uses. */
export function useProfileSummary(currency: 'usd' | 'eur') {
  const enabled = useSignedIn();
  const binders = useBinders(currency);
  const decks = useQuery({ queryKey: ['decks'], queryFn: () => send('GET', '/api/decks'), enabled });
  const value = useCollectionPrices(currency);
  return {
    binders: binders.data?.length,
    cards: binders.data?.reduce((sum, binder) => sum + binder.cardCount, 0),
    decks: decks.data?.length,
    value: value.data?.value,
  };
}

export async function signIn(email: string, password: string): Promise<void> {
  setTokens(await send('POST', '/api/auth/token', { body: { email, password } }));
}

/**
 * Google's account sheet, then the API trades its ID token for a session (finding or making the account the way the
 * website does). The signed-in account, or null when the person closed the sheet.
 */
export async function signInWithGoogle(clientId: string): Promise<Account | null> {
  if (!GoogleSignIn) return null;
  const { nonce, nonceToken } = await send('POST', '/api/auth/google/nonce');
  const idToken = await GoogleSignIn.signIn(clientId, nonce);
  if (!idToken) return null;
  setTokens(await send('POST', '/api/auth/google', { body: { idToken, nonceToken } }));
  return queryClient.fetchQuery({ queryKey: ['account'], queryFn: () => send('GET', '/api/account/me') });
}

export function signOut(): void {
  const tokens = getTokens();
  setTokens(null);
  if (tokens) {
    // Best-effort server revocation so both access and refresh tokens stop working immediately.
    void send('POST', '/api/auth/logout', { body: { refreshToken: tokens.refreshToken } }).catch(() => {});
  }
}

export function register(email: string, username: string, password: string): Promise<void> {
  return send('POST', '/api/account/register', { body: { email, username, password } });
}

export function resendVerification(email: string): Promise<void> {
  return send('POST', '/api/account/resend-verification', { body: { email } });
}

export function forgotPassword(email: string): Promise<void> {
  return send('POST', '/api/account/forgot-password', { body: { email } });
}

// The emailed links (deckino.com/verify-email and /reset-password), opened in the app through App Links (A8). A bad or
// expired link is a 400 without field errors.
export function verifyEmail(userId: string, token: string): Promise<void> {
  return send('POST', '/api/account/verify-email', { body: { userId, token } });
}

export function resetPassword(userId: string, token: string, password: string): Promise<void> {
  return send('POST', '/api/account/reset-password', { body: { userId, token, password } });
}

// A new username or password ends every other session; this one gets a fresh token pair back.
export async function changeUsername(username: string): Promise<void> {
  const answer = await send('PUT', '/api/account/username', { body: { username } });
  if ('accessToken' in answer) setTokens(answer); // the website gets its account back instead
  queryClient.setQueryData<Account>(['account'], (prev) => (prev ? { ...prev, username, pickUsername: false } : prev));
  await queryClient.invalidateQueries({ queryKey: ['account'] });
}

export async function changeAvatar(scryfallId: string | null, crop?: AvatarCrop): Promise<Account> {
  const body =
    scryfallId === null
      ? { scryfallId: null }
      : { scryfallId, x: crop?.x ?? 0.5, y: crop?.y ?? 0.5, zoom: crop?.zoom ?? 1 };
  const updated = await send('PUT', '/api/account/avatar', { body });
  queryClient.setQueryData<Account>(['account'], updated);
  return updated;
}

export async function changePassword(currentPassword: string, newPassword: string): Promise<void> {
  const answer = await send('PUT', '/api/account/password', { body: { currentPassword, newPassword } });
  if (answer) setTokens(answer); // the website gets 204
}

export async function deleteAccount(password: string): Promise<void> {
  await send('DELETE', '/api/account', { body: { password } });
}
