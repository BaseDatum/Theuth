# Push Notifications — Owner Setup Checklist

Ordered checklist for every manual portal, console, keystore, credential, and deploy step required to enable iOS (APNs) and Android (FCM) push notifications on `relay.theuth.io`.

Design reference: [`docs/design/42-push.md`](./design/42-push.md) · Build contract: [`docs/design/42-push-contract.md`](./design/42-push-contract.md).

> **Security invariant:** Never commit an APNs `.p8` key, a Firebase service-account JSON, `google-services.json`, or an Android upload keystore to git. Keep every key in your password manager / encrypted local store and ship relay credentials only through `deploy/do/scripts/deploy.sh`.

Until push credentials are set on the relay, the engine carries on silently without delivering remote pushes: iOS and Android phones receive nothing (mobile apps do not raise local notifications), while desktop apps and companions show their local fallback notifications for alert-bearing attention items only.

---

## Summary of Inputs You Will Collect

| Platform | File / Env Var | Where It Goes |
|---|---|---|
| Apple APNs | `AuthKey_<KEY_ID>.p8` (`THEUTH_RELAY_APNS_KEY_FILE`) | Streamed by `deploy.sh` → `/srv/theuth/secrets/relay/apns.p8` (mounted at `/run/secrets/theuth-relay/apns.p8`) |
| Apple APNs | `THEUTH_RELAY_APNS_KEY_ID` | 10-char Key ID from Apple Developer Portal |
| Apple APNs | `THEUTH_RELAY_APNS_TEAM` | 10-char Team ID (`8H548FVL95`) |
| Apple APNs | `THEUTH_RELAY_APNS_TOPICS` | `io.theuth.ios` (default) |
| Firebase FCM | `google-services.json` | Local build machine only: `crates/desktop/gen/android/app/google-services.json` (gitignored) |
| Firebase FCM | `fcm-service-account.json` (`THEUTH_RELAY_FCM_CREDENTIALS_FILE`) | Streamed by `deploy.sh` → `/srv/theuth/secrets/relay/fcm.json` (mounted at `/run/secrets/theuth-relay/fcm.json`) |
| Firebase FCM | `THEUTH_RELAY_FCM_PACKAGES` | `io.theuth.android` (default) |
| Relay signing | `THEUTH_RELAY_PUSH_KEY` *(optional)* | 43-char base64url (no pad) 32-byte Ed25519 seed; if unset, derived from `THEUTH_RELAY_COOKIE_SECRET` |
| Play signing | `ANDROID_KEYSTORE`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` | Local `.env.signing` (gitignored; template in `.env.signing.example`) |

---

## 1. Apple Developer Portal (iOS / APNs)

Follow steps **1.1 → 1.2 → 1.3 strictly in order**.

### 1.1 Enable Push Notifications on App ID `io.theuth.ios`

1. Sign in to [Apple Developer — Certificates, Identifiers & Profiles](https://developer.apple.com/account/resources/identifiers/list) under Team **`8H548FVL95`**.
2. Open **Identifiers** and select App ID **`io.theuth.ios`**.
3. Under **Capabilities**, check **Push Notifications** and click **Save** (confirm modifying the App ID; any existing provisioning profiles will be marked invalid and regenerated automatically by Xcode Cloud Signing on the next build).

### 1.2 Create the APNs Auth Key (`.p8`)

A single `.p8` key serves both APNs sandbox (`api.sandbox.push.apple.com`) and production (`api.push.apple.com`) for every bundle ID under the team.

1. In [Apple Developer — Keys](https://developer.apple.com/account/resources/authkeys/list), click **`+`** to create a new key.
2. Name it (e.g. `theuth-relay APNs`), check **Apple Push Notifications service (APNs)**, and click **Continue** → **Register**.
3. Record:
   - **Key ID** (10 characters) → `THEUTH_RELAY_APNS_KEY_ID`
   - **Team ID** (`8H548FVL95`) → `THEUTH_RELAY_APNS_TEAM`
4. Click **Download** to save `AuthKey_<KEY_ID>.p8` (Apple only lets you download it once). Store it outside the repo (e.g. `~/.secrets/theuth/AuthKey_<KEY_ID>.p8`, mode `0600`).

References:
- [Establishing a Token-Based Connection to APNs](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns)
- [Registering Your App with APNs](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns)

### 1.3 Add `aps-environment` to `desktop_iOS.entitlements` *(ONLY AFTER Step 1.1)*

> **Why this MUST come after Step 1.1:** `.github/workflows/release.yml` (`build-ios` → `publish-ios`, running `./scripts/package-ios.sh` with `THEUTH_IOS_CLOUD_SIGN=1`) automatically archives, cloud-signs via App Store Connect, and uploads a TestFlight IPA on every `v*` tag. If `aps-environment` is committed to `desktop_iOS.entitlements` before Push Notifications is enabled on App ID `io.theuth.ios` in the Apple Developer Portal, App Store Connect Cloud Signing fails provisioning profile generation and breaks `publish-ios` CI.

Once Step 1.1 is saved, add the two-line `aps-environment` entry inside `<dict>` in `crates/desktop/gen/apple/desktop_iOS/desktop_iOS.entitlements`:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>com.apple.developer.associated-domains</key>
	<array>
		<string>applinks:relay.theuth.io</string>
	</array>
	<key>aps-environment</key>
	<string>development</string>
</dict>
</plist>
```

