#!/usr/bin/env bash
# Tests the web interface's defences end to end in a test VM, through the
# HTTPS API and nginx:
#
#   1. TLS 1.3 only: a TLS 1.2 client is refused, then accepted again
#   2. an address that fails too often can no longer sign in, while the
#      session signed in from there goes on; one blocked by hand is refused
#      everything but the health check; blocks are lifted from the VM itself
#   3. an allowed address is never blocked; one's own address cannot be
#   4. an account locks after failed logins and is free again a minute later
#   5. an administrator ends another session
#   6. the session cookie alone opens nothing, reads included: browsers
#      send it to every port of the host name
#   7. wrong passwords over SMB, from a client of its own (a network
#      namespace in the VM), block its address as failed logins do, unknown
#      names do not; a blocked address is refused over SMB whatever it was
#      blocked for, also after a restart, and let in again once lifted,
#      without an attempt counted twice
#
# The host's requests reach the VM from QEMU's gateway (10.0.2.2); that is
# the address that gets blocked. Requests from inside the VM come from this
# machine itself, which is never blocked: they lift the block. Everything is
# put back as a fresh install has it. Runs in the second VM by default (the
# first holds a LAN test); account and password as for vm-storage-test.sh.
set -euo pipefail

export ZENDILOOS_VM=${ZENDILOOS_VM:-2}
root=$(cd "$(dirname "$0")/.." && pwd)
port=${ZENDILOOS_HTTPS_PORT:-$((8442 + ZENDILOOS_VM))}
base="https://127.0.0.1:$port"
api="$base/api/v1"
user=${ZENDILOOS_USER:-admin}
password=${ZENDILOOS_PASSWORD:-correct horse battery}
defaults='{"idle_minutes":30,"account_lock":{"failures":5,"window_minutes":15},
           "auto_block":{"failures":10,"window_minutes":5,"release_after_days":1},"allowed":[]}'
work=$(mktemp -d)
# The SMB client of step 7 and the VM's side of its cable.
netns=zsmb
smb_client=192.168.177.2
smb_server=192.168.177.1

say() { printf '\033[1m%s\033[0m\n' "$*"; }
fail() { printf '\033[31mFAILED: %s\033[0m\n' "$*" >&2; exit 1; }
vm() { "$root/scripts/vm.sh" ssh "$@"; }

# Signs `who` in from the host; its cookies and CSRF token go to $work/$who.*.
sign_in() {
    local who=$1 name=$2 secret=$3
    curl -sk -c "$work/$who.jar" -H "Origin: $base" -H 'Content-Type: application/json' \
        -d "$(jq -n --arg name "$name" --arg password "$secret" '{name: $name, password: $password}')" \
        "$api/auth/login" | jq -er .csrf_token >"$work/$who.csrf"
}

# As `who`, from the host: METHOD PATH [BODY]; prints the body, then the status.
as() {
    local who=$1 method=$2 path=$3 body=${4:-}
    local args=(-sk -b "$work/$who.jar" -c "$work/$who.jar" -X "$method" -H "Origin: $base"
                -H "X-CSRF-Token: $(cat "$work/$who.csrf" 2>/dev/null)" -w '\n%{http_code}')
    [[ -n $body ]] && args+=(-H 'Content-Type: application/json' -d "$body")
    curl "${args[@]}" "$api$path"
}
status() { as "$@" | tail -1; }
body() { as "$@" | sed '$d'; }

# A login attempt from the host; prints the status.
attempt() {
    curl -sk -o /dev/null -w '%{http_code}' -H "Origin: $base" -H 'Content-Type: application/json' \
        -d "$(jq -n --arg name "$1" --arg password "$2" '{name: $name, password: $password}')" "$api/auth/login"
}

# As the administrator from inside the VM, which is never blocked; prints
# the status.
inside() {
    local method=$1 path=$2 body=${3:-} login
    login=$(jq -cn --arg name "$user" --arg password "$password" '{name: $name, password: $password}')
    vm 'bash -s' <<EOF
set -e
jar=/tmp/security-test.jar
if [ ! -s /tmp/security-test.csrf ]; then
    curl -sk -c \$jar -H 'Origin: https://127.0.0.1' -H 'Content-Type: application/json' -d '$login' \
        https://127.0.0.1/api/v1/auth/login | grep -o '"csrf_token":"[^"]*"' | cut -d'"' -f4 >/tmp/security-test.csrf
fi
curl -sk -b \$jar -o /dev/null -w '%{http_code}' -X $method -H 'Origin: https://127.0.0.1' \
    -H "X-CSRF-Token: \$(cat /tmp/security-test.csrf)" -H 'Content-Type: application/json' \
    ${body:+-d '$body'} https://127.0.0.1/api/v1$path
EOF
}

