#!/usr/bin/env bash
set -euo pipefail
e() { gdbus emit --session --object-path /dev/bro/Assistant --signal "dev.bro.Assistant.$1" "${@:2}"; }
e StateChanged "'listening'"; for l in 0.2 0.6 0.9 0.4 0.7; do e Level "$l"; sleep 0.1; done
e Transcript "'play blinding lig'" false; sleep 0.5; e Transcript "'play blinding lights by the weeknd'" true
e StateChanged "'thinking'"; sleep 0.8
e Reply "'Playing Blinding Lights by The Weeknd.'"; e StateChanged "'answering'"; sleep 2.5
e StateChanged "'idle'"
