#!/bin/sh
# Makes the Linux packages for one architecture from its built programs:
#
#   packaging/linux/build.sh --arch x86_64 --bins DIR --windowcast WC --sync SYNC --out DIR [--version V] [--release R]
#
# DIR holds droidtop-agent and droidtop-agent-app built for that architecture, and the shared libraries they link
# under their sonames: libonii-windowcast.so.<ABI> (mytop-project/tracker#1035, built by
# scripts/stage-windowcast-lib.sh), libonii-sync.so.<ABI> and libonii-net.so.<ABI>, which libonii-sync links (#1041,
# built by scripts/stage-sync-lib.sh). WC is windowcast's source at the commit Cargo.toml pins: the library's package
# is made from its own description (packaging/linux/nfpm-libonii-windowcast.yaml), header and licence, so it is the
# same package windowcast offers. SYNC is mytop-sync's source at the commit Cargo.toml pins, for libonii-sync's
# version; its own packaging/linux/build.sh makes the libonii-sync and libonii-net packages (CI runs it beside this).
# In OUT it leaves, named for the architecture and the version:
#   droidtop-agent-linux-<arch>.tar.zst      the portable tarball
#   droidtop-agent-linux-<arch>.run          one runnable file (uruntime + squashfs)
#   droidtop-agent_<ver>-<rel>_<amd64|arm64>.deb
#   droidtop-agent-<ver>-<rel>.<x86_64|aarch64>.rpm
#   libonii-windowcast<abi>_<wcver>-0_<amd64|arm64>.deb and libonii-windowcast<abi>-<wcver>-0.<arch>.rpm, which
#   the agent's packages depend on (release 0, so any release windowcast publishes replaces it)
# plus install.sh and uninstall.sh as they are, for `curl | sh`.
#
# Needs GNU tar, zstd, mksquashfs (squashfs-tools), curl and sha256sum. nfpm and
# uruntime are downloaded and checked against the hashes in pins.env.
set -eu

NAME=droidtop-agent
BINS="droidtop-agent droidtop-agent-app"
DESKTOP_ID=dev.droidtop.agent

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
# shellcheck disable=SC1091
. "$here/pins.env"

die() {
    printf 'build.sh: %s\n' "$*" >&2
    exit 1
}

ARCH=""
BINDIR=""
WC=""
SYNC=""
OUT=""
VERSION=""
RELEASE=1
while [ $# -gt 0 ]; do
    [ $# -ge 2 ] || die "$1 needs a value"
    case $1 in
    --arch) ARCH=$2 ;;
    --bins) BINDIR=$2 ;;
    --windowcast) WC=$2 ;;
    --sync) SYNC=$2 ;;
    --out) OUT=$2 ;;
    --version) VERSION=$2 ;;
    --release) RELEASE=$2 ;;
    *) die "unknown option $1" ;;
    esac
    shift 2
done
case $ARCH in
x86_64) NFPM_ARCH=amd64 NFPM_DL=x86_64 RPM_ARCH=x86_64 DEB_MULTIARCH=x86_64-linux-gnu ;;
aarch64) NFPM_ARCH=arm64 NFPM_DL=arm64 RPM_ARCH=aarch64 DEB_MULTIARCH=aarch64-linux-gnu ;;
*) die "--arch is x86_64 or aarch64" ;;
esac
[ -d "$BINDIR" ] || die "--bins DIR is needed"
[ -n "$OUT" ] || die "--out DIR is needed"
for b in $BINS; do [ -x "$BINDIR/$b" ] || die "$BINDIR/$b is missing or not executable"; done
[ -f "$WC/packaging/linux/nfpm-libonii-windowcast.yaml" ] || die "--windowcast WC is windowcast's source (no packaging/linux/nfpm-libonii-windowcast.yaml in '$WC')"
# The shared library: its ABI (the soname's end, 0.41) and windowcast's version, from the source it was built from.
WC_VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' "$WC/Cargo.toml" | head -n1)
[ -n "$WC_VERSION" ] || die "no version in $WC/Cargo.toml"
case $WC_VERSION in 0.*) ABI=0.$(echo "$WC_VERSION" | cut -d. -f2) ;; *) ABI=${WC_VERSION%%.*} ;; esac
LIB=libonii-windowcast.so.$ABI
[ -f "$BINDIR/$LIB" ] || die "$BINDIR/$LIB is missing"
readelf -d "$BINDIR/$LIB" | grep -qF "Library soname: [$LIB]" || die "$BINDIR/$LIB does not carry the soname $LIB"
for b in $BINS; do
    readelf -d "$BINDIR/$b" | grep -qF "Shared library: [$LIB]" || die "$b does not link $LIB"
