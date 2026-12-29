# The test of the builder, with a change to the app if there is one.
set -u
cd "$(dirname "$0")/.."
mkdir -p target/mac "out/$PROBE"
if [ -n "${CHANGE:-}" ]; then
  python3 probe/change.py "$CHANGE" || exit 1
  git diff -U0 mac/app
  mkdir vol; hdiutil attach -nobrowse -readonly -mountpoint "$PWD/vol" dist/Lagune.dmg > /dev/null
  mkdir target/mac/image; cp -R vol/Lagune.app target/mac/image; hdiutil detach "$PWD/vol" > /dev/null
  for arch in arm64 x86_64; do xcrun swiftc -O -swift-version 5 -target $arch-apple-macos13.0 mac/app/*.swift -o target/app-$arch || exit 1; done
  lipo -create target/app-* -output target/mac/image/Lagune.app/Contents/MacOS/Lagune
  codesign --force --options runtime --sign - target/mac/image/Lagune.app
  hdiutil create -volname Lagune -srcfolder target/mac/image -fs HFS+ -format UDZO -ov target/mac/Lagune.dmg
  (cd target/mac && shasum -a 256 Lagune.dmg > Lagune.dmg.sha256)
else
  cp dist/Lagune.dmg* target/mac/
fi
sw_vers; uname -m
mac/test.sh dist/lagune-server; code=$?
cp -R target/mac/shots "out/$PROBE/" 2> /dev/null
echo "RESULT test.sh ${CHANGE:-unchanged}: exit $code"
exit 0
