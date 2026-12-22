#!/usr/bin/env bash
# Tests the recovery mode (docs/architecture.md, 4.15), end to end in a
# test VM, through GRUB, systemd and the HTTPS API:
#
#   1. a configuration backup is downloaded; an account made after it
#      shows later whether the backup came back
#   2. GRUB's configuration has the entry "zendiloOS (recovery)", with the
#      kernel GRUB starts by default (which may be newer than the running one)
#   3. started into it once (grub-reboot): no pool imported, Samba off,
#      zendiloosd with an empty database of its own whose setup offers only
#      the restore; making an administrator is refused
#   4. the backup restored with the console's setup code: the machine
#      restarts normally, its pools imported, the backup's configuration in
#      place (the account made after it gone), GRUB's default as it was
#
# Needs the VM running with the package installed and set up, with a pool.
# Runs in the second VM by default (the first holds a LAN test).
set -euo pipefail

export ZENDILOOS_VM=${ZENDILOOS_VM:-2}
[[ $ZENDILOOS_VM != 1 ]] || { echo "not on VM 1: it holds the LAN test" >&2; exit 1; }
root=$(cd "$(dirname "$0")/.." && pwd)
base="https://127.0.0.1:${ZENDILOOS_HTTPS_PORT:-$((8442 + ZENDILOOS_VM))}"
api="$base/api/v1"
user=${ZENDILOOS_USER:-admin}
password=${ZENDILOOS_PASSWORD:-correct horse battery}
passphrase="recovery test passphrase $(date +%s)"
marker="rec$(date +%s)"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

say() { printf '\033[1m%s\033[0m\n' "$*"; }
check() { printf '   ✓ %s\n' "$*"; }
fail() { printf '\033[31mFAILED: %s\033[0m\n' "$*" >&2; exit 1; }
vm() { "$root/scripts/vm.sh" ssh "$@"; }

sign_in() {
    curl -sk -c "$work/jar" -H "Origin: $base" -H 'Content-Type: application/json' \
        -d "$(jq -n --arg name "$user" --arg password "$password" '{name: $name, password: $password}')" \
        "$api/auth/login" | jq -er .csrf_token >"$work/csrf"
}

call() {
    local method=$1 path=$2 body=${3:-}
    local args=(-sk --max-time 60 -b "$work/jar" -c "$work/jar" -X "$method" -H "Origin: $base"
                -H "X-CSRF-Token: $(cat "$work/csrf" 2>/dev/null)")
    [[ -n $body ]] && args+=(-H 'Content-Type: application/json' -d "$body")
    curl "${args[@]}" "$api$path"
}

wait_for() {
    local what=$1 test=$2 seconds=${3:-180}
    for _ in $(seq 1 "$seconds"); do
        if eval "$test" >/dev/null 2>&1; then return 0; fi
        sleep 1
    done
    fail "timed out waiting for $what"
}

boot_id() { vm 'cat /proc/sys/kernel/random/boot_id' 2>/dev/null; }
booted_anew() {
    local now
    now=$(boot_id) || return 1
    [[ -n $now && $now != "$1" ]]
}

say "Signing in as $user"
sign_in || fail "cannot sign in"

say "1. A configuration backup, and an account made after it"
curl -skf -b "$work/jar" -H "Origin: $base" -H "X-CSRF-Token: $(cat "$work/csrf")" \
    -H 'Content-Type: application/json' -d "$(jq -n --arg p "$passphrase" '{passphrase: $p}')" \
    -o "$work/backup.tar.zst.age" "$api/configuration/backup/download" || fail "no backup"
call POST /accounts "$(jq -n --arg n "$marker" '{name: $n, role: "user", password: "recovery test Secret 1"}')" \
    | jq -e .id >/dev/null || fail "no account $marker"