handshake() {
    openssl s_client -connect "127.0.0.1:$port" "$1" -brief </dev/null >/dev/null 2>&1
}

# nginx reloads in the background: new workers take over a moment later.
eventually() {
    for _ in $(seq 1 20); do
        if "$@"; then return 0; fi
        sleep 0.5
    done
    return 1
}

restore() {
    set +e
    inside PUT /security/settings "$(jq -c . <<<"$defaults")" >/dev/null
    inside PUT /system/tls '{"minimum":"tls1_2"}' >/dev/null
    inside POST /security/unblock '{"address":"10.0.2.2"}' >/dev/null
    inside POST /security/unblock "{\"address\":\"$smb_client\"}" >/dev/null
    id=$(body admin GET /accounts 2>/dev/null | jq -r '.[] | select(.name == "smbguess") | .id')
    [[ -n $id ]] && status admin DELETE "/accounts/$id" >/dev/null
    vm "sudo ip netns del $netns; sudo ip link del ${netns}h" >/dev/null 2>&1
    vm 'rm -f /tmp/security-test.jar /tmp/security-test.csrf' >/dev/null 2>&1
    rm -rf "$work"
}
trap restore EXIT

say "Signing in as $user"
sign_in admin "$user" "$password" || fail "cannot sign in"
[[ $(status admin PUT /security/settings "$defaults") == 200 ]] || fail "defaults"

say "1. TLS 1.3 only"
[[ $(status admin PUT /system/tls '{"minimum":"tls1_2"}') == 200 ]] || fail "TLS 1.2 and newer"
vm 'grep -qx "ssl_protocols TLSv1.2 TLSv1.3;" /etc/zendiloos/nginx/tls.conf' || fail "no TLS settings file"
eventually handshake -tls1_2 || fail "TLS 1.2 refused"
[[ $(body admin PUT /system/tls '{"minimum":"tls1_3"}') == '{"minimum":"tls1_3"}' ]] || fail "not set"
eventually eval '! handshake -tls1_2' || fail "a TLS 1.2 client still gets in"
handshake -tls1_3 || fail "TLS 1.3 refused"
[[ $(status admin PUT /system/tls '{"minimum":"tls1_2"}') == 200 ]] || fail "back to 1.2"
eventually handshake -tls1_2 || fail "TLS 1.2 still refused"

say "2. Blocked after failed logins from signing in; by hand from everything"
[[ $(status admin PUT /security/settings \
    '{"idle_minutes":30,"account_lock":null,"auto_block":{"failures":3,"window_minutes":5,"release_after_days":1}}') == 200 ]] \
    || fail "settings"
for _ in 1 2 3; do attempt nobody wrong >/dev/null; done
code=$(attempt "$user" "$password")
[[ $code == 403 ]] || fail "a blocked address signed in: $code"
# The block may hold a whole LAN: who is signed in from there goes on.
[[ $(status admin GET /system/info) == 200 ]] || fail "the admin's session from that address was refused"
[[ $(inside GET /security/blocked) == 200 ]] || fail "the VM itself is refused"
[[ $(inside POST /security/unblock '{"address":"10.0.2.2"}') == 204 ]] || fail "cannot lift the block"
[[ $(attempt "$user" "$password") == 200 ]] || fail "still blocked after lifting"
body admin GET '/logs/audit?action=identity.address_block&limit=1' \
    | jq -e '.entries[0].target == "10.0.2.2"' >/dev/null || fail "no audit entry"
[[ $(inside POST /security/blocked '{"address":"10.0.2.2"}') == 201 ]] || fail "cannot block by hand"
[[ $(status admin GET /system/info) == 403 ]] || fail "the session from an address blocked by hand still works"
[[ $(curl -sk -o /dev/null -w '%{http_code}' "$api/health") == 200 ]] || fail "health check"
[[ $(inside POST /security/unblock '{"address":"10.0.2.2"}') == 204 ]] || fail "cannot lift the block"
[[ $(status admin GET /system/info) == 200 ]] || fail "still blocked after lifting"

