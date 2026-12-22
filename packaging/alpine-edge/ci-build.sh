#!/bin/sh
# Builds onii-rainbow-agent in an alpine:edge container (CI only). Source mounted at /w; output in /w/out/<arch>.
set -eu
apk add --no-cache alpine-sdk git >/dev/null
work=/root/agent; rm -rf "$work"; mkdir -p "$work"; cp /w/packaging/alpine-edge/APKBUILD "$work/"
deps=$( (set +u; cd "$work" && . ./APKBUILD; echo "$makedepends") )
# shellcheck disable=SC2086
apk add --no-cache $deps >/dev/null
echo "rust: $(rustc --version)"
abuild-keygen -a -n >/dev/null
key=$(find /root -name '*.rsa' | head -1); cp "$key.pub" /etc/apk/keys/
export REPODEST=/root/packages _srcroot=/w _pkgrel="${PKGREL:-0}"
git config --global --add safe.directory /w
(cd "$work" && abuild -F -d)
arch=$(apk --print-arch)
mkdir -p "/w/out/$arch"
cp /root/packages/*/"$arch"/*.apk "/w/out/$arch/"
cp "$key.pub" "/w/out/$arch/"
git -C /w rev-parse HEAD > "/w/out/$arch/source-revision.txt"
ls -l "/w/out/$arch"
