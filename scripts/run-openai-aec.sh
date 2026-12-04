#!/usr/bin/env bash
# Run hosted OpenAI mode through PipeWire's WebRTC echo canceller.
#
# This keeps barge-in enabled on open speakers. The temporary echo-cancelled
# source/sink is removed when the app exits.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CONFIG="${1:-$ROOT/config/openai.toml}"
LOCAL="$ROOT/config/openai.local.toml"

if [[ ! -f "$CONFIG" ]]; then
  echo "config not found: $CONFIG" >&2
  exit 1
fi

if [[ "$CONFIG" == "$ROOT/config/openai.toml" && -f "$LOCAL" ]]; then
  CONFIG="$LOCAL"
fi

if [[ "$CONFIG" == "$ROOT/config/openai.toml" && -z "${OPENAI_API_KEY:-}" ]]; then
  echo "OPENAI_API_KEY is not set and config/openai.local.toml is absent." >&2
  echo "Export OPENAI_API_KEY or create the ignored local config." >&2
  exit 1
fi

exec "$ROOT/scripts/run-local-aec.sh" "$CONFIG" --no-aec --barge-in