say "3. Allowed addresses stay, one's own cannot be blocked"
[[ $(status admin PUT /security/settings \
    '{"idle_minutes":30,"account_lock":null,"auto_block":{"failures":3,"window_minutes":5,"release_after_days":1},"allowed":["10.0.2.0/24"]}') == 200 ]] \
    || fail "settings"
for _ in 1 2 3 4; do attempt nobody wrong >/dev/null; done
[[ $(status admin GET /system/info) == 200 ]] || fail "an allowed address was blocked"
[[ $(status admin POST /security/blocked '{"address":"10.0.2.0/16"}') == 409 ]] || fail "own address blocked"

say "4. Accounts lock, and are free again"
# nginx lets ten logins through at once, then one every six seconds.
sleep 30
[[ $(status admin POST /accounts \
    '{"name":"locktest","role":"user","password":"a long and lonely pass","password_locked":true}') == 201 ]] \
    || fail "account"
[[ $(status admin PUT /security/settings \
    '{"idle_minutes":30,"account_lock":{"failures":3,"window_minutes":1},"auto_block":null}') == 200 ]] || fail "settings"
for _ in 1 2 3; do attempt locktest wrong >/dev/null; done
[[ $(attempt locktest "a long and lonely pass") == 429 ]] || fail "not locked"
sleep 61
[[ $(attempt locktest "a long and lonely pass") == 200 ]] || fail "still locked"

say "5. An administrator ends another session"
sign_in other locktest "a long and lonely pass" || fail "second session"
id=$(body admin GET /security/sessions | jq -er '[.[] | select(.account == "locktest")][0].id') || fail "not listed"
[[ $(status admin DELETE "/security/sessions/$id") == 204 ]] || fail "not ended"
[[ $(status other GET /system/info) == 401 ]] || fail "the ended session still works"
id=$(body admin GET /accounts | jq -r '.[] | select(.name == "locktest") | .id')
[[ $(status admin DELETE "/accounts/$id") == 204 ]] || fail "cleanup"

say "6. The session cookie alone opens nothing"
# What a service on another port of the host name gets from the browser.
alone() { curl -sk -o "$work/alone" -w '%{http_code}' -b "$work/admin.jar" "$api$1"; }
[[ $(alone /auth/session) == 401 ]] || fail "the cookie alone read the session: $(cat "$work/alone")"
[[ $(alone /system/info) == 401 ]] || fail "the cookie alone read the system"
[[ $(curl -sk -o /dev/null -w '%{http_code}' -b "$work/admin.jar" -H 'X-CSRF-Token: guessed' "$api/auth/session") == 401 ]] \
    || fail "a guessed token was taken"
[[ $(curl -sk -o /dev/null -w '%{http_code}' -b "$work/admin.jar" "$api/auth/session?link_token=guessed") == 401 ]] \
    || fail "a link token was taken where none goes"
[[ $(status admin GET /auth/session) == 200 ]] || fail "the session with its token"
body admin GET /auth/session | jq -e 'has("csrf_token") or has("link_token") | not' >/dev/null \
    || fail "the session route told its secrets"

say "7. Wrong passwords over SMB block their address"
vm "command -v smbclient >/dev/null \
    || sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq smbclient >/dev/null"
vm "command -v smbclient" >/dev/null || fail "smbclient is missing in the VM"
vm 'systemctl is-active --quiet smbd' || fail "smbd does not run"
vm "sudo bash -s" <<EOF || fail "no network namespace for the client"
set -e
ip netns del $netns 2>/dev/null || true
ip link del ${netns}h 2>/dev/null || true
ip netns add $netns
ip link add ${netns}h type veth peer name ${netns}g
ip link set ${netns}g netns $netns
ip addr add $smb_server/24 dev ${netns}h
ip link set ${netns}h up
ip netns exec $netns ip link set lo up
ip netns exec $netns ip addr add $smb_client/24 dev ${netns}g
ip netns exec $netns ip link set ${netns}g up
EOF
# Without the account's name in it, which the password rules refuse.
smb_secret='only one client knows this'
# ACCOUNT PASSWORD [TIMES]: signs in over SMB from the client, each time
# over a new connection; prints what smbclient says.
smb_from_client() {
    vm "for _ in \$(seq 1 ${3:-1}); do sudo ip netns exec $netns timeout 20 \
        smbclient -L //$smb_server -U '$1%$2' 2>&1 || true; done"
}
smb_lets_in() { local out; out=$(smb_from_client smbguess "$smb_secret"); grep -q 'IPC\$' <<<"$out"; }
smb_refuses() { ! smb_lets_in; }
smb_blocked() { body admin GET /security/blocked | jq -e --arg ip "$smb_client" 'any(.[]; .address == $ip)' >/dev/null; }
smb_not_blocked() { ! smb_blocked; }

