import { requireOptionalNativeModule } from 'expo';

// Android's Google sign-in sheet (android/…/GoogleSignInModule.kt). Null where the build has no such module: iOS for
// now, or a dev client built before it was added.
interface GoogleSignIn {
  /** Google's ID token for the chosen account bound to nonce, or null when the person closed the sheet. */
  signIn(serverClientId: string, nonce: string): Promise<string | null>;
}

export default requireOptionalNativeModule<GoogleSignIn>('DeckinoGoogleSignIn');
