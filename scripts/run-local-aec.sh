#!/usr/bin/env bash
# Run Danphe through PipeWire's WebRTC echo canceller.
#
# This creates a temporary echo-cancelled source/sink, makes them the session
# default for the lifetime of the app, and restores the previous defaults and
# unloads the module on exit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CONFIG="${1:-$ROOT/config/local.toml}"
if (( $# > 0 )); then
  shift
fi

old_source="$(pactl get-default-source)"
old_sink="$(pactl get-default-sink)"

source_name="danphe_aec_source_$$"
sink_name="danphe_aec_sink_$$"

module_id="$(pactl load-module module-echo-cancel \
  source_name="$source_name" \
  sink_name="$sink_name" \
  aec_method=webrtc \
  source_master="$old_source" \
  sink_master="$old_sink")"

cleanup() {
  pactl set-default-source "$old_source" >/dev/null 2>&1 || true
  pactl set-default-sink "$old_sink" >/dev/null 2>&1 || true
  pactl unload-module "$module_id" >/dev/null 2>&1 || true
}
trap cleanup EXIT INT TERM

pactl set-default-source "$source_name"
pactl set-default-sink "$sink_name"

cd "$ROOT"
cargo run -p danphe-cli -- run --config "$CONFIG" "$@"