[[ $(status admin POST /accounts \
    "{\"name\":\"smbguess\",\"role\":\"user\",\"password\":\"$smb_secret\",\"password_locked\":true}") == 201 ]] \
    || fail "account"
[[ $(status admin PUT /security/settings \
    '{"idle_minutes":30,"account_lock":null,"auto_block":{"failures":3,"window_minutes":5,"release_after_days":1}}') == 200 ]] \
    || fail "settings"
eventually smb_lets_in || fail "the right password is refused: $(smb_from_client smbguess "$smb_secret")"
# Names nobody has, as clients try them by themselves.
smb_from_client nobodyhere wrong 40 >/dev/null
sleep 7
smb_not_blocked || fail "unknown names blocked the address"
# One old password tried a few times is one attempt of the three.
smb_from_client smbguess wrong 5 >/dev/null
sleep 7
smb_not_blocked || fail "five repeats blocked the address"
# Ten of a minute are one attempt, so this many reach the third.
smb_from_client smbguess wrong 35 >/dev/null
eventually smb_blocked || fail "wrong passwords over SMB did not block: $(vm 'sudo tail -n 2 /var/log/samba/zendiloos-auth.log')"
body admin GET /security/blocked \
    | jq -e --arg ip "$smb_client" 'any(.[]; .address == $ip and .reason == "smb_sign_ins")' >/dev/null \
    || fail "the list does not name SMB: $(body admin GET /security/blocked)"
body admin GET '/logs/audit?action=identity.address_block&limit=1' \
    | jq -e --arg ip "$smb_client" '.entries[0] | .target == $ip and .reason == "automatic_smb"' >/dev/null \
    || fail "the audit log does not name SMB"
body admin GET /notifications \
    | jq -e --arg ip "$smb_client" '[.. | objects | select(.code? == "address_blocked")][0].params
        | .address == $ip and .service == "smb"' >/dev/null || fail "no notification names SMB"
eventually smb_refuses || fail "the blocked address still signs in"
[[ $(vm "smbclient -L //127.0.0.1 -U 'smbguess%$smb_secret' 2>&1 || true") == *'IPC$'* ]] \
    || fail "the VM itself is refused over SMB"
vm 'sudo systemctl restart smbd zendiloosd'
eventually eval '[[ $(status admin GET /system/info) == 200 ]]' || fail "zendiloosd is not back"
smb_refuses || fail "a restart let the blocked address in"
[[ $(inside POST /security/unblock "{\"address\":\"$smb_client\"}") == 204 ]] || fail "cannot lift the block"
eventually smb_lets_in || fail "still refused after lifting"
vm 'sudo systemctl restart zendiloosd'
eventually eval '[[ $(status admin GET /system/info) == 200 ]]' || fail "zendiloosd is not back"
sleep 7
smb_not_blocked || fail "attempts were counted twice after a restart"
# By hand, with a connection open: it ends, and no other is let in.
vm "(sleep 15; echo ls; sleep 1) | sudo ip netns exec $netns timeout 40 \
    smbclient '//$smb_server/IPC\$' -U 'smbguess%$smb_secret' >/tmp/security-smb.txt 2>&1 || true" &
held=$!
sleep 5
[[ -n $(vm "sudo smbstatus -b 2>/dev/null" | grep -F "$smb_client" || true) ]] \
    || fail "no connection from $smb_client is open to try it with"
[[ $(status admin POST /security/blocked "{\"address\":\"$smb_client\"}") == 201 ]] || fail "cannot block by hand"
smb_refuses || fail "an address blocked by hand signs in over SMB"
[[ -z $(vm "sudo smbstatus -b 2>/dev/null" | grep -F "$smb_client" || true) ]] \
    || fail "the connection of the address blocked by hand is still open"
wait "$held" || true
vm 'rm -f /tmp/security-smb.txt'
[[ $(status admin POST /security/unblock "{\"address\":\"$smb_client\"}") == 204 ]] || fail "cannot lift the block"
eventually smb_lets_in || fail "still refused after lifting the block by hand"
id=$(body admin GET /accounts | jq -r '.[] | select(.name == "smbguess") | .id')
[[ $(status admin DELETE "/accounts/$id") == 204 ]] || fail "cleanup"

say "All security tests passed"
