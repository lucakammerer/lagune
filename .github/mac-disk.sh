#!/bin/sh
# Puts the files of the tests on a disk in memory with this file system, because the tests sync all the time.
set -eu
memory=$(hdiutil attach -nomount ram://6291456)
# shellcheck disable=SC2086 # There are spaces behind the name.
diskutil quiet eraseVolume HFS+ memory $memory
hdiutil create -quiet -type SPARSE -fs "$1" -size 2g -volname tests /Volumes/memory/tests
mkdir -p target/tmp
hdiutil attach -quiet -nobrowse -owners on -mountpoint target/tmp /Volumes/memory/tests.sparseimage
