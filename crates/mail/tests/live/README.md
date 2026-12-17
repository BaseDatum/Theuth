# Local Stalwart for the mail live tests

Stalwart (one binary: JMAP, IMAP, SMTP) on 127.0.0.1 high ports, plain text, two users. Tested
with v1.3.1 (`stalwart-x86_64-apple-darwin`, runs under Rosetta on Apple Silicon; Linux builds
for aarch64/x86_64 exist too).

```sh
mkdir -p /tmp/stalwart/live/data && cd /tmp/stalwart
curl -sL -o s.tgz https://github.com/stalwartlabs/stalwart/releases/download/v1.3.1/stalwart-x86_64-apple-darwin.tar.gz
tar xzf s.tgz && chmod +x stalwart
echo '{"@type":"RocksDb","path":"/tmp/stalwart/live/data"}' > live/config.json

# 1. recovery mode: management API only, on 18480
STALWART_RECOVERY_MODE=1 STALWART_RECOVERY_ADMIN=admin:adminpw \
STALWART_RECOVERY_MODE_PORT=18480 STALWART_RECOVERY_MODE_BIND=127.0.0.1 \
  ./stalwart --config live/config.json > live/recovery.log 2>&1 &
echo $! > live/recovery.pid; sleep 10
python3 <repo>/crates/mail/tests/live/stalwart-provision.py 18480 admin:adminpw
kill $(cat live/recovery.pid)

# 2. normal start with the provisioned listeners
./stalwart --config live/config.json > live/server.log 2>&1 & echo $! > live/server.pid
```

| | |
|---|---|
| JMAP | `http://127.0.0.1:18481` (session `/.well-known/jmap` → `/jmap/session`) |
| IMAP | `127.0.0.1:18143`, `tls: none` (loopback) |
| SMTP submission | `127.0.0.1:18587`, `tls: none`, AUTH PLAIN/LOGIN |
| SMTP (MX) | `127.0.0.1:18025` |
| Users | `alice@example.test` / `alice-Tangerine-Quokka-47`, `bob@example.test` / `bob-Tangerine-Quokka-47` (login is the address) |

Mail between the two users is delivered locally. Run the tests, then stop it:

```sh
cargo test -p mail -- --ignored jmap_live
kill $(cat /tmp/stalwart/live/server.pid); rm -rf /tmp/stalwart/live
```

Stalwart rejects common passwords (`invalidProperties: Password is too weak`), hence the long ones.
