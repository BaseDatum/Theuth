# Fixture sources

Every file here is generated locally by `gen.sh` (OpenSSL 4.1, OpenSSH ssh-keygen, GnuPG 2.5, and `mk_misc.py`
for the `.lnk` and `.torrent` files). No file was downloaded. All keys are throwaway test keys that protect nothing;
the PKCS#12 / encrypted-key password is `fixture`. Licence: same as this repository (AGPL-3.0-or-later).

Expected values the tests compare against come from the generating tools, not from the parser under test:
`rsa-cert.sha256` (openssl x509 -fingerprint), `*.pin` (openssl pkey | dgst), `openssh-ed25519.fp`
(ssh-keygen -l), `ed25519.fpr` / `ed25519-sub.keyid` (gpg --with-colons), `misc.expected.json` (mk_misc.py).