pools_before=$(vm 'sudo zpool list -H -o name' | sort | tr '\n' ' ')
[[ -n ${pools_before// } ]] || fail "no pool imported to begin with"
uid_before=$(vm "id -u $marker") || fail "$marker has no Linux user"
hostid_before=$(vm 'od -An -tx1 /etc/hostid')
saved_before=$(vm 'sudo grub-editenv list' | sed -n 's/^saved_entry=//p')
check "backup $(du -h "$work/backup.tar.zst.age" | cut -f1); pools: $pools_before"

say "2. GRUB's entry \"zendiloOS (recovery)\""
vm "sudo grep -qF \"'zendiloos-recovery'\" /boot/grub/grub.cfg" || fail "no recovery entry in grub.cfg"
# The kernel GRUB starts by default, as zendiloOS saved it; the running one
# where none is saved.
kernel=$(sed -n 's/.*>gnulinux-\(.*\)-advanced-.*/\1/p' <<<"$saved_before")
[[ -n $kernel ]] || kernel=$(vm 'uname -r')
vm "sudo sed -n \"/'zendiloos-recovery'/,/^}/p\" /boot/grub/grub.cfg" >"$work/entry"
linux=$(grep -E '^\s*linux\s' "$work/entry")
grep -qF "/boot/vmlinuz-$kernel " <<<"$linux" \
    && grep -qF 'systemd.unit=zendiloos-recovery.target zendiloos.recovery' <<<"$linux" \
    || fail "the entry does not start $kernel into the recovery target: $(cat "$work/entry")"
check "it starts $kernel into zendiloos-recovery.target"

say "3. Started into the recovery mode"
boot=$(boot_id)
vm 'sudo grub-reboot zendiloos-recovery && sudo systemctl reboot' || true
wait_for "a new boot" "booted_anew $boot" 600
wait_for "the recovery mode's web interface" \
    "curl -skf $api/setup | jq -e '.recovery == true'" 300
vm 'grep -qw zendiloos.recovery /proc/cmdline' || fail "not started with zendiloos.recovery"
[[ -z $(vm 'sudo zpool list -H -o name') ]] || fail "pools are imported in the recovery mode"
! vm 'systemctl is-active --quiet smbd' || fail "Samba runs in the recovery mode"
vm 'sudo test -s /var/lib/zendiloos/recovery/setup-code' || fail "no setup code of the recovery mode"
status=$(curl -sk -o "$work/refused.json" -w '%{http_code}' -H "Origin: $base" -H 'Content-Type: application/json' \
    -d "$(jq -n --arg c "$(vm 'sudo cat /var/lib/zendiloos/recovery/setup-code')" \
        '{setup_code: $c, name: "intruder", password: "recovery test Secret 2"}')" "$api/setup")
[[ $status == 409 ]] && jq -e '.code == "recovery_mode"' "$work/refused.json" >/dev/null \
    || fail "an administrator was made in the recovery mode ($status): $(cat "$work/refused.json")"
check "no pool, no Samba, only the restore offered"

say "4. The backup restored: the machine starts normally"
code=$(vm 'sudo cat /var/lib/zendiloos/recovery/setup-code')
boot=$(boot_id)
status=$(curl -sk -o "$work/restored.json" -w '%{http_code}' -X POST -H "Origin: $base" \
    -H 'Content-Type: application/octet-stream' \
    -H "X-Zendiloos-Passphrase: $(printf %s "$passphrase" | base64 -w0)" \
    -H "X-Zendiloos-Setup-Code: $code" --data-binary "@$work/backup.tar.zst.age" "$api/setup/restore")
[[ $status == 200 ]] || fail "not restored ($status): $(cat "$work/restored.json")"
check "restored: $(jq -c '{host_name, warnings}' "$work/restored.json")"
wait_for "the restart" "booted_anew $boot" 600
wait_for "the web interface" "curl -skf $api/setup | jq -e '.recovery == false and .required == false'" 300
! vm 'grep -qw zendiloos.recovery /proc/cmdline' || fail "started into the recovery mode again"
sign_in || fail "the backup's administrator cannot sign in"
call GET /accounts | jq -e --arg n "$marker" 'all(.[]; .name != $n)' >/dev/null \
    || fail "$marker, made after the backup, is still there"
wait_for "the pools" "[[ \"\$(vm 'sudo zpool list -H -o name' | sort | tr '\n' ' ')\" == \"$pools_before\" ]]" 120
! vm 'sudo test -e /var/lib/zendiloos/recovery' || fail "the recovery mode's state is left"
[[ $(vm 'od -An -tx1 /etc/hostid') == "$hostid_before" ]] || fail "the host id changed"
vm '! sudo ls /var/lib/zendiloos/restore | grep incoming' >/dev/null || fail "the restore left the backup's database"
# The Linux user of the account the restore took back stays, and the
# account made again has it: with it goes the user.
again=$(call POST /accounts "$(jq -n --arg n "$marker" '{name: $n, role: "user", password: "recovery test Secret 1"}')" \
    | jq -er .id) || fail "$marker cannot be made again: its Linux user is in the way"
[[ $(vm "id -u $marker") == "$uid_before" ]] || fail "$marker has another UID than before"
call DELETE "/accounts/$again" >/dev/null
! vm "id -u $marker" >/dev/null 2>&1 || fail "the Linux user of $marker stayed"
[[ $(vm 'sudo grub-editenv list' | sed -n 's/^saved_entry=//p') == "$saved_before" ]] \
    || fail "GRUB's default changed"
check "the backup's configuration, the pools ($pools_before), GRUB's default as before"

say "All recovery tests passed"
