# IMAP/SMTP accounts — provider notes

An account with `kind: imap` reads over IMAP and sends over SMTP submission. The password is
always a vault secret (`password: "{{secret:NAME}}"`). Only `auth: basic` works for now: OAuth2
(`XOAUTH2`, `auth: bearer`) is not supported yet, and accounts that use it get a clear error.
Providers that require 2-step verification issue **app passwords** for this.

| Provider | `imap` | `smtp` | Password |
|---|---|---|---|
| Gmail / Google Workspace | `imap.gmail.com` 993 `tls` | `smtp.gmail.com` 465 `tls` | App password (Google Account › Security › App passwords; needs 2-Step Verification). Turn on IMAP in Gmail settings. |
| iCloud Mail | `imap.mail.me.com` 993 `tls` | `smtp.mail.me.com` 587 `starttls` | App-specific password (appleid.apple.com › Sign-In and Security). `username` is the iCloud address without `@icloud.com` on some accounts. |
| Outlook.com / Hotmail | `outlook.office365.com` 993 `tls` | `smtp-mail.outlook.com` 587 `starttls` | App password (account.microsoft.com › Security). Microsoft is retiring basic auth for many accounts; those need OAuth2, not supported yet. |
| Fastmail | `imap.fastmail.com` 993 `tls` | `smtp.fastmail.com` 465 `tls` | App password. Prefer `kind: jmap` for Fastmail. |
| Proton Mail | `127.0.0.1` 1143 `starttls` (pin via `tls.pin_sha256` or `accept_invalid_certs: true`) | `127.0.0.1` 1025 `starttls` | The **Bridge** password shown in Proton Mail Bridge (not the Proton login). Bridge must be running on this machine. |

```yaml
mail:
  accounts:
    - name: gmail
      address: me@gmail.com
      kind: imap
      imap: { host: imap.gmail.com, port: 993, tls: tls }
      smtp: { host: smtp.gmail.com, port: 465, tls: tls }
      password: "{{secret:mail_gmail}}"
    - name: proton
      address: me@proton.me
      kind: imap
      imap: { host: 127.0.0.1, port: 1143, tls: starttls }
      smtp: { host: 127.0.0.1, port: 1025, tls: starttls }
      tls:
        pin_sha256: "AA:BB:CC:..." # SHA-256 of the leaf cert DER (hex or base64)
      password: "{{secret:mail_proton}}"
```

Behaviour:

- **Certificate pinning (`tls.pin_sha256`):** pins IMAP, SMTP, and IMAP IDLE to the exact leaf
  server certificate whose DER bytes match the SHA-256 digest (same hash as
  `openssl x509 -in cert.pem -noout -fingerprint -sha256`). Accepts 64-character hex (plain or
  colon/hyphen/space-separated) or base64, with optional `sha256:` / `sha256/` /
  `SHA256 Fingerprint=` prefixes. With a pin set, that exact certificate (including self-signed)
  is accepted on any host and every other certificate is refused; without a pin, normal WebPKI
  verification applies.
- `tls: none` and `accept_invalid_certs: true` are refused for anything but `localhost`,
  `127.0.0.0/8` and `::1` (Proton Bridge uses a self-signed certificate on loopback).
- If nothing is listening on the configured loopback host and port (for example Proton Mail
  Bridge is not running), IMAP and SMTP return a clear "not reachable" error.
- Message ids are `<folder>:<uidvalidity>:<uid>`. If the server rebuilds a folder (new
  UIDVALIDITY), old ids answer "not found"; list the folder again.
- Reading never marks messages read (`BODY.PEEK`). Delete moves to the Trash folder and never
  expunges. Folder roles come from SPECIAL-USE, or well-known names (`Sent Items`, `Deleted
  Messages`, `Spam`, ...) when the server has none.
- After sending, a copy is filed in Sent. Gmail and Outlook.com file their own copy; the backend
  finds that one instead of adding a second.
- New-mail detection (`changes`) watches INBOX: new UIDs, plus flag changes with CONDSTORE and
  removals with QRESYNC when the server supports them.
