#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FTLC_DIR="${FTLC_DIR:-$ROOT/ftlc}"
FTLC_BIN="${FTLC_BIN:-ftlc}"
OUT_DIR="${OUT_DIR:-$ROOT/build}"
FTLC_SHARED_BIN="${FTLC_SHARED_BIN:-$OUT_DIR/ftlc-shared}"
mkdir -p "$OUT_DIR"

resolve_bin() {
    local bin="$1"
    if [[ "$bin" == */* ]]; then
        if [[ "$bin" == /* ]]; then
            printf '%s\n' "$bin"
        else
            printf '%s/%s\n' "$PWD" "$bin"
        fi
    else
        command -v "$bin"
    fi
}

resolve_path() {
    local p="$1"
    if [[ "$p" == /* ]]; then
        printf '%s\n' "$p"
    else
        printf '%s/%s\n' "$PWD" "$p"
    fi
}

supports_shared() {
    local bin="$1"
    local tmp
    tmp="$(mktemp -d)"
    printf 'int __ftlc_shared_probe(void){return 0;}\n' > "$tmp/probe.c"
    if "$bin" -shared "$tmp/probe.c" -o "$tmp/probe.so" >/dev/null 2>&1; then
        rm -rf "$tmp"
        return 0
    fi
    rm -rf "$tmp"
    return 1
}

OS="$(uname -s)"
ARCH="$(uname -m)"

echo "==> Applying minimal object-mode backend patch to $FTLC_DIR"
git -C "$FTLC_DIR" checkout -- .
python3 "$ROOT/patches/apply_backend_patch.py" "$FTLC_DIR"

if [[ "$OS" == "Darwin" && "$ARCH" == "arm64" ]]; then
    CXX_BIN="${CXX:-clang++}"
    EXTRA_FLAGS=()
    "$CXX_BIN" --version
    if [[ "$CXX_BIN" != "clang++" && "$CXX_BIN" != "/usr/bin/clang++" ]]; then
        if "$CXX_BIN" --version 2>&1 | grep -qi clang; then
            SDK_PATH="$(xcrun --show-sdk-path)"
            EXTRA_FLAGS+=(-isysroot "$SDK_PATH" -nostdinc++ -isystem "$SDK_PATH/usr/include/c++/v1")
        fi
    fi
    echo "==> Building $OUT_DIR/libftlc_backend.dylib (arm64 macOS) with $CXX_BIN (-O3 -shared)"
    "$CXX_BIN" -std=c++23 -O3 -shared -fPIC -fsigned-char \
        ${EXTRA_FLAGS[@]+"${EXTRA_FLAGS[@]}"} \
        -DFTL_ARCH_A64 -DFTL_OS_MACOS -D__ftl_host_os__=1 -DFTLC_SYSTEM_MALLOC=1 \
        -install_name @rpath/libftlc_backend.dylib \
        -I"$FTLC_DIR/src" \
        -I"$ROOT/capi" \
        "$ROOT/capi/ftlc_backend_unity.cpp" \
        -o "$OUT_DIR/libftlc_backend.dylib"
    ls -lh "$OUT_DIR/libftlc_backend.dylib"
    file "$OUT_DIR/libftlc_backend.dylib"
    otool -L "$OUT_DIR/libftlc_backend.dylib"
    echo "==> Done!"
    exit 0
fi

if [[ "$OS" == "Linux" && "$ARCH" == "aarch64" ]]; then
    CXX_BIN="${CXX:-g++}"
    echo "==> Building $OUT_DIR/libftlc_backend.so (aarch64 Linux) with $CXX_BIN (-O3 -shared)"
    "$CXX_BIN" -std=c++23 -O3 -shared -fPIC -fsigned-char \
        -DFTL_ARCH_A64 -DFTL_OS_LINUX -DFTLC_SYSTEM_MALLOC=1 \
        -I"$FTLC_DIR/src" \
        -I"$ROOT/capi" \
        "$ROOT/capi/ftlc_backend_unity.cpp" \
        -o "$OUT_DIR/libftlc_backend.so"
    ls -lh "$OUT_DIR/libftlc_backend.so"
    file "$OUT_DIR/libftlc_backend.so"
    echo "==> Done!"
    exit 0
fi

FTLC_BIN_ABS="$(resolve_bin "$FTLC_BIN")"
FTLC_SHARED_BIN_ABS="$(resolve_path "$FTLC_SHARED_BIN")"

if supports_shared "$FTLC_BIN_ABS"; then
    SHARED_FTLC="$FTLC_BIN_ABS"
elif [[ -x "$FTLC_SHARED_BIN_ABS" ]] && supports_shared "$FTLC_SHARED_BIN_ABS"; then
    echo "==> Reusing cached -shared FTLC compiler: $FTLC_SHARED_BIN_ABS"
    SHARED_FTLC="$FTLC_SHARED_BIN_ABS"
else
    echo "==> $FTLC_BIN_ABS lacks -shared; bootstrapping $FTLC_SHARED_BIN_ABS from $FTLC_DIR"
    mkdir -p "$(dirname "$FTLC_SHARED_BIN_ABS")"
    git -C "$FTLC_DIR" checkout -- .
    git -C "$FTLC_DIR" apply "$ROOT/patches/ftlc_0.5.7_shared.patch"
    (
        cd "$FTLC_DIR"
        rm -rf build/gen && mkdir -p build/gen
        "$FTLC_BIN_ABS" -std=c++23 -O3 src/tools/mkembed.cpp -o build/mkembed
        ./build/mkembed src build/gen
        "$FTLC_BIN_ABS" -std=c++23 -O3 -Isrc -Ibuild/gen src/tools/mkimage.cpp -o build/mkimage
        ./build/mkimage build/gen/libimage.bin build/gen/libimage_embed.cpp
        "$FTLC_BIN_ABS" -std=c++23 -O3 -Isrc -Ibuild/gen src/unity.cpp -static -o "$FTLC_SHARED_BIN_ABS"
        rm -rf build
    )
    git -C "$FTLC_DIR" checkout -- .
    python3 "$ROOT/patches/apply_backend_patch.py" "$FTLC_DIR"
    if ! supports_shared "$FTLC_SHARED_BIN_ABS"; then
        echo "ERROR: bootstrapped $FTLC_SHARED_BIN_ABS failed -shared probe" >&2
        exit 1
    fi
    SHARED_FTLC="$FTLC_SHARED_BIN_ABS"
fi

echo "==> Building $OUT_DIR/libftlc_backend.so with $SHARED_FTLC (-shared -O3)"
"$SHARED_FTLC" -std=c++23 -O3 -shared \
    -I"$FTLC_DIR/src" \
    -I"$ROOT/capi" \
    "$ROOT/capi/ftlc_backend_unity.cpp" \
    -o "$OUT_DIR/libftlc_backend.so"

ls -lh "$OUT_DIR/libftlc_backend.so"
DT_NEEDED_COUNT="$(readelf -d "$OUT_DIR/libftlc_backend.so" | grep -c NEEDED || true)"
FS_COUNT="$(objdump -d "$OUT_DIR/libftlc_backend.so" | grep -c '%fs:' || true)"
echo "DT_NEEDED: $DT_NEEDED_COUNT"
echo "%fs: count: $FS_COUNT"
if [[ "$DT_NEEDED_COUNT" != "0" || "$FS_COUNT" != "0" ]]; then
    echo "ERROR: libftlc_backend.so violated invariants (expected DT_NEEDED=0 and %fs:=0)" >&2
    exit 1
fi
echo "==> Done!"
