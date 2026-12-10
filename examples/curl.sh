#!/bin/sh
# EMBEDBLAZE_URL (default http://127.0.0.1:8869) and EMBEDBLAZE_TOKEN from the environment.
set -eu
url=${EMBEDBLAZE_URL:-http://127.0.0.1:8869}
curl -sf "$url/health"
echo
curl -sf --max-time 2 -H "Authorization: Bearer $EMBEDBLAZE_TOKEN" -H 'Content-Type: application/json' \
  -d '{"kind":"query","texts":["how do I reset my password?"]}' "$url/v1/embed" | head -c 120
echo
