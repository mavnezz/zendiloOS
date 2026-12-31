#!/usr/bin/env bash
# Tests Tailscale's plugin end to end in a test VM, through the HTTPS API,
# with Tailscale's real package from its real archive:
#
#   1. installed by the App Center's job: the archive with the key
#      zendiloOS ships, nothing but tailscale taken from it, tailscaled
#      running without logs to Tailscale; a second installation is refused
#   2. not signed in, and no page to sign in at until someone asks; then
#      it is there, on https, and the settings are zendiloOS's
#   3. an archive that is gone, and one signed with a key that is not its
#      own: a check for updates succeeds and names it; well again, it does not
#   4. the firewall's rules for tailscale0 stand against Tailscale's own
#      accept, which comes later: the web interface is reached, SSH is not
#   5. removed: no package, archive, key, setting or state is left
#
# Nobody signs in: that takes an account. So step 4 plays Tailscale's end
# itself: with tailscaled stopped, a network namespace is joined to the VM
# by a veth pair whose end in the VM is named tailscale0, and Tailscale's
# rule is put in by hand as Tailscale writes it (the chain ts-input of the
# table filter, called first by INPUT). Everything is put back as it was.
# Needs the VM running with the package installed and set up, and the
# internet; account and password as for vm-storage-test.sh. Runs in the
# second VM by default (the first holds a LAN test).
set -euo pipefail

export ZENDILOOS_VM=${ZENDILOOS_VM:-2}
root=$(cd "$(dirname "$0")/.." && pwd)
base="https://127.0.0.1:${ZENDILOOS_HTTPS_PORT:-$((8442 + ZENDILOOS_VM))}"
api="$base/api/v1"
user=${ZENDILOOS_USER:-admin}
password=${ZENDILOOS_PASSWORD:-correct horse battery}
nas=100.64.77.1
client=100.64.77.2
shipped=/usr/share/zendiloos/tailscale-archive-keyring.gpg
work=$(mktemp -d)

say() { printf '\033[1m%s\033[0m\n' "$*"; }
fail() { printf '\033[31mFAILED: %s\033[0m\n' "$*" >&2; exit 1; }
vm() { "$root/scripts/vm.sh" ssh "$@"; }

wait_for() {
    local what=$1 check=$2 seconds=${3:-60}
    for _ in $(seq 1 "$seconds"); do
        if eval "$check" >/dev/null 2>&1; then return 0; fi
        sleep 1
    done
    fail "timed out waiting for $what"
}

sign_in() {
    curl -sk -c "$work/jar" -H "Origin: $base" -H 'Content-Type: application/json' \
        -d "$(jq -n --arg name "$user" --arg password "$password" '{name: $name, password: $password}')" \
        "$api/auth/login" | jq -er .csrf_token >"$work/csrf"
}

# METHOD PATH [BODY]: prints the HTTP status; what it answered is in $work/answer.
call() {
    local method=$1 path=$2 body=${3:-}
    local args=(-sk -m 90 -o "$work/answer" -w '%{http_code}' -b "$work/jar" -c "$work/jar" -X "$method"
                -H "Origin: $base" -H "X-CSRF-Token: $(cat "$work/csrf")")
    [[ -n $body ]] && args+=(-H 'Content-Type: application/json' -d "$body")
    curl "${args[@]}" "$api$path"
}
get() { [[ $(call GET "$1") == 200 ]] || fail "GET $1: $(cat "$work/answer")"; cat "$work/answer"; }
tailscale() { get /tailscale; }

# PATH: a job started there runs to its end.
job() {
    local id state
    [[ $(call POST "$1") == 202 ]] || fail "POST $1: $(cat "$work/answer")"
    id=$(jq -er .id "$work/answer")
    wait_for "the job of $1" "[[ \$(get /jobs/$id | jq -r .state) != running ]]" 900
    state=$(get "/jobs/$id" | jq -r '.state + " " + (.error_code // "") + " " + (.error_detail // "")')
    [[ $state == succeeded* ]] || fail "$1: $state"
}

# A check for updates runs to its end; prints the archives it left out.
check_updates() {
    local before
    before=$(get /system/updates | jq -r '.checked_at // 0')
    sleep 1
    [[ $(call POST /system/updates/check) == 2* ]] || fail "checking: $(cat "$work/answer")"
    wait_for "the check for updates" "[[ \$(get /system/updates | jq -r '.checked_at // 0') -gt $before ]]" 600
    get /system/updates | jq -e '.packages_error == null' >/dev/null || fail "the check: $(jq -c .packages_error "$work/answer")"
    get /system/updates | jq -r '.skipped_archives | join(" ")'
}

firewall() {
    [[ $(call PUT /security/firewall "$1") == 202 ]] || fail "the firewall: $(cat "$work/answer")"
    [[ $(call POST /security/firewall/confirm) == 204 ]] || fail "confirming: $(cat "$work/answer")"
}

# Whether the client behind tailscale0 gets a TCP connection to PORT.
reaches() { vm "sudo timeout 3 ip netns exec tstest bash -c 'exec 3<>/dev/tcp/$nas/$1'" >/dev/null 2>&1; }

archive_well() {
    vm "sudo sed -i '/pkgs.tailscale.com/d' /etc/hosts
        [ ! -e /var/tmp/tailscale-key.kept ] || sudo mv /var/tmp/tailscale-key.kept $shipped"
}
client_down() {
    vm "sudo iptables -D INPUT -j ts-input; sudo iptables -F ts-input; sudo iptables -X ts-input
        sudo ip netns del tstest; sudo ip link del tailscale0" >/dev/null 2>&1 || true
}
cleanup() {
    archive_well >/dev/null 2>&1 || true
    call PUT /security/firewall '{"enabled":false,"fallback":"allow","rules":[]}' >/dev/null 2>&1 || true
    call POST /security/firewall/confirm >/dev/null 2>&1 || true
    client_down
    rm -rf "$work"
}
trap cleanup EXIT

