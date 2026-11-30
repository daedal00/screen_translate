#!/usr/bin/env bash
# Fetches the PaddleOCR files (crates/core/src/ocr/paddle.rs) into OUT_DIR, checking every download:
# the PP-OCRv6 small detector and recognizer (Apache-2.0, RapidOCR's ONNX exports of PaddleOCR) and
# the CPU-only ONNX Runtime library for PLATFORM (MIT, the Microsoft.ML.OnnxRuntime NuGet package).
#
# Usage: packaging/fetch-ocr.sh win-x64|osx-arm64 OUT_DIR
set -euo pipefail

platform=${1:?platform: win-x64 or osx-arm64}
out=${2:?output directory}

MODELS=https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv6
DET_SHA=090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f
REC_SHA=6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884
ORT_VERSION=1.31.1
ORT_SHA=6871ccbc97f3d5bdb4095a1dcec33aa78d56f6ed8de5980ef5fa1d9f2e7c679a

case "$platform" in
win-x64) lib=onnxruntime.dll ;;
osx-arm64) lib=libonnxruntime.dylib ;;
*) echo "unknown platform $platform" >&2; exit 1 ;;
esac

sha256() {
  if command -v sha256sum >/dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

# fetch URL FILE SHA256: download unless FILE already has the hash, then verify.
fetch() {
  if [[ -f "$2" && "$(sha256 "$2")" == "$3" ]]; then return; fi
  curl -fsSL --retry 3 -o "$2" "$1"
  local got
  got=$(sha256 "$2")
  if [[ "$got" != "$3" ]]; then
    rm -f "$2"
    echo "$1: sha256 $got, expected $3" >&2
    exit 1
  fi
}

mkdir -p "$out"
fetch "$MODELS/det/PP-OCRv6_det_small.onnx" "$out/PP-OCRv6_det_small.onnx" "$DET_SHA"
fetch "$MODELS/rec/PP-OCRv6_rec_small.onnx" "$out/PP-OCRv6_rec_small.onnx" "$REC_SHA"

if [[ ! -f "$out/$lib" ]]; then
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  fetch "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/$ORT_VERSION/microsoft.ml.onnxruntime.$ORT_VERSION.nupkg" \
    "$tmp/ort.nupkg" "$ORT_SHA"
  unzip -q -j -o "$tmp/ort.nupkg" "runtimes/$platform/native/$lib" -d "$out"
fi
echo "PaddleOCR files in $out"
