#!/usr/bin/env bash
# End-to-end check of the container: go live, share, watch, play a file, stop -
# and only the two intended ports are open. Needs docker, curl and jq.
#
# It works on deploy/data like a normal installation and creates links and a
# video there, so run it on a fresh checkout only.
set -euo pipefail
cd "$(dirname "$0")/.."

compose() { docker compose -f deploy/docker-compose.yml "$@"; }
inside() { compose exec -T castbuddy "$@"; }
api() { curl -fsS -m 10 -H 'content-type: application/json' "http://127.0.0.1:8080/api/v1$1" "${@:2}"; }
visitor() { curl -fsS -m 10 "http://127.0.0.1:49989$1"; }

fail() {
  echo "FAIL  $1"
  compose logs --tail 60
  exit 1
}

# check <what> <command...>: the command gets 30 seconds to succeed.
check() {
  local what=$1
  shift
  for _ in $(seq 30); do
    if "$@" > /dev/null 2>&1; then
      echo "ok    $what"
      return
    fi
    sleep 1
  done
  fail "$what"
}

mediamtx_runs() { api /status | jq -e .mediamtx_reachable; }
is_live() { api /status | jq -e --arg name "$1" '.live_paths | any(.path == $name)'; }
new_link() { api /shares -d "$1" | jq -er .path; }

# Follows a live link the way a video player does.
plays() {
  local stream piece
  stream=$(visitor "$1/index.m3u8" | grep -m1 '^[^#]')
  piece=$(visitor "$1/$stream" | grep -m1 '^[^#]')
  [ "$(visitor "$1/$piece" | wc -c)" -gt 1000 ]
}

# Ports inside the container that are not limited to the container itself.
# (0A = listening TCP; 07 = UDP, where high numbers are outgoing requests.)
open_ports() {
  inside sh -c 'cat /proc/net/tcp* /proc/net/udp*' |
    awk '$4 == "0A" || $4 == "07" { print $4, $2 }' |
    grep -vE ' ([0-9A-F]*7F|0{24}01000000):' |
    while read -r state address; do
      port=$((16#${address##*:}))
      if [ "$state" = 0A ] || [ "$port" -lt 32768 ]; then echo "$port"; fi
    done | sort -nu | xargs
}

test_video() {
  inside ffmpeg -v error -y "$@" -f lavfi -i testsrc=size=640x360:rate=30 -f lavfi -i sine \
    -t 90 -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 30 -c:a aac "${output[@]}"
}

compose up -d
trap 'compose down > /dev/null 2>&1' EXIT
container=$(compose ps -q castbuddy)

check "MediaMTX runs" mediamtx_runs
curl -fsS http://127.0.0.1:8080/ | grep -q 'id="root"' || fail "the dashboard is served"
echo "ok    the dashboard is served"

# This kind of ffmpeg also checks that a certificate belongs to the server the
# stream is sent to. Version 7 with OpenSSL does not.
inside ffmpeg -hide_banner -buildconf | grep -q enable-gnutls || fail "ffmpeg uses GnuTLS"
echo "ok    ffmpeg uses GnuTLS"

output=(/media/clip.mp4)
test_video || fail "ffmpeg works"
output=(-f flv rtmp://127.0.0.1:1935/ingest)
test_video -re 2> /dev/null &
check "a stream goes live" is_live ingest
link=$(new_link '{"name":"smoke test","kind":"live","target":"ingest"}')
check "a live link plays" plays "$link"
visitor "$link" | grep -q watch.js || fail "the watch page is served"
echo "ok    the watch page is served"

link=$(new_link '{"name":"smoke test","kind":"file","target":"clip.mp4"}')
[ "$(visitor "$link" | wc -c)" -gt 100000 ] || fail "a file can be downloaded"
echo "ok    a file can be downloaded"

api /player/play -d '{"file":"clip.mp4"}' > /dev/null || fail "the player starts"
check "the built-in player goes live" is_live player

# A MediaMTX update may switch on a protocol nobody asked for.
ports=$(open_ports) || fail "the open ports can be listed"
[ "$ports" = "8080 49989" ] || fail "only 8080 and 49989 are open (found: $ports)"
echo "ok    only 8080 and 49989 are open"

compose stop > /dev/null 2>&1
code=$(docker inspect -f '{{.State.ExitCode}}' "$container")
[ "$code" = 0 ] || fail "it stops cleanly (exit code $code)"
echo "ok    it stops cleanly"