sign_in || fail "cannot sign in"
[[ $(tailscale | jq -r .installed) == false ]] || fail "Tailscale is installed already: remove it first"

say "1. Installed from its own archive, and nothing else from there"
[[ $(call POST /tailscale/connect) == 409 ]] || fail "connected without being installed: $(cat "$work/answer")"
job /tailscale/install
[[ $(tailscale | jq -r .installed) == true ]] || fail "not installed: $(cat "$work/answer")"
[[ $(vm "systemctl is-active tailscaled") == active ]] || fail "tailscaled does not run"
vm "cmp $shipped /etc/apt/keyrings/zendiloos-tailscale.gpg" || fail "apt reads another key than the one shipped"
environment=$(vm "sudo cat /proc/\$(systemctl show -p MainPID --value tailscaled)/environ | tr '\0' '\n'")
[[ $environment == *TS_NO_LOGS_NO_SUPPORT=true* ]] || fail "tailscaled logs to Tailscale"
policy=$(vm "apt-cache policy tailscale")
grep -Eq 'Installed: [0-9]' <<<"$policy" && grep -Eq '^ \*\*\* [0-9.]+ 500$' <<<"$policy" \
    || fail "the pin of tailscale: $(head -6 <<<"$policy")"
policy=$(vm "apt-cache policy")
[[ $policy == *"-1 https://pkgs.tailscale.com"* ]] || fail "the pin of all else: $policy"
[[ $(call POST /tailscale/install) == 409 ]] || fail "installed twice: $(cat "$work/answer")"

say "2. The page to sign in at, once asked for"
wait_for "tailscaled to know it is not signed in" "[[ \$(tailscale | jq -r .node.state) == signed_out ]]"
tailscale | jq -e '.node.sign_in_url == null' >/dev/null || fail "a page to sign in at, unasked"
[[ $(call POST /tailscale/connect) == 200 ]] || fail "connecting: $(cat "$work/answer")"
wait_for "the page to sign in at" "tailscale | jq -e '.node.sign_in_url | startswith(\"https://login.tailscale.com/\")'"
prefs=$(vm "sudo tailscale debug prefs")
jq -e '.RouteAll == false and .CorpDNS == false and .RunSSH == false
       and ((.AdvertiseRoutes // []) | length) == 0' <<<"$prefs" >/dev/null || fail "the settings: $prefs"

say "3. A broken archive holds no update back"
vm "echo '127.0.0.1 pkgs.tailscale.com' | sudo tee -a /etc/hosts" >/dev/null
skipped=$(check_updates)
[[ $skipped == pkgs.tailscale.com ]] || fail "the archive is gone, left out: '$skipped'"
archive_well
vm "sudo cp $shipped /var/tmp/tailscale-key.kept && sudo cp /usr/share/keyrings/debian-archive-keyring.gpg $shipped"
skipped=$(check_updates)
[[ $skipped == pkgs.tailscale.com ]] || fail "the archive is signed by another, left out: '$skipped'"
archive_well
skipped=$(check_updates)
[[ -z $skipped ]] || fail "the archive is well, left out: '$skipped'"

say "4. The firewall stands against Tailscale's accept"
vm "sudo bash -s" <<END
set -e
systemctl stop tailscaled
ip link del tailscale0 2>/dev/null || true
ip netns add tstest
ip link add tailscale0 type veth peer name ts1
ip link set ts1 netns tstest
ip addr add $nas/30 dev tailscale0
ip link set tailscale0 up
ip netns exec tstest ip addr add $client/30 dev ts1
ip netns exec tstest ip link set ts1 up
iptables -N ts-input
iptables -A ts-input -i tailscale0 -j ACCEPT
iptables -I INPUT 1 -j ts-input
END
wait_for "the client behind tailscale0" "reaches 443" 20
reaches 22 || fail "without rules SSH is not reached through tailscale0"
interface() { jq -nc --arg s "$1" --arg a "$2" '{enabled: true, interface: "tailscale0", service: $s, source: "any", action: $a}'; }
firewall "$(jq -nc --argjson r "[$(interface web_interface allow),$(interface smb allow),$(interface nfs allow),$(interface all deny)]" \
    '{enabled: true, fallback: "allow", rules: $r}')"
reaches 443 || fail "the web interface is not reached through tailscale0"
if reaches 22; then fail "SSH is reached through tailscale0 past the firewall's refusal"; fi
vm true || fail "the rules for tailscale0 count for another connection"
firewall '{"enabled":false,"fallback":"allow","rules":[]}'
client_down
vm "sudo systemctl start tailscaled"

say "5. Removed, with nothing left"
job /tailscale/remove
[[ $(tailscale | jq -r .installed) == false ]] || fail "still installed: $(cat "$work/answer")"
left=$(vm "dpkg-query -W -f '\${Status}\n' tailscale 2>/dev/null | grep -v 'unknown ok not-installed'
    sudo find /etc /var/lib/tailscale /run/tailscale -iname '*tailscale*' 2>/dev/null; true")
[[ -z $left ]] || fail "left behind: $left"
[[ $(call POST /tailscale/remove) == 409 ]] || fail "removed twice: $(cat "$work/answer")"

say "Tailscale's plugin passed"
