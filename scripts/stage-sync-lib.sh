#!/usr/bin/env bash
# Builds libonii-sync, the shared library mytop-sync runs in (mytop-project/tracker#1041), at the mytop-sync commit
# Cargo.toml pins for onii-sync-rs, with the two libraries it links: libonii-windowcast (scripts/stage-windowcast-lib.sh,
# the same checkout and build) and libonii-net (at the commit that mytop-sync pins). Lays them out where onii-sync-sys
# links and the tests run against them. Everything here that links (tests, the agent, the app and the Python module)
# needs scripts/stage-windowcast-lib.sh and then this, in the same mode.
#
#   scripts/stage-sync-lib.sh            the libraries for this machine (debug)
#   scripts/stage-sync-lib.sh release    the libraries for this machine (release): what the packages carry
#   scripts/stage-sync-lib.sh <target>   for a cross target, such as x86_64-apple-darwin (release)
#
# Prints libonii-net's folder on one line ("net: <folder>") and then libonii-sync's. In GitHub Actions it also sets
# ONII_SYNC_LIB_DIR and ONII_NET_LIB_DIR for the steps after it, and for this machine's libraries makes programs and
# tests find them: an rpath and the library path on Linux and macOS (the library path is how libonii-sync finds the
# two it links in these build folders), the PATH on Windows. With a target, point ONII_SYNC_LIB_DIR at the printed
# folder yourself for that target's build.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
mode="${1:-debug}"
rev="$(sed -n 's/^onii-sync-rs = .*rev = "\([0-9a-f]\{40\}\)".*/\1/p' "$here/Cargo.toml")"
[ -n "$rev" ] || { echo "stage-sync-lib.sh: no onii-sync-rs rev in Cargo.toml" >&2; exit 1; }
src="${SYNC_SRC:-$here/target/sync-src}"
if [ "$(git -C "$src" rev-parse HEAD 2>/dev/null || true)" != "$rev" ]; then
    rm -rf "$src"
    mkdir -p "$src"
    git -C "$src" init -q
    git -C "$src" fetch -q --depth 1 https://github.com/mytop-project/mytop-sync "$rev"
    git -C "$src" -c advice.detachedHead=false checkout -q FETCH_HEAD
fi
# Its own target folders, never the one cargo was told to use for this workspace.
unset CARGO_TARGET_DIR
github_env="${GITHUB_ENV:-}"
github_path="${GITHUB_PATH:-}"
env_out() { if [ -n "$github_env" ]; then echo "$1" >> "$github_env"; fi; }
# The other staging scripts quietly: this one sets the environment for the libraries itself.
quiet() { env -u GITHUB_ENV -u GITHUB_PATH "$@" | tail -n1; }
abi_of() { case $1 in 0.*) echo "0.$(echo "$1" | cut -d. -f2)" ;; *) echo "${1%%.*}" ;; esac; }
version_of() { sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' "$1" | head -n1; }
system="$(uname -s)"
host="$(rustc -vV | sed -n 's/^host: //p')"

wc="$(quiet "$here/scripts/stage-windowcast-lib.sh" "$mode")"
case "$mode" in
debug)
    net="$(cd "$src" && quiet scripts/stage-net-lib.sh)"
    build=(cargo build -p onii-sync --lib)
    built="$src/target/debug"
    ;;
release)
    # mytop-sync's script builds a release libonii-net only for a named target: this machine's, laid out here.
    made="$(cd "$src" && quiet scripts/stage-net-lib.sh "$host")"
    net="$src/target/onii-lib-net"
    mkdir -p "$net"
    net_abi="$(abi_of "$(version_of "$src/target/net-src/Cargo.toml")")"
    case "$system" in
    MINGW* | MSYS* | CYGWIN*) cp "$made/onii_net.dll" "$made/onii_net.dll.lib" "$net/" ;;
    Darwin)
        cp "$made/libonii_net.dylib" "$net/libonii_net.dylib"
        ln -sf libonii_net.dylib "$net/libonii-net.dylib"
        ;;
    *)
        cp "$made/libonii_net.so" "$net/libonii-net.so.$net_abi"
        ln -sf "libonii-net.so.$net_abi" "$net/libonii-net.so"
        ;;
    esac
    build=(cargo build --release -p onii-sync --lib)
    built="$src/target/release"
    ;;
*)
    target="$mode"
    net="$(cd "$src" && quiet scripts/stage-net-lib.sh "$target")"
    case "$target" in
    *-apple-darwin) ln -sf libonii_net.dylib "$net/libonii-net.dylib" ;;
    *-linux-gnu*) ln -sf libonii_net.so "$net/libonii-net.so" ;;
    esac
    (cd "$src" && ONII_WINDOWCAST_LIB_DIR="$wc" ONII_NET_LIB_DIR="$net" cargo build --release --target "$target" -p onii-sync --lib >&2)
    out="$src/target/$target/release"
    case "$target" in
    *-apple-darwin) ln -sf libonii_sync.dylib "$out/libonii-sync.dylib" ;;
    *-linux-gnu*) ln -sf libonii_sync.so "$out/libonii-sync.so" ;;
    esac
    echo "net: $net"
    echo "$out"
    exit 0
    ;;
esac

(cd "$src" && ONII_WINDOWCAST_LIB_DIR="$wc" ONII_NET_LIB_DIR="$net" "${build[@]}" >&2)
case "$system" in
MINGW* | MSYS* | CYGWIN*)
    test -f "$built/onii_sync.dll" && test -f "$built/onii_sync.dll.lib"
    out="$built"
    if [ -n "$github_path" ]; then
        for dir in "$out" "$net" "$wc"; do cygpath -w "$dir" >> "$github_path"; done
    fi
    env_out "ONII_SYNC_LIB_DIR=$(cygpath -w "$out")"
    env_out "ONII_NET_LIB_DIR=$(cygpath -w "$net")"
    ;;
*)
    out="$src/target/onii-lib-sync-$mode"
    mkdir -p "$out"
    abi="$(abi_of "$(version_of "$src/Cargo.toml")")"
    case "$system" in
    Darwin)
        cp "$built/libonii_sync.dylib" "$out/libonii_sync.dylib"
        ln -sf libonii_sync.dylib "$out/libonii-sync.dylib"
        env_out "DYLD_LIBRARY_PATH=$out:$net:$wc${DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}"
        ;;
    *)
        cp "$built/libonii_sync.so" "$out/libonii-sync.so.$abi"
        ln -sf "libonii-sync.so.$abi" "$out/libonii-sync.so"
        env_out "LD_LIBRARY_PATH=$out:$net:$wc${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
        ;;
    esac
    env_out "ONII_SYNC_LIB_DIR=$out"
    env_out "ONII_NET_LIB_DIR=$net"
    env_out "RUSTFLAGS=${RUSTFLAGS:+$RUSTFLAGS }-C link-arg=-Wl,-rpath,$out -C link-arg=-Wl,-rpath,$net"
    ;;
esac
echo "net: $net"
echo "$out"
