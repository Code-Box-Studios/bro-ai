#!/usr/bin/env bash
# Synthesize the 16 kHz mono s16le WAV fixtures used by the pipeline tests.
# Needs scripts/fetch-deps.sh to have run first. Writes files only; plays nothing.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/bro"
PIPER="$DATA_DIR/piper/piper"
VOICE="$DATA_DIR/voices/en_GB-alan-medium.onnx"
OUT="$ROOT/tests/fixtures/audio"

for f in "$PIPER" "$VOICE"; do
    [[ -e "$f" ]] || { echo "missing $f; run scripts/fetch-deps.sh" >&2; exit 1; }
done
mkdir -p "$OUT"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# synth TEXT FILE: speech at the voice's native rate.
synth() {
    printf '%s\n' "$1" | "$PIPER" -q --model "$VOICE" --output_file "$2" >/dev/null
}

# silence SECONDS FILE: 16 kHz mono silence.
silence() {
    ffmpeg -v error -y -f lavfi -i "anullsrc=r=16000:cl=mono" -t "$1" -c:a pcm_s16le "$2"
}

# clip NAME TEXT: speech with 1 s of silence at both ends.
clip() {
    synth "$2" "$TMP/$1.wav"
    ffmpeg -v error -y -i "$TMP/$1.wav" \
        -af "aresample=16000,aformat=sample_fmts=s16:channel_layouts=mono,adelay=1000,apad=pad_dur=1" \
        -c:a pcm_s16le "$OUT/$1.wav"
}

clip bro_open_firefox "Bro, open Firefox."
clip bro_play_blinding_lights "Bro, play Blinding Lights by The Weeknd."
clip thats_crazy_bro "That's crazy, bro."
clip bro_did_you_see_that "Bro, did you see that?"

# "Bro." + 1.5 s gap + "Open Obsidian.", padded with 1 s at both ends.
synth "Bro." "$TMP/first.wav"
synth "Open Obsidian." "$TMP/second.wav"
silence 1 "$TMP/pad.wav"
silence 1.5 "$TMP/gap.wav"
for part in first second; do
    ffmpeg -v error -y -i "$TMP/$part.wav" \
        -af "aresample=16000,aformat=sample_fmts=s16:channel_layouts=mono" \
        -c:a pcm_s16le "$TMP/${part}16.wav"
done
ffmpeg -v error -y -i "$TMP/pad.wav" -i "$TMP/first16.wav" -i "$TMP/gap.wav" \
    -i "$TMP/second16.wav" -i "$TMP/pad.wav" \
    -filter_complex "[0][1][2][3][4]concat=n=5:v=0:a=1" \
    -c:a pcm_s16le -ar 16000 -ac 1 "$OUT/bro_pause_open_obsidian.wav"

echo "fixtures written to $OUT"
