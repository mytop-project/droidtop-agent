#!/usr/bin/env bash
# Builds libonii-windowcast, the shared library windowcast's identity and pairing are called in
# (mytop-project/tracker#1035), at the windowcast commit Cargo.toml pins for onii-windowcast-rs, and lays it out
# where onii-windowcast-sys links and the tests run against it. Everything here that links (tests, the agent, the
# app and the Python module) needs it staged first. The same script as mytop-sync's, with a release mode for
# what the packages carry.
#
#   scripts/stage-windowcast-lib.sh            the library for this machine (debug)
#   scripts/stage-windowcast-lib.sh release    the library for this machine (release): what the packages carry
#   scripts/stage-windowcast-lib.sh <target>   for a cross target, such as x86_64-apple-darwin (release)
#
# Prints the folder. In GitHub Actions it also sets ONII_WINDOWCAST_LIB_DIR for the steps after it, and for this
# machine's library makes programs find it: an rpath on Linux and macOS, the PATH on Windows. With a target,
# point ONII_WINDOWCAST_LIB_DIR at the printed folder yourself for that target's build.
#
# The folder holds the library under the name onii-windowcast-sys links (libonii-windowcast.so or .dylib,
# onii_windowcast.dll with its import library) and the name programs load: libonii-windowcast.so.<ABI> on Linux,
# libonii_windowcast.dylib on macOS, onii_windowcast.dll on Windows.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
mode="${1:-debug}"
rev="$(sed -n 's/^onii-windowcast-rs = .*rev = "\([0-9a-f]\{40\}\)".*/\1/p' "$here/Cargo.toml")"
[ -n "$rev" ] || { echo "stage-windowcast-lib.sh: no onii-windowcast-rs rev in Cargo.toml" >&2; exit 1; }
src="${WINDOWCAST_SRC:-$here/target/windowcast-src}"
if [ "$(git -C "$src" rev-parse HEAD 2>/dev/null || true)" != "$rev" ]; then
    rm -rf "$src"
    mkdir -p "$src"
    git -C "$src" init -q
    git -C "$src" fetch -q --depth 1 https://github.com/mytop-project/windowcast "$rev"
    git -C "$src" -c advice.detachedHead=false checkout -q FETCH_HEAD
fi
# Its own target folder, never the one cargo was told to use for this workspace.
unset CARGO_TARGET_DIR
env_out() { [ -n "${GITHUB_ENV:-}" ] && echo "$1" >> "$GITHUB_ENV" || true; }

case "$mode" in
debug) profile=debug ;;
release) profile=release ;;
*)
    target="$mode"
    (cd "$src" && cargo build --release --target "$target" -p onii-windowcast --lib >&2)
    out="$src/target/$target/release"
    # The name the binding links on Linux and macOS (it links libonii_windowcast.so by that name on Android).
    case "$target" in
    *-apple-darwin) ln -sf libonii_windowcast.dylib "$out/libonii-windowcast.dylib" ;;
    *-linux-gnu*) ln -sf libonii_windowcast.so "$out/libonii-windowcast.so" ;;
    esac
    echo "$out"
    exit 0
    ;;
esac

case "$(uname -s)" in
MINGW* | MSYS* | CYGWIN*)
    if [ "$profile" = release ]; then
        (cd "$src" && cargo build --release -p onii-windowcast --lib >&2)
    else
        (cd "$src" && cargo build -p onii-windowcast --lib >&2)
    fi
    out="$src/target/$profile"
    test -f "$out/onii_windowcast.dll" && test -f "$out/onii_windowcast.dll.lib"
    win="$(cygpath -w "$out")"
    env_out "ONII_WINDOWCAST_LIB_DIR=$win"
    [ -n "${GITHUB_PATH:-}" ] && echo "$win" >> "$GITHUB_PATH"
    ;;
*)
    out="$(sh "$src/abi/stage-lib.sh" "$profile")"
    env_out "ONII_WINDOWCAST_LIB_DIR=$out"
    env_out "RUSTFLAGS=${RUSTFLAGS:+$RUSTFLAGS }-C link-arg=-Wl,-rpath,$out"
    ;;
esac
echo "$out"
