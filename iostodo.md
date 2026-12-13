# iOS Release Todo

Step-by-step checklist to take `Deckino.App` from Android-only to TestFlight and public App Store release.

---

## Phase 1: Apple Developer & App Store Connect Setup

- [x] **Enrol in the Apple Developer Program** ($99/year) if not already active.
- [x] **Create the App ID** in Apple Developer (`com.deckino.app`).
  - Enable **Associated Domains** (for Universal Links).
  - *(Later, if adding iOS Share Extension)* Create a second App ID (`com.deckino.app.ShareExtension`) and an App Group (`group.com.deckino.app`) attached to both.
  - *(Later, if adding Google Sign-In on iOS)* Enable **Sign in with Apple**.
- [x] **Create the app record in App Store Connect** for `com.deckino.app`.
  - **Apple Team ID:** `3356BJM496`
  - **App Store Connect App ID (`ascAppId`):** `6844508816`

---

## Phase 2: App Config & iOS Code Fixes (Pre-TestFlight)

### Expo & EAS configuration
- [x] **Update `ios` config in `Deckino.App/app.json`**:
  - Added `"bundleIdentifier": "com.deckino.app"`.
  - Added `"buildNumber": "5"` (kept in sync with Android `versionCode`, matching `eas.json`'s `"appVersionSource": "local"` and `"autoIncrement": false`).
  - Added `"ITSAppUsesNonExemptEncryption": false` under `ios.infoPlist` to skip the export-compliance prompt on every TestFlight/App Store upload.
  - Added `"associatedDomains": ["applinks:deckino.com"]` under `ios`.
- [x] **Bundle Lexend and Bricolage Grotesque fonts on iOS**:
  - Added `"ios": { "fonts": [...] }` in `Deckino.App/app.json` under the `expo-font` plugin pointing to all 7 `.ttf` files.
  - Fixed `fonts.heading` in `Deckino.App/src/theme.ts` to use `'Bricolage Grotesque'` on iOS (matching the TTF family name) and `'Bricolage'` on Android.
- [x] **Configure EAS iOS submission & release automation**:
  - Added `submit.production.ios` (`ascAppId: "6844508816"`, `appleTeamId: "3356BJM496"`) in `Deckino.App/eas.json`.
  - Added `"release:ios": "npx eas-cli@latest build --platform ios --profile production --submit"` to `Deckino.App/package.json`.
  - Added `scripts/submit-app-ios.ps1` and updated `scripts/submit-app-android.ps1` so both refresh `.onnx` models via `ensure-*.ps1`, bump `version`, `android.versionCode`, and `ios.buildNumber` together, commit `app.json`, and run EAS build + submit.

### Code fixes for iOS
- [x] **Fix hardcoded Google Play forced-update screen** in `Deckino.App/src/app/_layout.tsx` (`UpdateRequired`):
  - Switches copy and link on `Platform.OS` (`https://apps.apple.com/app/id6844508816` on iOS).
- [x] **Fix 2-plane YUV chroma order (NV12 vs NV21)** in `Deckino.App/src/extraction/cpu-letterbox.ts`:
  - Uses NV12 (`u = [0], v = [1]`) on iOS and NV21 (`v = [0], u = [1]`) on Android in both `letterboxYuvToPlanarRgb` and `stretchFrameToPlanarRgbU8`.
- [x] **Fix `KeyboardAvoidingView` on iOS**:
  - Updated `Deckino.App/src/components/form.tsx` and `Deckino.App/src/app/import.tsx` to use `behavior={Platform.OS === 'ios' ? 'padding' : 'height'}` with header `keyboardVerticalOffset`.
- [x] **Add Privacy Policy link in-app**:
  - Added a "Privacy policy" row in `Deckino.App/src/app/profile.tsx` (About section) opening `https://deckino.com/privacy`.
- [x] **Run TypeScript check & ESLint** on modified files in `Deckino.App` (`tsc --noEmit` passed; zero new ESLint issues).

---

## Phase 3: First EAS iOS Build & TestFlight Verification

- [x] **Trigger the first EAS iOS build** from `Deckino.App` (`0.1.5 (6)` built & submitted via EAS; iOS Distribution Certificate reused, Provisioning Profile and ASC API Key stored).
- [x] **Verify CocoaPods & `onnxruntime-react-native` during the build**:
  - Resolved Microsoft ONNX Runtime issue #34408 (`download.onnxruntime.ai` TLS cert mismatch) via `scripts/setup-ort-ios-pod.mjs` (`eas-build-pre-install`) + `plugins/with-ort-local-pod.js` (official Microsoft NuGet `1.30.0`, SHA-512 verified).
  - Updated SDK 57 patch versions (`expo install --fix`, `expo-doctor` 21/21 passing) so `@expo/ui` and `expo-modules-core` match cleanly.
- [ ] **Invite TestFlight testers** (e.g. Nathan on iPhone SE 3) once Apple finishes processing the build (~5–15 min).
- [ ] **Verify on a real iPhone**:
  - [ ] App launches cleanly, Lexend & Bricolage Grotesque fonts render properly, icons render cleanly.
  - [ ] `onnxruntime-react-native` initializes without crashing through RN 0.86's `RCTBridgeProxy` interop.
  - [ ] Camera scanner works: live preview, frame orientation, corner overlay alignment, Metal GPU resizer (`pixelFormat: 'native'`) and CPU fallback (`yuv`), tap-to-focus, scan sound (respects iOS silent switch), and haptics.
  - [ ] Benchmark ONNX execution providers on iPhone: compare current `xnnpack` vs. adding `coreml` in `Deckino.App/src/extraction/session.ts` for speed, accuracy, and thermals.
  - [ ] Forms & keyboard avoidance work cleanly on Sign In, Register, Forgot Password, Delete Account, and Import Deck (including `File.pickFileAsync` via iOS Files picker and Paste).
  - [ ] Export/share deck & binder (`shareFile` via iOS share sheet) works.
  - [ ] Account flows: register, sign in, change username/password, sign out, delete account.
  - [ ] Check small-screen layout on iPhone SE 3 (4.7" display, no notch / home button safe area insets).

---

## Phase 4: Universal Links (API + App)

- [x] **Serve Apple App Site Association from `Deckino.Api`**:
  - Added `GET /.well-known/apple-app-site-association` in `Deckino.Api/Hosting/AppConfig.cs` returning `application/json` (defaults to `3356BJM496.com.deckino.app`; overridable via Railway variable `App__AppleAppIds`) for `/deck/*`, `/binder/*`, `/cards/*`, `/verify-email`, `/reset-password`.
- [x] **Deploy `Deckino.Api`** (committed & pushed to `main` so Railway deploys the new AASA endpoint).
- [ ] **Verify on iPhone**:
  - [x] Confirmed `https://deckino.com/.well-known/apple-app-site-association` returns valid JSON with `200 OK` and `Content-Type: application/json` (`3356BJM496.com.deckino.app`).
  - [ ] Tap verification email, password reset email, and shared deck/binder/card links on iPhone and confirm they open directly in Deckino.

---

## Phase 5: Optional Parity Features (Before or After v1 Launch)

These are **not required** for an initial App Store release (email/password sign-in and in-app scanning/import already pass review), so decide whether to include them in v1 or v1.1:

- [ ] **iOS Incoming Share Extension ("Share to Deckino" for photos & decklists)**:
  - Add `ios` configuration under `expo-sharing` in `Deckino.App/app.json` (`enabled: true`, `extensionBundleIdentifier`, `appGroupId`, `activationRule` for images + text).
  - Configure the Share Extension App ID + App Group provisioning in Apple Developer / EAS.
  - Test sharing a card photo from iOS Photos into Deckino (`shared-scan.tsx` / `scanStill`) and sharing a text decklist into `import.tsx`.
- [ ] **Google Sign-In + Sign in with Apple on iOS** *(Apple Guideline 4.8: if Google Sign-In is offered on iOS, Sign in with Apple is mandatory)*:
  - Implement iOS Google Sign-In (either via `modules/google-sign-in` iOS target or `@react-native-google-signin/google-signin`) with an iOS OAuth Client ID in Google Cloud Console.
  - Install and configure `expo-apple-authentication` and add an Apple button to `OAuthButtons` in `Deckino.App/src/components/form.tsx`.
  - Add native `POST /api/auth/apple` (+ nonce/identity token validation) in `Deckino.Api/Accounts/ExternalLogins.cs` (currently Apple auth is web-only).
  - **Guideline 5.1.1(v) token revocation**: when a Sign in with Apple user deletes their account in `Deckino.Api/Accounts/AccountEndpoints.cs`, revoke their Apple token via Apple's `/auth/revoke` endpoint.

---

## Phase 6: App Store Listing, Review & Launch

- [ ] **Generate App Store screenshots**:
  - Capture iPhone screenshots (6.9" / 6.5" required; reuse framing approach from `Deckino.App/store/make_store_images.py`).
- [ ] **Complete App Store Connect metadata**:
  - Name, subtitle, description, keywords, category, age rating.
  - Support URL (`https://deckino.com` or support page) and Privacy Policy URL (`https://deckino.com/privacy`).
  - App Privacy ("nutrition label"): declare account info (email, username), optional opt-in training photos, and diagnostic logs, matching `Deckino.Web/src/legal/Legal.tsx`.
  - App Review Notes: provide demo account credentials so reviewers can test signed-in features (binders, decks, wishlist, account deletion), and briefly note that scanning runs on-device and training photo uploads are opt-in.
- [ ] **Submit production build for App Store Review** (`eas submit --platform ios`).
- [ ] **Update website once approved**:
  - Replace the "Coming soon" App Store badge in `Deckino.Web/src/pages/Landing.tsx` with the live App Store link.
  - Update `AppPlan.md` and `NathanTodo.md`.

---

## Already Ready (No Work Needed)

- **App icon** (`Deckino.App/assets/images/icon.png`): 1024×1024 RGB, no alpha channel.
- **In-app account deletion** (`Deckino.App/src/app/account/delete.tsx`): satisfies Apple Guideline 5.1.1(v) for email/password accounts.
- **Permissions**: `NSCameraUsageDescription` is set and `expo-audio` microphone permission is disabled.
- **Icons**: Material Symbols font (`Deckino.App/src/components/icon.tsx`) works identically on iOS.
- **Privacy manifests**: RN and Expo core packages already bundle their `PrivacyInfo.xcprivacy` files.
- **Bundle size**: Bundled ONNX models + labels total ~75 MB (well under Apple's 200 MB cellular threshold).
