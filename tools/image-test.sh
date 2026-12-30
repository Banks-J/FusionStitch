#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Checks a built image under the restrictions it is meant to run with.
# Usage: tools/image-test.sh IMAGE   (set ENGINE=podman to use Podman)
set -euo pipefail
image=$1
run() {
  "${ENGINE:-docker}" run --rm --read-only --network none --cap-drop ALL \
    --security-opt no-new-privileges --tmpfs /tmp "$@"
}

run "$image" --version

# Writes video with both encoders, tags it, and lets FFmpeg read the tag back.
run --entrypoint sh "$image" -euc '
  [ "$(id -u)" -ne 0 ]
  for codec in libx264 libx265; do
    ffmpeg -v error -f lavfi -i testsrc2=s=640x320:r=30 -frames:v 30 \
      -pix_fmt yuv420p -c:v $codec -y /tmp/t.mp4
    fusionstitch tag360 /tmp/t.mp4
    info=$(ffprobe -v error -count_frames -show_streams /tmp/t.mp4)
    echo "$info" | grep -qi "projection=equirectangular"
    echo "$info" | grep -q "nb_read_frames=30"
    echo "$codec: ok"
  done
  # The filter that trims copied sound (see video.rs).
  ffmpeg -v error -f lavfi -i sine=d=3 -c:a aac -y /tmp/a.mp4
  ffmpeg -v error -i /tmp/a.mp4 -c copy -bsf:a "noise=drop=lt(pts*tb\,-0.011)+gte(pts*tb\,1.0)" -y /tmp/b.mp4
  length=$(ffprobe -v error -show_entries format=duration -of csv=p=0 /tmp/b.mp4)
  case "$length" in 1.0*) echo "sound: ok" ;; *) echo "sound length $length"; exit 1 ;; esac'

# The web interface has to start, answer local requests only, and stop cleanly.
id=$("${ENGINE:-docker}" run -d --rm --read-only --cap-drop ALL \
  --security-opt no-new-privileges --tmpfs /tmp -p 127.0.0.1:18080:8080 "$image")
trap '"${ENGINE:-docker}" kill "$id" >/dev/null 2>&1 || true' EXIT
for _ in $(seq 20); do
  curl -sf -o /dev/null http://localhost:18080/ && break
  sleep 0.5
done
curl -sf http://localhost:18080/ | grep -q "<title>FusionStitch</title>"
[ "$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: example.org' http://localhost:18080/)" = 403 ]
"${ENGINE:-docker}" stop -t 5 "$id" >/dev/null
echo "web interface: ok"

# With a password, everything but the login page is closed, and HTTPS is on.
id=$("${ENGINE:-docker}" run -d --rm --read-only --cap-drop ALL \
  --security-opt no-new-privileges --tmpfs /tmp -p 127.0.0.1:18080:8080 \
  -e FUSIONSTITCH_PASSWORD="for testing" "$image")
status() { curl -sk -o /dev/null -w '%{http_code}' "$@"; }
for _ in $(seq 20); do
  [ "$(status https://localhost:18080/login.html)" = 200 ] && break
  sleep 0.5
done
[ "$(status https://localhost:18080/app.js)" = 401 ]
[ "$(status -H 'content-type: application/json' -d '{"password":"wrong one"}' \
  https://localhost:18080/login)" = 401 ]
[ "$(status -H 'content-type: application/json' -d '{"password":"for testing"}' \
  https://localhost:18080/login)" = 200 ]
echo "login: ok"