done
# libonii-sync (mytop-project/tracker#1041): its ABI and mytop-sync's version, and libonii-net, which it links.
[ -f "$SYNC/packaging/linux/nfpm-libonii-sync.yaml" ] || die "--sync SYNC is mytop-sync's source (no packaging/linux/nfpm-libonii-sync.yaml in '$SYNC')"
SYNC_VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' "$SYNC/Cargo.toml" | head -n1)
[ -n "$SYNC_VERSION" ] || die "no version in $SYNC/Cargo.toml"
case $SYNC_VERSION in 0.*) SYNC_ABI=0.$(echo "$SYNC_VERSION" | cut -d. -f2) ;; *) SYNC_ABI=${SYNC_VERSION%%.*} ;; esac
SYNC_LIB=libonii-sync.so.$SYNC_ABI
[ -f "$BINDIR/$SYNC_LIB" ] || die "$BINDIR/$SYNC_LIB is missing"
readelf -d "$BINDIR/$SYNC_LIB" | grep -qF "Library soname: [$SYNC_LIB]" || die "$BINDIR/$SYNC_LIB does not carry the soname $SYNC_LIB"
NET_LIB=$(readelf -d "$BINDIR/$SYNC_LIB" | sed -n 's/.*Shared library: \[\(libonii-net\.so\.[^]]*\)\].*/\1/p')
[ -n "$NET_LIB" ] || die "$SYNC_LIB does not link libonii-net"
[ -f "$BINDIR/$NET_LIB" ] || die "$BINDIR/$NET_LIB is missing"
for b in $BINS; do
    readelf -d "$BINDIR/$b" | grep -qF "Shared library: [$SYNC_LIB]" || die "$b does not link $SYNC_LIB"
done
if [ -z "$VERSION" ]; then
    VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' "$root/Cargo.toml" | head -n1)
fi
[ -n "$VERSION" ] || die "no version: pass --version"
FULL=$VERSION-$RELEASE

mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
WORK=$OUT/.work-$ARCH
rm -rf -- "${WORK:?}"
mkdir -p "$WORK"
TOOLS=${TOOLS_DIR:-$OUT/.tools}
mkdir -p "$TOOLS"

# Dated by the commit, so the same sources give the same archive.
SDE=${SOURCE_DATE_EPOCH:-$(git -C "$root" log -1 --format=%ct 2>/dev/null || date +%s)}

tool() { # name url sha256
    if [ ! -f "$TOOLS/$1" ]; then
        curl -fsSL --retry 3 -o "$TOOLS/$1.part" "$2"
        echo "$3  $TOOLS/$1.part" | sha256sum -c - >/dev/null || die "$1 does not match the hash in pins.env"
        mv "$TOOLS/$1.part" "$TOOLS/$1"
    fi
}

# The oldest glibc the programs run on, from the versions they ask for.
GLIBC_MIN=$(for b in $BINS; do grep -aoE 'GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?' "$BINDIR/$b"; done | sed 's/GLIBC_//' | sort -Vu | tail -n1)
[ -n "$GLIBC_MIN" ] || GLIBC_MIN=2.17

# ---- the tree every format is made from ------------------------------------
dir=$NAME-linux-$ARCH
S=$WORK/stage/$dir
mkdir -p "$S/bin" "$S/lib/$NAME" "$S/share/applications" "$S/share/icons/hicolor/scalable/apps"
for b in $BINS; do install -m 755 "$BINDIR/$b" "$S/bin/$b"; done
# Where the programs look for the library when no package installed it (their RUNPATH, crates/agent/build.rs).
install -m 755 "$BINDIR/$LIB" "$S/lib/$NAME/$LIB"
install -m 755 "$BINDIR/$SYNC_LIB" "$S/lib/$NAME/$SYNC_LIB"
install -m 755 "$BINDIR/$NET_LIB" "$S/lib/$NAME/$NET_LIB"
install -m 644 "$here/$DESKTOP_ID.desktop" "$S/share/applications/$DESKTOP_ID.desktop"
install -m 644 "$here/$DESKTOP_ID.svg" "$S/share/icons/hicolor/scalable/apps/$DESKTOP_ID.svg"
install -m 755 "$here/install.sh" "$here/uninstall.sh" "$S/"
sed "s/@GLIBC@/$GLIBC_MIN/" "$here/README.txt" >"$S/README.txt"
chmod 644 "$S/README.txt"
install -m 644 "$root/LICENSE" "$S/LICENSE"
printf '%s\n' "$FULL" >"$S/VERSION"
chmod 644 "$S/VERSION"

# ---- 1. the portable tarball -----------------------------------------------
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SDE" -C "$WORK/stage" -cf - "$dir" |
    zstd -19 -T0 -q -f -o "$OUT/$dir.tar.zst"

# ---- 2. one runnable file --------------------------------------------------
tool uruntime "https://github.com/VHSgunzo/uruntime/releases/download/$URUNTIME_VERSION/uruntime-runimage-squashfs-$ARCH" \
    "$(eval echo "\$URUNTIME_SHA256_$ARCH")"
