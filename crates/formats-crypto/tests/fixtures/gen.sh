#!/usr/bin/env bash
# Regenerates every fixture in this directory from throwaway keys (openssl, ssh-keygen, gpg, python3).
# None of these keys protect anything; they exist only to be parsed by the tests.
set -euo pipefail
cd "$(dirname "$0")"
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

# --- X.509: self-signed RSA leaf, EC CA + leaf chain, CSR, CRL
openssl req -x509 -newkey rsa:2048 -nodes -keyout rsa-key.pem -out rsa-cert.pem -days 3650 \
  -subj "/C=US/O=Theuth Test/CN=rsa.example.com" \
  -addext "subjectAltName=DNS:rsa.example.com,DNS:www.rsa.example.com,IP:192.0.2.7" 2>/dev/null
openssl x509 -in rsa-cert.pem -outform DER -out rsa-cert.der
openssl ecparam -name prime256v1 -genkey -noout -out "$T/ca.key"
openssl req -x509 -new -key "$T/ca.key" -out "$T/ca.pem" -days 3650 -subj "/O=Theuth Test/CN=Theuth Test CA" \
  -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"
openssl ecparam -name secp384r1 -genkey -noout -out ec-key.pem
openssl req -new -key ec-key.pem -out leaf.csr -subj "/O=Theuth Test/CN=leaf.example.com" \
  -addext "subjectAltName=DNS:leaf.example.com,email:ops@example.com" -addext "extendedKeyUsage=serverAuth"
printf 'subjectAltName=DNS:leaf.example.com\nextendedKeyUsage=serverAuth,clientAuth\nbasicConstraints=CA:FALSE\n' > "$T/ext"
openssl x509 -req -in leaf.csr -CA "$T/ca.pem" -CAkey "$T/ca.key" -CAcreateserial -out "$T/leaf.pem" -days 825 -extfile "$T/ext" 2>/dev/null
cat "$T/leaf.pem" "$T/ca.pem" > chain.pem
cat "$T/leaf.pem" ec-key.pem > bundle-with-key.pem
# CRL from the CA with one revoked serial
mkdir -p "$T/ca"; : > "$T/ca/index.txt"; echo 1000 > "$T/ca/crlnumber"
printf 'V\t301231000000Z\t\t0A\tunknown\t/CN=revoked\n' > "$T/ca/index.txt"
sed -i '' 's/^V/R/; s/\t\t0A/\t251201000000Z\t0A/' "$T/ca/index.txt" 2>/dev/null || sed -i 's/^V/R/; s/\t\t0A/\t251201000000Z\t0A/' "$T/ca/index.txt"
cat > "$T/ca.cnf" <<EOF
[ca]
default_ca = d
[d]
database = $T/ca/index.txt
crlnumber = $T/ca/crlnumber
default_md = sha256
default_crl_days = 30
EOF
openssl ca -config "$T/ca.cnf" -gencrl -keyfile "$T/ca.key" -cert "$T/ca.pem" -out ca.crl 2>/dev/null

# --- keys
openssl pkey -in rsa-key.pem -traditional -out rsa-key-pkcs1.pem
openssl pkey -in rsa-key.pem -pubout -out rsa-pub.pem
openssl pkey -in rsa-key.pem -outform DER -out rsa-key.der
openssl pkey -in rsa-key.pem -out rsa-key-enc.pem -aes256 -passout pass:fixture
openssl genpkey -algorithm ed25519 -out ed25519-key.pem
ssh-keygen -q -t ed25519 -N '' -C 'test@theuth' -f "$T/id_ed25519"
cp "$T/id_ed25519" openssh-ed25519; cp "$T/id_ed25519.pub" openssh-ed25519.pub
ssh-keygen -q -t rsa -b 3072 -N '' -C 'rsa@theuth' -f "$T/id_rsa"; cp "$T/id_rsa.pub" openssh-rsa.pub
ssh-keygen -l -E sha256 -f openssh-ed25519.pub | awk '{print $2}' > openssh-ed25519.fp

# Expected values computed by openssl, independent of the parser under test
openssl x509 -in rsa-cert.pem -noout -fingerprint -sha256 | cut -d= -f2 > rsa-cert.sha256
openssl pkey -in rsa-key.pem -pubout -outform DER | openssl dgst -sha256 -binary | base64 > rsa-key.pin
openssl pkey -in ec-key.pem -pubout -outform DER | openssl dgst -sha256 -binary | base64 > ec-key.pin

