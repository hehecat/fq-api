#!/usr/bin/env bash
set -euo pipefail

font_dir="${FQ_FONT_MAP_DIR:-/app/font_maps}"
bundled_font_dir="/app/font_maps_bundled"
[ -d "$font_dir" ] || mkdir -p "$font_dir"
if [ -d "$bundled_font_dir" ] && [ -z "$(find "$font_dir" -maxdepth 1 -name '*.json' -print -quit 2>/dev/null)" ]; then
  cp -a "$bundled_font_dir"/. "$font_dir"/
fi

mkdir -p \
  "${FQ_CHAPTER_CACHE:-/app/data/chapters/decoded_json}" \
  "${FQ_PLAINTEXT_DIR:-/app/data/chapters/plaintext}" \
  "$(dirname "${FQ_DEVICE_FILE:-/app/data/device.json}")"

if [ "${FQ_ENABLE_ADAPTER:-true}" != "true" ]; then
  exec /app/fq-api
fi

/app/fq-api &
pid_rust=$!

python3 -u /app/adapter.py &
pid_adapter=$!

stop_children() {
  kill -TERM "$pid_rust" "$pid_adapter" 2>/dev/null || true
  wait "$pid_rust" "$pid_adapter" 2>/dev/null || true
}

on_signal() {
  stop_children
  exit 0
}
trap on_signal TERM INT

set +e
wait -n "$pid_rust" "$pid_adapter"
code=$?
stop_children
exit "${code:-1}"
