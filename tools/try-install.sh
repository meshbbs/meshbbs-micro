#!/bin/bash
# Installs the board like the website says, on a computer that nobody needs any
# more afterwards, and uses it with nothing but sudo in front. It has no radio,
# so the board keeps looking for one, and the website is a small one of its own.
set -euo pipefail
program=$1

say() { printf '\n== %s\n' "$*"; }
has() { grep -qF -- "$1" <<<"$2" || { echo "no \"$1\" in: $2"; exit 1; }; }
# Fails, and says this
refuses() {
  local want=$1 out
  shift
  if out=$("$@" 2>&1); then echo "this should have failed: $*"; exit 1; fi
  has "$want" "$out"
}

cat > /tmp/website.py <<'EOF'
import http.server

class Site(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        with open("/tmp/heard", "ab") as f:
            f.write(self.rfile.read(int(self.headers["Content-Length"])))
        self.send_response(200)
        self.send_header("Content-Length", "3")
        self.end_headers()
        self.wfile.write(b"OK\n")

http.server.HTTPServer(("127.0.0.1", 8123), Site).serve_forever()
EOF
python3 /tmp/website.py 2>/dev/null &
website=$!
trap 'kill $website' EXIT

sudo mkdir -p /etc/meshbbs
echo '[map]
url = "http://127.0.0.1:8123/api/report"' | sudo tee /etc/meshbbs/config.toml >/dev/null

say "Too early"
sudo install -m 755 "$program" /usr/local/bin/minibbs
refuses "sudo systemctl enable --now minibbs" sudo minibbs map
refuses "sudo systemctl enable --now minibbs" sudo minibbs run
test ! -e /var/lib/meshbbs

say "Install"
sudo useradd --system --groups dialout meshbbs
sudo cp deploy/minibbs.service /etc/systemd/system/
sudo systemctl enable --now minibbs
for _ in $(seq 50); do
  if sudo test -S /var/lib/meshbbs/meshbbs.sock; then break; fi
  sleep 0.2
done
sudo minibbs status

say "Without sudo"
refuses "needs sudo" minibbs status
refuses "needs sudo" minibbs map

say "The map"
has "Not on the map" "$(sudo minibbs map)"
refuses "in quotes" sudo minibbs map Mill Hill Kraków
has "Mill Hill joins the map." "$(sudo minibbs map "Mill Hill" "Kraków")"
has "Mill Hill, Kraków is on the map" "$(sudo minibbs map)"
has "sudo minibbs -c /etc/meshbbs/config.toml map off" "$(sudo minibbs -c /etc/meshbbs/config.toml map)"
has "Off the map." "$(sudo minibbs map off)"
has "name Mill Hill" "$(cat /tmp/heard)"
has "delete" "$(tail -n 2 /tmp/heard)"
sudo minibbs map "Mill Hill" "Kraków"

say "Other commands"
sudo minibbs room add Boats
sudo minibbs backup
sudo minibbs mesh

say "Started by hand, with sudo"
sudo systemctl stop minibbs
sudo minibbs run & sleep 3
sudo minibbs status
sudo pkill -x minibbs
wait $! || true
sudo systemctl start minibbs
sleep 2

say "Every file is the board's, and the board still likes them"
strangers=$(sudo find /var/lib/meshbbs ! -user meshbbs)
test -z "$strangers" || { echo "$strangers"; exit 1; }
sudo systemctl restart minibbs
sleep 3
systemctl is-active minibbs
has "Boats" "$(sudo minibbs room list)"
has "Mill Hill, Kraków is on the map" "$(sudo minibbs map)"
sudo journalctl -u minibbs --no-pager | tail -n 8
