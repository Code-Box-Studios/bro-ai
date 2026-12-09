#!/usr/bin/env bash
# Download the native speech libraries, models and Piper voice into
# ~/.local/share/bro/. Idempotent: anything that already exists is skipped.
set -euo pipefail

DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/bro"
LIB_DIR="$DATA_DIR/lib"
MODELS_DIR="$DATA_DIR/models"
VOICES_DIR="$DATA_DIR/voices"
PIPER_DIR="$DATA_DIR/piper"

VOSK_WHEEL_URL="https://github.com/alphacep/vosk-api/releases/download/v0.3.45/vosk-0.3.45-py3-none-linux_x86_64.whl"
VOSK_MODEL_URL="https://alphacephei.com/vosk/models/vosk-model-small-en-us-0.15.zip"
WHISPER_BASE_URL="https://huggingface.co/ggerganov/whisper.cpp/resolve/main"
PIPER_URL="https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_linux_x86_64.tar.gz"
# Pinned to the v1.0.0 tag: the Piper 2023.11.14-2 binary cannot read the newer
# voice configs on main, whose phoneme_id_map has multi-codepoint keys ("aɪ").
VOICE_BASE_URL="https://huggingface.co/rhasspy/piper-voices/resolve/v1.0.0/en/en_GB/alan/medium"

mkdir -p "$LIB_DIR" "$MODELS_DIR" "$VOICES_DIR"
# On the same filesystem as the destinations, so each mv below is a rename:
# an interrupted move can't leave a truncated file that is then skipped.
TMP="$(mktemp -d -p "$DATA_DIR")"
trap 'rm -rf "$TMP"' EXIT

# download URL DEST: fetch to a temp file, then move into place.
download() {
    local url="$1" dest="$2"
    echo "downloading $(basename "$dest")"
    curl -fL --retry 3 -o "$TMP/download.part" "$url"
    mv "$TMP/download.part" "$dest"
}

if [[ ! -f "$LIB_DIR/libvosk.so" ]]; then
    download "$VOSK_WHEEL_URL" "$TMP/vosk.whl"
    unzip -o -j "$TMP/vosk.whl" "vosk/libvosk.so" -d "$TMP/vosk"
    mv "$TMP/vosk/libvosk.so" "$LIB_DIR/libvosk.so"
fi

if [[ ! -d "$MODELS_DIR/vosk-model-small-en-us-0.15" ]]; then
    download "$VOSK_MODEL_URL" "$TMP/vosk-model.zip"
    unzip -q "$TMP/vosk-model.zip" -d "$TMP/vosk-model"
    mv "$TMP/vosk-model/vosk-model-small-en-us-0.15" "$MODELS_DIR/"
fi

for model in ggml-base.en.bin ggml-small.en.bin; do
    if [[ ! -f "$MODELS_DIR/$model" ]]; then
        download "$WHISPER_BASE_URL/$model" "$MODELS_DIR/$model"
    fi
done

if [[ ! -x "$PIPER_DIR/piper" ]]; then
    download "$PIPER_URL" "$TMP/piper.tar.gz"
    mkdir "$TMP/piper-extract"
    tar -xzf "$TMP/piper.tar.gz" -C "$TMP/piper-extract"
    rm -rf "$PIPER_DIR"
    mv "$TMP/piper-extract/piper" "$PIPER_DIR"
fi

for file in en_GB-alan-medium.onnx en_GB-alan-medium.onnx.json; do
    if [[ ! -f "$VOICES_DIR/$file" ]]; then
        download "$VOICE_BASE_URL/$file" "$VOICES_DIR/$file"
    fi
done

echo "dependencies ready in $DATA_DIR"
