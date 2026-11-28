#!/bin/sh
# Installs the newest negi release to $NEGI_PREFIX/bin (default ~/.local/bin): curl -fsSL <url> | sh
set -eu

prefix=${NEGI_PREFIX:-$HOME/.local}

case "$(uname -s)/$(uname -m)" in
  Darwin/arm64) platform=darwin-arm64 ;;
  Linux/x86_64) platform=linux-x86_64 ;;
  *)
    echo "no negi release for $(uname -s) $(uname -m); build it with: cargo install negi" >&2
    exit 1
    ;;
esac

# The newest release unless NEGI_VERSION names one: /releases/latest redirects to its tag.
version=${NEGI_VERSION:-$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/rifuki/negi/releases/latest | sed 's|.*/tag/v||')}
base=https://github.com/rifuki/negi/releases/download/v$version
name=negi-$version-$platform

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "$base/$name.tar.gz" -o "$tmp/$name.tar.gz"
curl -fsSL "$base/$name.tar.gz.sha256" -o "$tmp/$name.tar.gz.sha256"

check() { if command -v sha256sum >/dev/null; then sha256sum -c "$@"; else shasum -a 256 -c "$@"; fi; }
(cd "$tmp" && check "$name.tar.gz.sha256" >/dev/null) || {
  echo "checksum does not match the release; nothing installed" >&2
  exit 1
}

# macOS ties the Screen Recording and Accessibility grants to the signature. An ad hoc one
# changes with every release and quietly drops them, so negi is signed with one local
# self-signed identity, made once in the login keychain, and the grants carry over.
identity=${NEGI_IDENTITY:-negi-cert}
made_identity=
make_identity() {
  cat >"$tmp/cert.conf" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $identity
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
EOF
  # The system openssl: its PKCS#12 files are the kind the keychain reads.
  /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -config "$tmp/cert.conf" \
    -keyout "$tmp/key.pem" -out "$tmp/cert.pem" 2>/dev/null || return 1
  pass=$(/usr/bin/openssl rand -hex 16)
  /usr/bin/openssl pkcs12 -export -inkey "$tmp/key.pem" -in "$tmp/cert.pem" \
    -name "$identity" -out "$tmp/identity.p12" -passout "pass:$pass" || return 1
  security import "$tmp/identity.p12" -k "$HOME/Library/Keychains/login.keychain-db" \
    -P "$pass" -T /usr/bin/codesign >/dev/null || return 1
  made_identity=1
}
sign() {
  security find-identity -p codesigning 2>/dev/null | grep -q "\"$identity\"" || make_identity || {
    echo "could not make the signing identity $identity; Screen Recording must be allowed again after each update" >&2
    return 0
  }
  codesign -f -s "$identity" -i dev.negi.serve "$1" 2>/dev/null || {
    echo "could not sign with $identity (a locked keychain over ssh?); Screen Recording must be allowed again after each update" >&2
    return 0
  }
}

tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
mkdir -p "$prefix/bin"
# A new file moved into place, never written over the old one: macOS kills a signed binary
# whose file was changed in place, and a running negi keeps its own copy until it restarts.
cp "$tmp/negi" "$prefix/bin/.negi.new"
chmod 755 "$prefix/bin/.negi.new"
[ "$platform" = darwin-arm64 ] && sign "$prefix/bin/.negi.new"
mv -f "$prefix/bin/.negi.new" "$prefix/bin/negi"
echo "installed $("$prefix/bin/negi" --version) to $prefix/bin/negi"
if [ -n "$made_identity" ]; then
  echo "negi is now signed by $identity: allow it once more under Screen Recording and Accessibility"
  echo "(System Settings, Privacy & Security; remove the old negi entry and add it again); updates keep it"
fi
case ":$PATH:" in
  *":$prefix/bin:"*) ;;
  *) echo "add $prefix/bin to PATH to run negi by name" ;;
esac