R=$WORK/runroot
mkdir -p "$R/static"
cp -a "$S" "$R/pkg"
install -m 755 "$here/Run.sh" "$R/Run.sh"
# uruntime starts a RunImage through <image>/static/bash; ours only needs a
# POSIX shell, and every Linux has one.
ln -s /bin/sh "$R/static/bash"
mksquashfs "$R" "$WORK/image.sqfs" -comp zstd -noappend -all-root -quiet -no-progress -mkfs-time "$SDE" -all-time "$SDE" >/dev/null
cat "$TOOLS/uruntime" "$WORK/image.sqfs" >"$OUT/$dir.run"
chmod 755 "$OUT/$dir.run"

# ---- 3. .deb and .rpm ------------------------------------------------------
tool nfpm.tar.gz "https://github.com/goreleaser/nfpm/releases/download/v$NFPM_VERSION/nfpm_${NFPM_VERSION}_Linux_$NFPM_DL.tar.gz" \
    "$(eval echo "\$NFPM_SHA256_$ARCH")"
if [ ! -x "$TOOLS/nfpm" ]; then tar -xzf "$TOOLS/nfpm.tar.gz" -C "$TOOLS" nfpm; fi
P=$WORK/pkgfiles
mkdir -p "$P"
sed 's|@BINDIR@|/usr/bin|' "$S/share/applications/$DESKTOP_ID.desktop" >"$P/$DESKTOP_ID.desktop"
install -m 644 "$here/$NAME.service" "$P/$NAME.service"
# nfpm does not expand its environment in file paths, so fill the config in.
export NFPM_ARCH PKG_VERSION="$VERSION" PKG_RELEASE="$RELEASE" STAGE="$S" PKGFILES="$P" GLIBC_MIN ABI WC_VERSION SYNC_ABI SYNC_VERSION
cp "$here/nfpm.yaml" "$WORK/nfpm.yaml"
for v in NFPM_ARCH PKG_VERSION PKG_RELEASE STAGE PKGFILES GLIBC_MIN ABI WC_VERSION SYNC_ABI SYNC_VERSION; do
    sed -i "s|\${$v}|$(printenv "$v")|g" "$WORK/nfpm.yaml"
done
# shellcheck disable=SC2016
if grep -q '\${' "$WORK/nfpm.yaml"; then die "nfpm.yaml has a variable build.sh does not fill"; fi
"$TOOLS/nfpm" package --config "$WORK/nfpm.yaml" --packager deb --target "$OUT/${NAME}_${FULL}_$NFPM_ARCH.deb"
"$TOOLS/nfpm" package --config "$WORK/nfpm.yaml" --packager rpm --target "$OUT/$NAME-$FULL.$RPM_ARCH.rpm"

# ---- 4. the shared library, a package of its own (windowcast's) --------------
L=$WORK/libstage
mkdir -p "$L/lib" "$L/include"
install -m 755 "$BINDIR/$LIB" "$L/lib/$LIB"
install -m 644 "$WC/abi/onii-windowcast.h" "$L/include/onii-windowcast.h"
install -m 644 "$WC/LICENSE" "$L/LICENSE"
printf '#!/bin/sh\nldconfig 2>/dev/null || true\n' >"$P/ldconfig.sh"
chmod 755 "$P/ldconfig.sh"
LIB_GLIBC_MIN=$(grep -aoE 'GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?' "$L/lib/$LIB" | sed 's/GLIBC_//' | sort -Vu | tail -n1)
[ -n "$LIB_GLIBC_MIN" ] || LIB_GLIBC_MIN=2.17
LIB_FULL=$WC_VERSION-0
export PKG_VERSION="$WC_VERSION" PKG_RELEASE=0 STAGE="$L" DEB_MULTIARCH LIB_GLIBC_MIN
cp "$WC/packaging/linux/nfpm-libonii-windowcast.yaml" "$WORK/nfpm-lib.yaml"
for v in NFPM_ARCH PKG_VERSION PKG_RELEASE STAGE PKGFILES ABI DEB_MULTIARCH LIB_GLIBC_MIN; do
    sed -i "s|\${$v}|$(printenv "$v")|g" "$WORK/nfpm-lib.yaml"
done
# shellcheck disable=SC2016
if grep -q '\${' "$WORK/nfpm-lib.yaml"; then die "windowcast's nfpm-libonii-windowcast.yaml has a variable build.sh does not fill"; fi
"$TOOLS/nfpm" package --config "$WORK/nfpm-lib.yaml" --packager deb --target "$OUT/libonii-windowcast${ABI}_${LIB_FULL}_$NFPM_ARCH.deb"
"$TOOLS/nfpm" package --config "$WORK/nfpm-lib.yaml" --packager rpm --target "$OUT/libonii-windowcast$ABI-$LIB_FULL.$RPM_ARCH.rpm"

# ---- the scripts as they are, for `curl | sh` ------------------------------
install -m 755 "$here/install.sh" "$here/uninstall.sh" "$OUT/"

rm -rf -- "${WORK:?}"
printf 'Built for %s (version %s, glibc %s or newer):\n' "$ARCH" "$FULL" "$GLIBC_MIN"
ls -l "$OUT"