# --- PKCS#7 JAR signature block (detached signature over a .SF file) and a .p7b cert bundle
printf 'Signature-Version: 1.0\r\nCreated-By: theuth test\r\n\r\n' > "$T/CERT.SF"
openssl smime -sign -binary -noattr -in "$T/CERT.SF" -signer rsa-cert.pem -inkey rsa-key.pem -outform DER -out CERT.RSA
openssl crl2pkcs7 -nocrl -certfile chain.pem -outform DER -out chain.p7b

# --- PKCS#12: PBES2/AES (password "fixture") and unencrypted
openssl pkcs12 -export -inkey rsa-key.pem -in rsa-cert.pem -name "theuth test" -passout pass:fixture -out rsa.p12
openssl pkcs12 -export -inkey rsa-key.pem -in rsa-cert.pem -name "plain" -keypbe NONE -certpbe NONE -nomac -passout pass: -out plain.pfx

# --- mobileprovision: BER (indefinite-length, -stream) CMS SignedData around an XML plist
cat > "$T/profile.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>AppIDName</key><string>Theuth Test</string>
  <key>ApplicationIdentifierPrefix</key><array><string>ABCDE12345</string></array>
  <key>CreationDate</key><date>2026-01-01T00:00:00Z</date>
  <key>Platform</key><array><string>iOS</string></array>
  <key>DeveloperCertificates</key><array><data>CERTB64</data></array>
  <key>Entitlements</key>
  <dict>
    <key>application-identifier</key><string>ABCDE12345.com.example.theuth</string>
    <key>get-task-allow</key><true/>
    <key>keychain-access-groups</key><array><string>ABCDE12345.*</string></array>
    <key>com.apple.developer.team-identifier</key><string>ABCDE12345</string>
  </dict>
  <key>ExpirationDate</key><date>2027-01-01T00:00:00Z</date>
  <key>Name</key><string>Theuth Test Development</string>
  <key>ProvisionedDevices</key><array><string>00008030-0000000000000001</string><string>00008030-0000000000000002</string></array>
  <key>TeamIdentifier</key><array><string>ABCDE12345</string></array>
  <key>TeamName</key><string>Theuth Test Team</string>
  <key>TimeToLive</key><integer>365</integer>
  <key>UUID</key><string>12345678-1234-1234-1234-123456789abc</string>
  <key>Version</key><integer>1</integer>
</dict>
</plist>
EOF
B64=$(base64 < rsa-cert.der | tr -d '\n')
sed -i '' "s|CERTB64|$B64|" "$T/profile.plist" 2>/dev/null || sed -i "s|CERTB64|$B64|" "$T/profile.plist"
openssl cms -sign -stream -nodetach -binary -in "$T/profile.plist" -signer rsa-cert.pem -inkey rsa-key.pem \
  -outform DER -out test.mobileprovision

# --- OpenPGP: ed25519 + rsa3072 keys, armored and binary public exports, a secret-key export, an encrypted
# message and a detached signature
export GNUPGHOME="$T/gnupg"; mkdir -m 700 "$GNUPGHOME"
gpg -q --batch --passphrase '' --quick-gen-key 'Theuth Test <test@example.com>' ed25519 sign never
FPR=$(gpg --batch --with-colons --list-keys test@example.com | awk -F: '/^fpr/{print $10; exit}')
gpg -q --batch --passphrase '' --quick-add-key "$FPR" cv25519 encr never
gpg -q --batch --passphrase '' --quick-gen-key 'RSA Test <rsa@example.com>' rsa3072 sign never
gpg --batch --armor --export test@example.com > ed25519.asc
gpg --batch --export test@example.com > ed25519.gpg
gpg --batch --pinentry-mode loopback --passphrase '' --export-secret-keys test@example.com > ed25519-secret.pgp
gpg --batch --export rsa@example.com > rsa.pub.gpg
printf 'hello\n' > "$T/msg"
rm -f message.gpg msg.sig
gpg -q --batch --trust-model always -r test@example.com -o message.gpg -e "$T/msg"
gpg -q --batch --pinentry-mode loopback --passphrase '' -u test@example.com -o msg.sig --detach-sign "$T/msg"
echo "$FPR" > ed25519.fpr
gpg --batch --with-colons --list-keys test@example.com | awk -F: '/^sub/{print $5; exit}' > ed25519-sub.keyid

# --- .lnk and .torrent (spec-built by python; see mk_misc.py)
python3 mk_misc.py
