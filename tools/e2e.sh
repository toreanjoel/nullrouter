#!/bin/sh
# From a relay to a reply, with the real program: nr relay and nr share
# installed as services, a key made, and nr started with it as on a new drive.
# It installs services, so it is for a machine to throw away.
#   tools/e2e.sh <nr> [docker image to run the relay from]
set -eu
at=start
nr=$(cd "$(dirname "$1")" && pwd)/$(basename "$1") image=${2:-}
top=$(cd "$(mktemp -d)" && pwd -P)
mkdir "$top/vps dir" "$top/rig" "$top/flash"
for d in "vps dir" rig flash; do cp "$nr" "$top/$d/nr"; done
fail() {
  {
    echo "FAILED: $1"
    tail -n 25 "$top"/*.out "$top"/*/*.log 2>&1 || :
    if command -v journalctl >/dev/null; then sudo journalctl -n 12 --no-pager -u nr-relay || :; journalctl --user -n 12 --no-pager -u nr-share || :; fi
    [ -z "$image" ] || docker logs nr-relay 2>&1 || :
  } >"$top/why"
  cat "$top/why"
  exit 1
}

cat >"$top/model.py" <<'PY'
import http.server, json
class M(http.server.BaseHTTPRequestHandler):
    def log_message(s, *a): pass
    def do_GET(s): s.send_response(200); s.end_headers(); s.wfile.write(b'{"data":[{"id":"tiny"}]}')
    def do_POST(s):
        s.rfile.read(int(s.headers["Content-Length"])); s.send_response(200); s.end_headers()
        s.wfile.write(b"data: " + json.dumps({"choices": [{"delta": {"content": "Hello from the rig."}}]}).encode() + b"\n\ndata: [DONE]\n\n")
http.server.ThreadingHTTPServer(("127.0.0.1", 18080), M).serve_forever()
PY
python3 "$top/model.py" &
model=$!
trap 'code=$?; kill $model; [ $code = 0 ] || [ -s "$top/why" ] || fail "the last command, at: $at"' EXIT
for i in $(seq 100); do curl -fs 127.0.0.1:18080 >/dev/null && break; sleep .1; done

at="the relay"; echo "$(date +%T) == $at"
if [ -n "$image" ]; then
  docker run -d --name nr-relay --cap-drop ALL --read-only -p 51820:51820/udp -v nr-relay:/data "$image" relay -address 127.0.0.1 >/dev/null
  sleep 2
  code=$(docker exec nr-relay /nr relay code) || fail "no code from the container"
else
  sudo "$top/vps dir/nr" relay install -address 127.0.0.1 >"$top/relay.out" 2>&1 || fail "relay install"
  code=$(sudo "$top/vps dir/nr" relay code)
fi
case $code in nr1-*) ;; *) fail "not a code: $code" ;; esac

at="the model machine"; echo "$(date +%T) == $at"
# Without a terminal the questions are answered by lines, and it runs here.
printf '%s\n' "$code" 127.0.0.1:18080 laptop "correct horse" "correct horse" | "$top/rig/nr" share >"$top/share.out" 2>&1 &
share=$!
for i in $(seq 100); do grep -q Ready "$top/share.out" && break; sleep .1; done
grep -q Ready "$top/share.out" || fail "share does not get ready"
(sleep 20; kill -9 $share 2>/dev/null) &
kill $share; wait $share || fail "share does not stop cleanly"
"$top/rig/nr" share install >"$top/install.out" 2>&1 || fail "share install"
for i in $(seq 100); do "$top/rig/nr" share | grep -q "relay: *connected" && break; sleep .1; done
"$top/rig/nr" share | tee "$top/doing.out" | grep -q "relay: *connected" || fail "the service does not reach the relay"

at="a new drive"; echo "$(date +%T) == $at"
mv "$top/rig/keys/laptop.key" "$top/flash/"
# Never longer than 40 seconds.
chat() {
  cat >"$top/typed"
  (cd "$top/flash" && exec "$top/flash/nr" -plain -chat) <"$top/typed" >"$top/chat.out" 2>&1 &
  nr_pid=$!
  (sleep 40; kill $nr_pid 2>/dev/null) &
  limit=$!
  wait $nr_pid || :
  kill $limit 2>/dev/null || :
}
printf '%s\n' "correct horse" 1 8192 hello /quit | chat
grep -q "Hello from the rig." "$top/chat.out" || fail "no reply"

at="a relay that restarts, and a key taken back"; echo "$(date +%T) == $at"
if [ -n "$image" ]; then docker restart -t 3 nr-relay >/dev/null; else sudo "$top/vps dir/nr" relay install >/dev/null; fi
end=$(($(date +%s) + 90))
while [ "$(date +%s)" -lt $end ]; do
  printf '%s\n' "correct horse" hello /quit | chat
  grep -q "Hello from the rig." "$top/chat.out" && break
done
grep -q "Hello from the rig." "$top/chat.out" || fail "no reply after the relay restarted"
"$top/rig/nr" share remove laptop >/dev/null
sleep 2
printf '%s\n' "correct horse" hello /quit | chat
if grep -q "Hello from the rig." "$top/chat.out"; then fail "a removed key still works"; fi

at="uninstall"; echo "$(date +%T) == $at"
"$top/rig/nr" share uninstall
if [ -n "$image" ]; then docker rm -f nr-relay >/dev/null; else sudo "$top/vps dir/nr" relay uninstall; fi
sleep 1
"$top/rig/nr" share install >/dev/null 2>&1 && "$top/rig/nr" share uninstall >/dev/null || fail "it can't be installed again"
echo "ok"