Keep `development` in the source `.entitlements` file so local debug builds signed with a development profile register with APNs sandbox (`sandbox: true`). During Xcode archive export / App Store Connect Cloud Signing for TestFlight and App Store distribution, Xcode re-signs the app with a distribution profile and rewrites `aps-environment` to `production` (tokens then register with `sandbox: false`).

Reference:
- [`aps-environment` Entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/aps-environment)

---

## 2. Google / Firebase (Android / FCM)

### 2.1 Create the Firebase Project and Register `io.theuth.android`

1. Open the [Firebase Console](https://console.firebase.google.com/) and create a project (e.g. `theuth`; Google Analytics is not required).
2. Click **Add app** → **Android**.
3. Set **Android package name** to **`io.theuth.android`** (must match `crates/desktop/tauri.android.conf.json` and `crates/desktop/gen/android/app/build.gradle.kts`).
4. Optionally add your upload / Play App Signing SHA-1 fingerprint, then click **Register app**.
5. Download **`google-services.json`** and place it on your build machine at the exact path expected by the Android scaffold:
   ```text
   crates/desktop/gen/android/app/google-services.json
   ```
   - **Never commit `google-services.json`.** It is listed in `.gitignore`.
   - `crates/desktop/gen/android/app/build.gradle.kts` applies `com.google.gms.google-services` only when `file("google-services.json").exists()`, so CI compiles cleanly without it.
   - `scripts/package-android.sh` refuses to package without `google-services.json` unless you explicitly pass `THEUTH_ANDROID_ALLOW_NO_FCM=1`.

Reference:
- [Add Firebase to your Android project](https://firebase.google.com/docs/android/setup)

### 2.2 Create a Least-Privilege Service Account for the Relay

Do **not** use the broad default Firebase Admin SDK service account. Create a dedicated service account holding only the FCM sending role:

1. In [Google Cloud Console — APIs & Services](https://console.cloud.google.com/apis/library/fcm.googleapis.com), select your Firebase project and verify **Firebase Cloud Messaging API** (`fcm.googleapis.com`) is **Enabled**.
2. Open **IAM & Admin → Service Accounts** (`https://console.cloud.google.com/iam-admin/serviceaccounts`) and click **Create Service Account**:
   - Name: `theuth-relay-fcm`
   - Role: **Firebase Cloud Messaging API Admin** (`roles/firebase.messagingAdmin`) — no other roles.
3. Open the newly created service account → **Keys** tab → **Add Key → Create new key → JSON**.
4. Save the downloaded JSON file outside the repo (e.g. `~/.secrets/theuth/fcm-service-account.json`, mode `0600`). Confirm it contains `client_email`, `private_key`, `token_uri`, and `project_id`.

References:
- [Authorize send requests (FCM HTTP v1)](https://firebase.google.com/docs/cloud-messaging/send/v1-api)
- [FCM REST v1 `projects.messages` (`fid` target)](https://firebase.google.com/docs/reference/fcm/rest/v1/projects.messages)
- [Manage FCM registration tokens](https://firebase.google.com/docs/cloud-messaging/manage-tokens)
- [Using OAuth 2.0 for Server to Server Applications](https://developers.google.com/identity/protocols/oauth2/service-account)

---

## 3. Google Play Console & Android Upload Keystore

### 3.1 Create the App in Play Console

1. Open [Google Play Console](https://play.google.com/console) and create an app with package / application ID **`io.theuth.android`**.
2. Opt in to **Play App Signing** (default for new apps).

### 3.2 Generate the Upload Keystore

Generate an upload keystore on your build machine (keep a secure offline backup — losing it requires a Play Support upload-key reset):

```sh
mkdir -p ~/.android
keytool -genkeypair -v \
  -keystore ~/.android/theuth-upload.jks \
  -keyalg RSA -keysize 2048 -validity 10000 \
  -alias upload
chmod 600 ~/.android/theuth-upload.jks
```

### 3.3 Configure `.env.signing` for `scripts/package-android.sh`

Copy `.env.signing.example` to `.env.signing` (gitignored) and fill in the Android upload-keystore variables:

```sh
ANDROID_KEYSTORE="$HOME/.android/theuth-upload.jks"
ANDROID_KEYSTORE_PASSWORD="..."
ANDROID_KEY_ALIAS="upload"
ANDROID_KEY_PASSWORD="..."
```

Ensure `crates/desktop/gen/android/app/google-services.json` is in place (Step 2.1), then build a signed release AAB with `./scripts/package-android.sh` (requires Android SDK/NDK and `rustup target add aarch64-linux-android`).

Reference:
- [Sign your app / Play App Signing](https://developer.android.com/studio/publish/app-signing)

---

## 4. Deploy Push Credentials to the DigitalOcean Droplet

`deploy/do/host/compose.yaml` configures `relay` with:
- Command flags: `--push-serve open --push-upstream none --proxy-hops 1`
  (Other relay push settings and their defaults: `--push-serve off|open|registered` / `THEUTH_RELAY_PUSH_SERVE`, default `off`; `--push-callers` / `THEUTH_RELAY_PUSH_CALLERS`, a YAML caller allowlist/quotas file reloaded on `SIGHUP`; `--push-max-per-sec` / `THEUTH_RELAY_PUSH_MAX_PER_SEC`, default `200`; `--proxy-hops` / `THEUTH_RELAY_PROXY_HOPS`, default `0`; `--push-upstream` / `THEUTH_RELAY_PUSH_UPSTREAM`, `none` disables forwarding.)
- Env paths inside container: `THEUTH_RELAY_APNS_KEY=/run/secrets/theuth-relay/apns.p8` and `THEUTH_RELAY_FCM_CREDENTIALS=/run/secrets/theuth-relay/fcm.json`
- Isolated read-only volume mount: `/srv/theuth/secrets/relay:/run/secrets/theuth-relay:ro` (kept separate from `/srv/theuth/secrets/tunzip-dns.json` so `relay` cannot read the Porkbun DNS secret)

Ensure `RELAY_IMAGE` points to a release built with design-42 push support (update `deploy/do/host/.env.example` or export `RELAY_IMAGE=...`), then export your existing droplet secrets alongside the push variables and run `deploy/do/scripts/deploy.sh`:

```sh
# Existing required droplet secrets (see deploy/do/README.md)
export PORKBUN_TUNZIP_APIKEY="..."
export PORKBUN_TUNZIP_SECRET="..."
export THEUTH_RELAY_COOKIE_SECRET="..."

# Optional existing DO OAuth / GHCR vars if used
# export THEUTH_DO_OAUTH_CLIENT_ID="..."
# export THEUTH_DO_OAUTH_CLIENT_SECRET="..."
# export GHCR_PULL_USER="..."
# export GHCR_PULL_TOKEN="..."

# Push credentials (design 42)
export THEUTH_RELAY_APNS_KEY_FILE="$HOME/.secrets/theuth/AuthKey_<KEY_ID>.p8"
export THEUTH_RELAY_APNS_KEY_ID="<10-char-key-id>"
export THEUTH_RELAY_APNS_TEAM="8H548FVL95"
export THEUTH_RELAY_APNS_TOPICS="io.theuth.ios"

export THEUTH_RELAY_FCM_CREDENTIALS_FILE="$HOME/.secrets/theuth/fcm-service-account.json"
export THEUTH_RELAY_FCM_PACKAGES="io.theuth.android"

# Optional: pin a dedicated Ed25519 push key (43-char base64url no-pad of 32 bytes).
# Leave unset to derive deterministically from THEUTH_RELAY_COOKIE_SECRET.
# export THEUTH_RELAY_PUSH_KEY=""

# Optional: override the relay image pin from deploy/do/host/.env.example
# export RELAY_IMAGE="ghcr.io/basedatum/theuth-relay:<tag>"

deploy/do/scripts/deploy.sh 209.38.160.174
```

*(Pass `--with-edge` as a second argument only if you also want to start/update `share-edge`.)*

What `deploy.sh` does on `209.38.160.174`:
1. Creates `/srv/theuth/secrets/relay` (`0700`, `65532:65532`).
2. Streams `THEUTH_RELAY_APNS_KEY_FILE` over stdin to `/srv/theuth/secrets/relay/apns.p8` atomically (`umask 077`, `chown 65532:65532`, `chmod 0400`, `mv`).
3. Streams `THEUTH_RELAY_FCM_CREDENTIALS_FILE` over stdin to `/srv/theuth/secrets/relay/fcm.json` identically.
4. Renders `/srv/theuth/app/.env` (`umask 077`) with `THEUTH_RELAY_APNS_KEY_ID`, `THEUTH_RELAY_APNS_TEAM`, `THEUTH_RELAY_APNS_TOPICS`, `THEUTH_RELAY_FCM_PACKAGES`, and `THEUTH_RELAY_PUSH_KEY`.
5. Pulls/restarts the compose stack (`docker compose up -d`), and when either `apns.p8` or `fcm.json` was streamed in this run, runs `docker compose up -d --force-recreate relay` so the container reloads the updated secret files.

Check startup logs to confirm both routes loaded cleanly (no missing-file warnings):

```sh
ssh root@209.38.160.174 'cd /srv/theuth/app && docker compose logs --tail=50 relay'
```

---

## 5. Verification

### 5.1 Discovery Endpoint (`GET https://relay.theuth.io/push/v1`)

```sh
curl -fsS https://relay.theuth.io/push/v1 | jq .
```

Expected response (`200 OK`, `cache-control: no-store`):

```json
{
  "versions": [1],
  "serve": "open",
  "max_hops": 3,
  "routes": [
    {"family": 1, "app": "io.theuth.ios", "sandbox": true},
    {"family": 2, "app": "io.theuth.android"}
  ]
}
```

### 5.2 Live Send Tests (`theuth-relay push send`)

`theuth-relay push send` signs a push record identically to a forwarding relay, prints `<status> <body>`, and exits `0` on `204` (non-zero otherwise):

```text
theuth-relay push send --to <url> \
  [--record <hex> | --family <1|2> --app <id> --token <hex|fid> --event <1|2|3> [--sandbox]] \
  [--push-key <path|seed>] [--hops <1..=3>]
```

Event codes: `1` = *Response ready*, `2` = *Needs you*, `3` = *Turn failed*.

1. **iOS (APNs, local Xcode dev build — sandbox):**
   ```sh
   theuth-relay push send \
     --to https://relay.theuth.io/push/v1 \
     --family 1 \
     --app io.theuth.ios \
     --token "<64-lowercase-hex-apns-token>" \
     --event 1 \
     --sandbox
   ```
   For a TestFlight / App Store build, omit `--sandbox`. Expect HTTP `204` (exit `0`) and a **theuth / Response ready** banner on the locked iPhone.

2. **Android (FCM — Firebase Installation ID):**
   ```sh
   theuth-relay push send \
     --to https://relay.theuth.io/push/v1 \
     --family 2 \
     --app io.theuth.android \
     --token "<fcm-installation-id>" \
     --event 2
   ```
   Expect HTTP `204` (exit `0`) and a **theuth / Needs you** banner on the backgrounded/locked Android phone (under the *Needs you* notification channel).

3. **Dead/bad token check (must return `410`):**
   ```sh
   theuth-relay push send \
     --to https://relay.theuth.io/push/v1 \
     --family 1 \
     --app io.theuth.ios \
     --token 0000000000000000000000000000000000000000000000000000000000000000 \
     --event 1 \
     --sandbox
   ```
   Expect HTTP `410 {"reason":"bad_token"}` (non-zero exit).

### 5.3 Relay Metrics (`/metrics`)

Inspect the push counters exposed by `relay.theuth.io`:

```sh
curl -fsS https://relay.theuth.io/metrics | grep '^push_'
```

All push metric names (contract §3.6):

| Metric | Meaning |
|---|---|
| `push_frames` | `0x05 PUSH` uplink frames received from engines |
| `push_sent_apns` | APNs `200` deliveries |
| `push_sent_fcm` | FCM `200` deliveries |
| `push_gone` | Provider/upstream `410` gone tokens (`unregistered` / `bad_token` / `wrong_app`) |
| `push_failed` | Provider or upstream errors (`401`, `403`, `502`, `503`, timeouts) |
| `push_dropped` | Dropped frames (queue full or no push capability/route) |
| `push_rejected` | Malformed, unsupported version, oversize, or loop records (`400`, `413`, `508`) |
| `push_no_route` | Unroutable `(family, app)` (`404 no_route`) |
| `push_forwarded` | Pushes forwarded to `--push-upstream` (always `0` on `relay.theuth.io`) |
| `push_rate_limited` | Provider or local bucket throttles (`429`) |
| `push_served_204`, `push_served_400`, `push_served_401`, `push_served_403`, `push_served_404`, `push_served_410`, `push_served_413`, `push_served_429`, `push_served_502`, `push_served_503`, `push_served_508` | `POST /push/v1` response counts by HTTP status |
| `push_callers` | Distinct Ed25519 caller keys seen in the last hour |
| `push_upstream_ok` | Upstream `/push/v1` discovery health gauge (`0` or `1`) |

After running the three checks in Step 5.2, confirm `push_sent_apns >= 1`, `push_sent_fcm >= 1`, `push_served_204 >= 2`, `push_served_410 >= 1`, `push_callers >= 1`, and `push_failed 0`.

### 5.4 Rotating Keys or Tightening Access Later

- **Rotate APNs `.p8` or FCM service-account JSON:** generate the new key in Apple Developer Portal / Google Cloud Console, re-run `deploy/do/scripts/deploy.sh 209.38.160.174` with the updated `THEUTH_RELAY_APNS_KEY_FILE` / `THEUTH_RELAY_APNS_KEY_ID` or `THEUTH_RELAY_FCM_CREDENTIALS_FILE` (`deploy.sh` automatically runs `docker compose up -d --force-recreate relay` whenever `apns.p8` or `fcm.json` is streamed so the rotated key takes effect even if `.env` and the image did not change), verify with Step 5.2, then revoke the old key in the portal.
- **Switch to registered-only callers:** if `push_callers` or `push_served_429` indicates abuse, mount a YAML caller list (`- { key: "<b64url>", name: "...", per_hour: 600 }`) via `--push-callers` (`THEUTH_RELAY_PUSH_CALLERS`, reloadable with `SIGHUP`) and switch `--push-serve open` to `--push-serve registered` in `deploy/do/host/compose.yaml`.
