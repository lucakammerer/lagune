#!/bin/sh
# Puts the files of the tests on a disk in memory with this file system, because the tests sync all the time.
# An image on another disk would sometimes need half a second for that.
set -eu
new() { diskutil apfs "$@" | tee /dev/stderr | sed -n 's/^Disk from APFS operation: //p'; }
# shellcheck disable=SC2046 # There are spaces behind the name.
container=$(new createContainer $(hdiutil attach -nomount ram://4194304))
mkdir -p target/tmp
new addVolume "$container" "$1" tests -mountpoint "$PWD/target/tmp"
sudo diskutil enableOwnership target/tmp
sudo chown "$(id -u)" target/tmp
