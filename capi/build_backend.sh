#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FTLC_DIR="${FTLC_DIR:-$ROOT/ftlc}"
FTLC_BIN="${FTLC_BIN:-ftlc}"
OUT_DIR="${OUT_DIR:-$ROOT/build}"
mkdir -p "$OUT_DIR"

echo "==> Applying minimal object-mode backend patch to $FTLC_DIR"
git -C "$FTLC_DIR" checkout -- .
python3 "$ROOT/patches/apply_backend_patch.py" "$FTLC_DIR"

echo "==> Building $OUT_DIR/libftlc_backend.so with $FTLC_BIN (-shared -O3)"
"$FTLC_BIN" -std=c++23 -O3 -shared \
    -I"$FTLC_DIR/src" \
    -I"$ROOT/capi" \
    "$ROOT/capi/ftlc_backend_unity.cpp" \
    -o "$OUT_DIR/libftlc_backend.so"

ls -lh "$OUT_DIR/libftlc_backend.so"
echo "DT_NEEDED: $(readelf -d "$OUT_DIR/libftlc_backend.so" | grep -c NEEDED || true)"
echo "%fs: count: $(objdump -d "$OUT_DIR/libftlc_backend.so" | grep -c '%fs:' || true)"
echo "==> Done!"
