package com.deckino.googlesignin

import androidx.credentials.CredentialManager
import androidx.credentials.CustomCredential
import androidx.credentials.GetCredentialRequest
import androidx.credentials.exceptions.GetCredentialCancellationException
import androidx.credentials.exceptions.NoCredentialException
import com.google.android.libraries.identity.googleid.GetGoogleIdOption
import com.google.android.libraries.identity.googleid.GetSignInWithGoogleOption
import com.google.android.libraries.identity.googleid.GoogleIdTokenCredential
import expo.modules.kotlin.exception.CodedException
import expo.modules.kotlin.functions.Coroutine
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition

// Sign in with Google through Android's Credential Manager: the bottom sheet of the phone's Google accounts.
class GoogleSignInModule : Module() {
  override fun definition() = ModuleDefinition {
    Name("DeckinoGoogleSignIn")

    // Google's ID token for the chosen account, issued to serverClientId (the website's Google client, which the API
    // checks it against) and bound to nonce, or null when the person closed the sheet.
    AsyncFunction("signIn") Coroutine { serverClientId: String, nonce: String ->
      val activity = appContext.currentActivity
        ?: throw CodedException("ERR_NO_ACTIVITY", "The app isn't in front.", null)
      val manager = CredentialManager.create(activity)
      val sheet = GetGoogleIdOption.Builder()
        .setServerClientId(serverClientId)
        .setNonce(nonce)
        .setFilterByAuthorizedAccounts(false) // every account on the phone, not only ones used with Deckino before
        .build()
      try {
        val credential = try {
          manager.getCredential(activity, GetCredentialRequest.Builder().addCredentialOption(sheet).build()).credential
        } catch (e: NoCredentialException) {
          // No Google account on the phone, or the sheet is cooling down after being dismissed a few times: Google's
          // own sign-in dialog, which can also add an account.
          val dialog = GetSignInWithGoogleOption.Builder(serverClientId)
            .setNonce(nonce)
            .build()
          manager.getCredential(activity, GetCredentialRequest.Builder().addCredentialOption(dialog).build()).credential
        }
        if (credential !is CustomCredential || credential.type != GoogleIdTokenCredential.TYPE_GOOGLE_ID_TOKEN_CREDENTIAL) {
          throw CodedException("ERR_GOOGLE_SIGN_IN", "Unexpected credential type ${credential.type}.", null)
        }
        GoogleIdTokenCredential.createFrom(credential.data).idToken
      } catch (e: GetCredentialCancellationException) {
        null
      }
    }
  }
}
