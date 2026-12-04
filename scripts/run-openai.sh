#!/usr/bin/env bash
# Run Danphe with the premium hosted OpenAI configuration.
#
# Prefers the git-ignored config/openai.local.toml when present, otherwise uses
# config/openai.toml with OPENAI_API_KEY from the environment.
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

cd "$ROOT"
export RUST_LOG="${RUST_LOG:-info}"
exec cargo run -p danphe-cli -- run --config "$CONFIG"
