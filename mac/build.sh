#!/bin/bash
# Makes target/mac/Lagune.dmg, with the app for Macs with an Apple processor and with one from Intel. Needs
# THIRD_PARTY.txt from licences.sh.
# With a certificate in MAC_CERTIFICATE it is signed, and with an account in APPLE_ID notarised too. Without
# them the signature only says that nothing has changed since, and macOS asks its user before the first start.
set -euo pipefail
cd "$(dirname "$0")/.."
export MACOSX_DEPLOYMENT_TARGET=13.0
out=target/mac
app=$out/image/Lagune.app
rm -rf "$out"
mkdir -p "$app/Contents/"{MacOS,Helpers,Resources} "$out/Lagune.iconset"

for arch in arm64 x86_64; do
  target=${arch/arm64/aarch64}-apple-darwin
  rustup target add "$target"
  cargo build --release --locked -p client --target "$target"
  cp "target/$target/release/lagune" "$out/lagune-$arch"
  xcrun swiftc -O -swift-version 5 -warnings-as-errors -target "$arch-apple-macos$MACOSX_DEPLOYMENT_TARGET" \
    mac/app/*.swift -o "$out/app-$arch"
done
# Beside the app it would have the same name as that, because the disk takes `L` and `l` for one.
lipo -create "$out"/lagune-* -output "$app/Contents/Helpers/lagune"
lipo -create "$out"/app-* -output "$app/Contents/MacOS/Lagune"

version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
cp mac/Info.plist "$app/Contents"
plutil -insert CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -insert CFBundleVersion -string "$version" "$app/Contents/Info.plist"
cp LICENSE THIRD_PARTY.txt "$app/Contents/Resources"
# Icons on a Mac have some space around them.
for size in 16 32 128 256 512; do
  for scale in 1 2; do
    pixels=$((size * scale))
    name=$out/Lagune.iconset/icon_${size}x$size$([ $scale = 1 ] || echo @2x).png
    sips -z $((pixels * 13 / 16)) $((pixels * 13 / 16)) web/icons/icon-512.png --out "$name" > /dev/null
    sips -p $pixels $pixels "$name" > /dev/null
  done
done
iconutil -c icns "$out/Lagune.iconset" -o "$app/Contents/Resources/Lagune.icns"

sign=(codesign --force --options runtime --sign -)
if [ -n "${MAC_CERTIFICATE:-}" ]; then
  keys=$(mktemp -d)
  trap 'security delete-keychain "$keys/sign.keychain"; rm -r "$keys"' EXIT
  password=$(uuidgen)
  base64 -d <<< "$MAC_CERTIFICATE" > "$keys/sign.p12"
  security create-keychain -p "$password" "$keys/sign.keychain"
  security import "$keys/sign.p12" -k "$keys/sign.keychain" -P "$MAC_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
  security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keys/sign.keychain" > /dev/null
  identity=$(security find-identity -v -p codesigning "$keys/sign.keychain" | awk '/Developer ID Application/ { print $2; exit }')
  sign=(codesign --force --options runtime --timestamp --keychain "$keys/sign.keychain" --sign "${identity:?no Developer ID}")
fi
"${sign[@]}" --identifier de.lucakammerer.lagune.sync "$app/Contents/Helpers/lagune"
"${sign[@]}" "$app"

ln -s /Applications "$out/image/Applications"
# Now and then something still looks at the new files, and then this fails.
for _ in 1 2 3; do
  ! hdiutil create -volname Lagune -srcfolder "$out/image" -fs HFS+ -format UDZO -ov "$out/Lagune.dmg" || break
  sleep 5
done
if [ -n "${MAC_CERTIFICATE:-}" ]; then
  "${sign[@]}" "$out/Lagune.dmg"
  if [ -n "${APPLE_ID:-}" ]; then
    xcrun notarytool submit "$out/Lagune.dmg" --wait \
      --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM" --password "$APPLE_PASSWORD"
    xcrun stapler staple "$out/Lagune.dmg"
  fi
fi
cd "$out"
shasum -a 256 Lagune.dmg | tee Lagune.dmg.sha256
