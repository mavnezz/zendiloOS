#!/usr/bin/env bash
# Tests the configuration backup end to end, through the HTTPS API, with
# getent, testparm, smbclient and the database inside the VMs:
#
#   On the second VM (the source):
#   1. an account made for the test (its UID noted, an SMB password set),
#      SSH without root's login and a time zone, so there is something to
#      carry (SSH stays on port 22: the test reaches the VMs through it);
#      acme.sh's account and certificate, laid out as zendiloOS has acme.sh
#      keep them, as acme.sh 3.1.1 leaves them after an issue
#   2. a backup downloaded with a passphrase: age's format; a passphrase too
#      short refused
#   3. a scheduled backup into a share's folder, run now, the last two
#      written kept of three, written as the file manager writes for the
#      administrator; names put there by someone else (one stamped years
#      ahead, another machine's) neither count nor go
#   4. restores refused: the wrong passphrase, something not a backup; one
#      without a session (or instead of a setup that is done) at once,
#      before its body is through, which nginx passes on as it comes
#   On a fresh third VM (the target, installed but never set up):
#   5. the backup restored instead of the first setup, with the setup code;
#      zendiloosd starts again with it
#   6. the source's administrator signs in; the test account is there with
#      its UID and its SMB password (smbclient), the source's name, time
#      zone and SSH's rules too; the network stays the target's own; the
#      Backup plugin's key and the projects' files are the source's, where
#      it has them; acme.sh's keys and what the CA answered are the
#      source's, of its settings only what zendiloOS needs, all of them its
#      account's alone
#   6b. a backup whose acme.sh settings set a hook acme.sh would run,
#      restored on the target: acme.sh's files refused and said so, what
#      the target had of them left as it was, a file changed there since
#      too (so none of the refused files was written)
#   7. back on the second VM, a database newer than its release is refused:
#      a backup of the target's after a migration row from the future
#   8. on the second VM, a backup taken while a share was being deleted,
#      restored after a share of that name was made anew: today's share
#      keeps its data, the one being deleted is offered again (on today's
#      dataset of its name) and can be deleted, and the sessions of the
#      backup are not taken back; restored once more after that deletion,
#      the share is offered again with no dataset of its name and is
#      deleted all the same
#
# Needs both VMs running with the package installed: the second set up
# (account and password as for vm-storage-test.sh) with a pool and a share
# for step 3 (ZENDILOOS_BACKUP_SHARE, the first share otherwise); the third
# fresh, never set up:
#   ZENDILOOS_VM=3 just vm create && ZENDILOOS_VM=3 just vm start && ZENDILOOS_VM=3 just vm install
#   just vm-config-backup-test
#   ZENDILOOS_VM=3 just vm destroy
# The second VM is put back as it was (its account, SSH, time zone, plan);
# step 8 restores a backup of its own onto it, after which its firewall is
# at the defaults (the backup's rules are forgotten, not confirmed). The
# third keeps the restored configuration.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
source_vm=${ZENDILOOS_SOURCE_VM:-2}
target_vm=${ZENDILOOS_TARGET_VM:-3}
[[ $source_vm != 1 && $target_vm != 1 ]] || { echo "not on VM 1: it holds the LAN test" >&2; exit 1; }
user=${ZENDILOOS_USER:-admin}
password=${ZENDILOOS_PASSWORD:-correct horse battery}
passphrase="vm test passphrase $(date +%s)"
work=$(mktemp -d)

say() { printf '\033[1m%s\033[0m\n' "$*"; }
check() { printf '   ✓ %s\n' "$*"; }
fail() { printf '\033[31mFAILED: %s\033[0m\n' "$*" >&2; exit 1; }
on() { local vm=$1; shift; ZENDILOOS_VM=$vm "$root/scripts/vm.sh" ssh "$@"; }
base() { echo "https://127.0.0.1:$((8442 + $1))"; }

# call VM METHOD PATH [BODY]: as the administrator signed in on that VM.
call() {
    local vm=$1 method=$2 path=$3 body=${4:-}
    local args=(-sk --max-time 60 -b "$work/$vm.jar" -c "$work/$vm.jar" -X "$method" -H "Origin: $(base "$vm")"
                -H "X-CSRF-Token: $(cat "$work/$vm.csrf" 2>/dev/null)")
    [[ -n $body ]] && args+=(-H 'Content-Type: application/json' -d "$body")
    curl "${args[@]}" "$(base "$vm")/api/v1$path"
}

sign_in() {
    local vm=$1
    curl -sk -c "$work/$vm.jar" -H "Origin: $(base "$vm")" -H 'Content-Type: application/json' \
        -d "$(jq -n --arg name "$user" --arg password "$password" '{name: $name, password: $password}')" \
        "$(base "$vm")/api/v1/auth/login" | jq -er .csrf_token >"$work/$vm.csrf"
}

wait_for() {
    local what=$1 test=$2 seconds=${3:-180}
    for _ in $(seq 1 "$seconds"); do
        if eval "$test" >/dev/null 2>&1; then return 0; fi
        sleep 1
    done
    fail "timed out waiting for $what"
}

# restore VM PATH ARCHIVE PASSPHRASE [SETUP CODE]: the HTTP status, the body in $work/restored.json.
restore() {
    local vm=$1 path=$2 archive=$3 phrase=$4 code=${5:-}
    local args=(-sk -o "$work/restored.json" -w '%{http_code}' -X POST -H "Origin: $(base "$vm")"
                -H 'Content-Type: application/octet-stream'
                -H "X-Zendiloos-Passphrase: $(printf %s "$phrase" | base64 -w0)" --data-binary "@$archive")
    if [[ $path == /configuration/restore ]]; then
        args+=(-b "$work/$vm.jar" -H "X-CSRF-Token: $(cat "$work/$vm.csrf")")
    fi
    [[ -n $code ]] && args+=(-H "X-Zendiloos-Setup-Code: $code")
    curl "${args[@]}" "$(base "$vm")/api/v1$path"
}

ssh_before= zone_before= plan_before= restored_source= cfgdel_made= acme_made=
# acme.sh's state the test puts on the source (architecture 4.11): an
# account at Let's Encrypt and a certificate with an ECDSA key, numbered
# 901, no number of the machine's own.
acme=/var/lib/zendiloos-acme
acme_ca=accounts/901/ca/acme-v02.api.letsencrypt.org/directory
acme_cert=certificates/901/nas.example.org_ecc
acme_ca_conf="CA_EMAIL='admin@example.org'
ACCOUNT_URL='https://acme-v02.api.letsencrypt.org/acme/acct/2389473'
CA_KEY_HASH='q4Xn0Rk+p/2vJw8YtEa1c3sQ9LhUe6bGmD7fZoI5WxA='"
# acme_digests VM: the keys and what the CA answered, by their digests.
acme_digests() {
    on "$1" "sudo sh -c 'cd $acme && sha256sum $acme_ca/account.key $acme_ca/account.json $acme_cert/nas.example.org.key'"
}
# The share step 8 makes, its dataset and its mount gone: through the API
# where it is offered, by hand otherwise (also its row).
cleanup_cfgdel() {
    local id job
    id=$(call "$source_vm" GET /shares | jq -r '.[]? | select(.name == "cfgdel") | .id' 2>/dev/null)
    if [[ -n $id ]] && job=$(call "$source_vm" POST "/shares/$id/delete" '{"confirm":"cfgdel"}' | jq -er .id 2>/dev/null)
    then
        for _ in $(seq 1 60); do
            [[ $(call "$source_vm" GET "/jobs/$job" | jq -r .state 2>/dev/null) != running ]] && break
            sleep 1
        done
    fi
    on "$source_vm" "sudo systemctl disable --now volume$share_volume-cfgdel.mount; \
        sudo rm -f /etc/systemd/system/volume$share_volume-cfgdel.mount; sudo systemctl daemon-reload; \
        sudo zfs destroy -r $pool/cfgdel; \
        sudo -u zendiloos sqlite3 /var/lib/zendiloos/zendiloos.db \
            \"PRAGMA foreign_keys = ON; DELETE FROM shares WHERE name = 'cfgdel'\"" >/dev/null 2>&1
}

# slow_restore VM PATH: a restore of 100 MB sent at 20 KB/s; the HTTP
# status within 15 seconds (000: none). nginx passes the body on as it
# comes, so zendiloosd answers one it refuses at once; collected first,
# nothing would come before the whole body. From a file, not a pipe: curl
# reads a pipe before it reads the answer, and would wait for the pipe.
# nginx may answer 502 instead: zendiloosd's refusal ends the connection
# while nginx still sends it the body, and when nginx's next write fails
# before it read the answer it has no answer to pass on. Still refused
# before the body is through, but not said: tried again, three times at
# most, for the answer itself.
slow_refusal() {
    local vm=$1 path=$2 code
    for _ in 1 2 3; do
        code=$(slow_restore "$vm" "$path")
        [[ $code == 502 ]] || break
    done
    echo "$code"
}
slow_restore() {
    local vm=$1 path=$2
    [[ -e $work/slow.bin ]] || truncate -s 100M "$work/slow.bin"
    rm -f "$work/slow.json"
    curl -sk -o "$work/slow.json" -w '%{http_code}' --max-time 15 --limit-rate 20K -X POST -T "$work/slow.bin" \
        -H "Origin: $(base "$vm")" -H 'Content-Type: application/octet-stream' \
        -H "X-Zendiloos-Passphrase: $(printf x | base64 -w0)" "$(base "$vm")/api/v1$path" || true
}
cleanup() {
    set +e
    [[ $cfgdel_made == yes ]] && cleanup_cfgdel
    if [[ -s $work/$source_vm.csrf ]]; then
        say "Putting the second VM back"
        id=$(call "$source_vm" GET /accounts | jq -r '.[] | select(.name == "cfgtest") | .id')
        [[ -n $id ]] && call "$source_vm" DELETE "/accounts/$id" >/dev/null
        [[ -n $ssh_before ]] && call "$source_vm" PUT /system/ssh "$ssh_before" >/dev/null
        [[ -n $zone_before ]] && call "$source_vm" PUT /system/time "$zone_before" >/dev/null
        [[ -n $plan_before ]] && call "$source_vm" PUT /configuration/backup "$plan_before" >/dev/null
        [[ $acme_made == yes ]] && on "$source_vm" "sudo rm -rf $acme/accounts/901 $acme/certificates/901"
        if [[ $restored_source == yes ]]; then
            call "$source_vm" DELETE /network/restored >/dev/null
            call "$source_vm" DELETE /security/firewall/restored >/dev/null
        fi
    fi
    rm -rf "$work"
}
trap cleanup EXIT

say "Signing in on VM $source_vm"
sign_in "$source_vm" || fail "cannot sign in on VM $source_vm"
on "$target_vm" 'dpkg -s zendiloos >/dev/null 2>&1' \
    || fail "zendiloos is not installed on VM $target_vm: ZENDILOOS_VM=$target_vm just vm install"
curl -sk "$(base "$target_vm")/api/v1/setup" | jq -e .required >/dev/null \
    || fail "VM $target_vm is set up already: make it afresh (ZENDILOOS_VM=$target_vm just vm destroy, create, start, install)"
on "$source_vm" "command -v smbclient >/dev/null && command -v sqlite3 >/dev/null \
    || sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq smbclient sqlite3 >/dev/null"
on "$target_vm" "command -v smbclient >/dev/null && command -v sqlite3 >/dev/null \
    || sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq smbclient sqlite3 >/dev/null"

say "1. Something to carry on VM $source_vm"
ssh_before=$(call "$source_vm" GET /system/ssh | jq -c '{enabled, port, root_login, password_login}')
zone_before=$(call "$source_vm" GET /system/time | jq -c '{zone, network_time, servers}')
plan_before=$(call "$source_vm" GET /configuration/backup \
    | jq -c '{enabled, frequency, weekday, hour, minute, target, keep}')
secret="cfg test $(date +%s) Secret!"
call "$source_vm" POST /accounts "$(jq -n --arg p "$secret" '{name: "cfgtest", role: "user", password: $p}')" \
    | jq -e .id >/dev/null || fail "no test account"
uid=$(on "$source_vm" 'getent passwd cfgtest' | cut -d: -f3)
[[ $uid =~ ^[0-9]+$ ]] || fail "no Linux user for cfgtest"
call "$source_vm" PUT /system/ssh '{"enabled":true,"port":22,"root_login":"no"}' \
    | jq -e '.root_login == "no"' >/dev/null || fail "SSH's rules not set"
call "$source_vm" PUT /system/time '{"zone":"Europe/Vienna","network_time":true,"servers":[]}' \
    | jq -e '.zone == "Europe/Vienna"' >/dev/null || fail "no time zone"
source_name=$(call "$source_vm" GET /system/hostname | jq -r .name)
check "cfgtest (UID $uid), SSH without root's login, Europe/Vienna, the machine is $source_name"
# What the source has of these, if anything: its Backup plugin's key and
# its projects' files (each by its digest).
backup_key=$(call "$source_vm" GET /backup/plugin | jq -r '.public_key // empty')
project_digests() {
    on "$1" 'sudo sh -c "cd /etc/zendiloos/projects 2>/dev/null && sha256sum -- *.json 2>/dev/null"' || true
}
projects=$(project_digests "$source_vm")
check "the Backup plugin's key: ${backup_key:-none}; projects' files: $(grep -c . <<<"$projects" || true)"
# As acme.sh 3.1.1 leaves them after zendiloOS's issue through Cloudflare's
# DNS: the credentials it was given taken out as its unit ended, USER_PATH
# and CF_Zone_ID left, which zendiloOS does not need.
acme_made=yes
on "$source_vm" "sudo rm -rf $acme/accounts/901 $acme/certificates/901 \
    && sudo -u zendiloos-acme sh -es -- $acme $acme_ca $acme_cert" <<STATE || fail "no acme.sh state on VM $source_vm"
umask 077
cd "\$1"
mkdir -p "\$2" "\$3"
openssl ecparam -name prime256v1 -genkey -noout -out "\$2/account.key"
printf '%s\n' '{"key":{"kty":"EC","crv":"P-256"},"contact":["mailto:admin@example.org"],"status":"valid"}' >"\$2/account.json"
printf '%s\n' "$acme_ca_conf" >"\$2/ca.conf"
printf '%s\n' "USER_PATH='/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin'" >accounts/901/account.conf
openssl ecparam -name prime256v1 -genkey -noout -out "\$3/nas.example.org.key"
cat >"\$3/nas.example.org.conf" <<'CONF'
Le_Domain='nas.example.org'
Le_Alt='no'
Le_Webroot='dns_cf'
Le_PreHook=''
Le_PostHook=''
Le_RenewHook=''
Le_API='https://acme-v02.api.letsencrypt.org/directory'
Le_Keylength='ec-256'
Le_OrderFinalize='https://acme-v02.api.letsencrypt.org/acme/finalize/2389473/4417'
Le_LinkOrder='https://acme-v02.api.letsencrypt.org/acme/order/2389473/4417'
Le_LinkCert='https://acme-v02.api.letsencrypt.org/acme/cert/04d1c2'
Le_CertCreateTime='1764979200'
Le_CertCreateTimeStr='2025-12-06T00:00:00Z'
Le_NextRenewTimeStr='2026-02-03T00:00:00Z'
Le_NextRenewTime='1770076800'
Le_RealCertPath=''
Le_RealCACertPath=''
Le_RealKeyPath=''
Le_ReloadCmd=''
Le_RealFullChainPath=''
CF_Zone_ID=''
CONF
STATE
source_acme=$(acme_digests "$source_vm") || fail "acme.sh's state on VM $source_vm cannot be read"
check "acme.sh's account and certificate 901, as its account keeps them"

say "2. A backup downloaded"
status=$(curl -sk -o /dev/null -w '%{http_code}' -b "$work/$source_vm.jar" -H "Origin: $(base "$source_vm")" \
    -H "X-CSRF-Token: $(cat "$work/$source_vm.csrf")" -H 'Content-Type: application/json' \
    -d '{"passphrase":"short"}' "$(base "$source_vm")/api/v1/configuration/backup/download")
[[ $status == 422 ]] || fail "a short passphrase was taken ($status)"
curl -skf -b "$work/$source_vm.jar" -H "Origin: $(base "$source_vm")" -H "X-CSRF-Token: $(cat "$work/$source_vm.csrf")" \
    -H 'Content-Type: application/json' -d "$(jq -n --arg p "$passphrase" '{passphrase: $p}')" \
    -o "$work/backup.tar.zst.age" "$(base "$source_vm")/api/v1/configuration/backup/download" || fail "no backup"
grep -q 'age-encryption.org/v1' <<<"$(head -c 22 "$work/backup.tar.zst.age")" || fail "not age's format"
check "$(du -h "$work/backup.tar.zst.age" | cut -f1), age's format"

say "3. Backups on a schedule into a share, two kept"
share_name=${ZENDILOOS_BACKUP_SHARE:-$(call "$source_vm" GET /shares | jq -r '.[0].name // empty')}
[[ -n $share_name ]] || fail "VM $source_vm has no share for step 3"
share=$(call "$source_vm" GET /shares | jq -r --arg name "$share_name" '.[] | select(.name == $name) | .id')
share_volume=$(call "$source_vm" GET /shares | jq -r --arg name "$share_name" '.[] | select(.name == $name) | .volume')
plan=$(jq -n --argjson share "$share" --arg p "$passphrase" \
    '{enabled: true, frequency: "daily", hour: 3, minute: 0, keep: 2, passphrase: $p,
      target: {kind: "share", share_id: $share, folder: "zendiloOS-test/config"}}')
call "$source_vm" PUT /configuration/backup "$plan" | jq -e '.passphrase_set and .enabled' >/dev/null \
    || fail "no plan: $(call "$source_vm" PUT /configuration/backup "$plan")"
folder=/volume$share_volume/$share_name/zendiloOS-test/config
# The machine's part of the backups' names, as zendiloosd makes it.
host_part=$(printf %s "$source_name" | tr 'A-Z' 'a-z' | sed 's/[^a-z0-9-]/-/g' | cut -c1-63)
ahead=zendiloos-config-$host_part-29991231T235959Z.tar.zst.age
other=zendiloos-config-another-nas-20260101T000000Z.tar.zst.age
for run in 1 2 3; do
    job=$(call "$source_vm" POST /configuration/backup/run | jq -er .id) || fail "no run"
    wait_for "run $run" "[[ \$(call $source_vm GET /jobs/$job | jq -r .state) != running ]]" 300
    [[ $(call "$source_vm" GET "/jobs/$job" | jq -r .state) == succeeded ]] \
        || fail "run $run: $(call "$source_vm" GET "/jobs/$job" | jq -c '{error_code, error_detail}')"
    # As someone else who may write the share would: a name stamped years
    # ahead, which sorts after every real one, and another machine's backup.
    if [[ $run == 1 ]]; then
        on "$source_vm" "sudo touch $folder/$ahead $folder/$other"
    fi
    sleep 1
done
count=$(on "$source_vm" "sudo ls $folder | grep -c '^zendiloos-config-.*\\.tar\\.zst\\.age$'")
[[ $count == 4 ]] || fail "$count backups in $folder: $(on "$source_vm" "sudo ls $folder")"
on "$source_vm" "sudo test -e $folder/$ahead && sudo test -e $folder/$other" \
    || fail "files the plan did not write were removed: $(on "$source_vm" "sudo ls $folder")"
last=$(call "$source_vm" GET /configuration/backup | jq -r .last_run.file)
on "$source_vm" "sudo test -s $folder/$last" || fail "the backup just written, $last, is gone"
# As the file manager writes: the folder's owner and the group
# zendiloos-files (architecture 4.4), with the administrator's access.
owner=$(on "$source_vm" "sudo stat -c %U:%G $folder/$last")
[[ $owner == "$(on "$source_vm" "sudo stat -c %U $folder"):zendiloos-files" ]] || fail "written as $owner"
call "$source_vm" GET /configuration/backup | jq -e '.last_run.succeeded' >/dev/null || fail "the last run is not noted"
check "two written kept in $folder beside two put there by hand, written as $owner"
on "$source_vm" "sudo rm -rf /volume$share_volume/$share_name/zendiloOS-test"

say "4. Restores refused"
[[ $(restore "$source_vm" /configuration/restore "$work/backup.tar.zst.age" "not the passphrase") == 422 ]] \
    && jq -e '.code == "wrong_passphrase"' "$work/restored.json" >/dev/null || fail "a wrong passphrase: $(cat "$work/restored.json")"
head -c 4096 /dev/urandom >"$work/noise"
[[ $(restore "$source_vm" /configuration/restore "$work/noise" "$passphrase") == 422 ]] \
    && jq -e '.code == "not_a_backup"' "$work/restored.json" >/dev/null || fail "noise: $(cat "$work/restored.json")"
check "a wrong passphrase, noise"
code=$(slow_refusal "$source_vm" /configuration/restore)
[[ $code == 401 ]] || fail "a restore without a session was not refused before its body ($code): $(cat "$work/slow.json" 2>/dev/null)"
code=$(slow_refusal "$source_vm" /setup/restore)
[[ $code == 409 ]] || fail "a restore instead of a finished setup was not refused before its body ($code): $(cat "$work/slow.json" 2>/dev/null)"
check "without a session, and instead of a finished setup: refused before the body is through"

say "5. Restored on VM $target_vm instead of its first setup"
code=$(on "$target_vm" 'sudo cat /var/lib/zendiloos/setup-code 2>/dev/null || true')
status=$(restore "$target_vm" /setup/restore "$work/backup.tar.zst.age" "$passphrase" "$code")
[[ $status == 200 ]] || fail "not restored ($status): $(cat "$work/restored.json")"
check "restored: $(jq -c '{host_name, warnings, network}' "$work/restored.json")"
sleep 5
wait_for "zendiloosd on VM $target_vm" "curl -skf $(base "$target_vm")/api/v1/health" 180
curl -sk "$(base "$target_vm")/api/v1/setup" | jq -e '.required == false' >/dev/null || fail "the setup is still open"

say "6. The source's configuration on VM $target_vm"
# The backup holds the session it was downloaded in: not taken back.
status=$(curl -sk -o /dev/null -w '%{http_code}' -b "$work/$source_vm.jar" "$(base "$target_vm")/api/v1/auth/session")
[[ $status == 401 ]] || fail "a session of the backup is good on VM $target_vm ($status)"
sign_in "$target_vm" || fail "the source's administrator cannot sign in"
call "$target_vm" GET /accounts | jq -e '.[] | select(.name == "cfgtest")' >/dev/null || fail "no cfgtest"
[[ $(on "$target_vm" 'getent passwd cfgtest' | cut -d: -f3) == "$uid" ]] || fail "cfgtest has another UID"
on "$target_vm" "sudo pdbedit -L 2>/dev/null | grep -q '^cfgtest:'" || fail "cfgtest has no SMB password"
on "$target_vm" "smbclient -L //127.0.0.1 -U 'cfgtest%$secret' -m SMB3 >/dev/null 2>&1" \
    || fail "cfgtest cannot sign in over SMB with its password"
[[ $(on "$target_vm" hostname) == "$source_name" ]] || fail "the machine is $(on "$target_vm" hostname)"
call "$target_vm" GET /system/time | jq -e '.zone == "Europe/Vienna"' >/dev/null || fail "another time zone"
call "$target_vm" GET /system/ssh | jq -e '.root_login == "no" and .port == 22' >/dev/null \
    || fail "SSH's rules: $(call "$target_vm" GET /system/ssh)"
call "$target_vm" GET /logs/audit | jq -e '[.. | strings | select(test("configuration.restore"))] | length > 0' >/dev/null \
    || fail "the restore is not in the audit log"
on "$target_vm" 'sudo ls /var/lib/zendiloos/backup/ | grep -q before-restore' || fail "the database before is not kept"
check "cfgtest (UID $uid, SMB), $source_name, Europe/Vienna, SSH's rules, audited, the database before kept, no session of the backup"
if [[ -n $backup_key ]]; then
    [[ $(call "$target_vm" GET /backup/plugin | jq -r '.public_key // empty') == "$backup_key" ]] \
        || fail "the Backup plugin's key is not the source's"
    check "the Backup plugin's key is the source's"
else
    check "VM $source_vm has no key of the Backup plugin's: not looked at"
fi
if [[ -n $projects ]]; then
    [[ $(project_digests "$target_vm") == "$projects" ]] \
        || fail "the projects' files differ: $(project_digests "$target_vm")"
    check "the projects' files are the source's"
else
    check "VM $source_vm has no projects' files: not looked at"
fi
[[ $(acme_digests "$target_vm") == "$source_acme" ]] \
    || fail "acme.sh's keys are not the source's: $(acme_digests "$target_vm" 2>&1)"
[[ $(on "$target_vm" "sudo cat $acme/$acme_ca/ca.conf") == "$acme_ca_conf" ]] \
    || fail "the account's ca.conf: $(on "$target_vm" "sudo cat $acme/$acme_ca/ca.conf")"
[[ $(on "$target_vm" "sudo cat $acme/$acme_cert/nas.example.org.conf") == "Le_Keylength='ec-256'" ]] \
    || fail "the certificate's settings: $(on "$target_vm" "sudo cat $acme/$acme_cert/nas.example.org.conf")"
on "$target_vm" "sudo test ! -e $acme/accounts/901/account.conf" \
    || fail "account.conf came back, of which zendiloOS needs nothing"
# Written by a unit as acme.sh's account: its files and folders, private.
owners=$(on "$target_vm" "sudo find $acme/accounts/901 $acme/certificates/901 -printf '%u %m %y\n' | sort -u")
[[ $owners == $'zendiloos-acme 600 f\nzendiloos-acme 700 d' ]] \
    || fail "acme.sh's files are not its account's alone: $owners"
check "acme.sh's keys and what the CA answered are the source's, of its settings what zendiloOS needs, its account's alone"

say "6b. acme.sh's settings that set a hook it would run are refused"
# The source's account settings with a pre-hook, which acme.sh, sourcing
# them, would run at the next issue as its account, with the network.
on "$source_vm" "sudo -u zendiloos-acme sh -es -- $acme" <<'HOOK' || fail "no hook on VM $source_vm"
printf '%s\n' "_pre_hook='touch $1/hooked'" >>"$1/accounts/901/account.conf"
HOOK
curl -skf -b "$work/$source_vm.jar" -H "Origin: $(base "$source_vm")" -H "X-CSRF-Token: $(cat "$work/$source_vm.csrf")" \
    -H 'Content-Type: application/json' -d "$(jq -n --arg p "$passphrase" '{passphrase: $p}')" \
    -o "$work/hooked.tar.zst.age" "$(base "$source_vm")/api/v1/configuration/backup/download" || fail "no backup"
on "$source_vm" "sudo -u zendiloos-acme sed -i '/^_pre_hook=/d' $acme/accounts/901/account.conf"
# The target's certificate settings changed since: written with the rest,
# they would be what the backup says again, without this line.
on "$target_vm" "sudo -u zendiloos-acme sh -es -- $acme/$acme_cert" <<'OWN' || fail "cannot change acme.sh's settings on VM $target_vm"
printf '%s\n' '# changed on the target' >>"$1/nas.example.org.conf"
OWN
target_settings=$(on "$target_vm" "sudo cat $acme/$acme_cert/nas.example.org.conf")
[[ $target_settings == *'# changed on the target' ]] || fail "the certificate's settings did not change: $target_settings"
status=$(restore "$target_vm" /configuration/restore "$work/hooked.tar.zst.age" "$passphrase")
[[ $status == 200 ]] || fail "not restored ($status): $(cat "$work/restored.json")"
jq -e '[.warnings[] | select(test("zendiloos-acme.*_pre_hook"))] | length == 1' "$work/restored.json" >/dev/null \
    || fail "acme.sh's files with the hook were not refused: $(jq -c .warnings "$work/restored.json")"
sleep 5
wait_for "zendiloosd on VM $target_vm" "curl -skf $(base "$target_vm")/api/v1/health" 180
on "$target_vm" "sudo test ! -e $acme/accounts/901/account.conf && sudo test ! -e $acme/hooked \
    && ! sudo grep -rq _pre_hook $acme" || fail "the hook reached acme.sh's settings on VM $target_vm"
[[ $(acme_digests "$target_vm") == "$source_acme" \
    && $(on "$target_vm" "sudo cat $acme/$acme_cert/nas.example.org.conf") == "$target_settings" ]] \
    || fail "acme.sh's files on VM $target_vm changed: $(on "$target_vm" "sudo cat $acme/$acme_cert/nas.example.org.conf")"
check "refused and said so: $(jq -r '.warnings[] | select(test("_pre_hook"))' "$work/restored.json")"

say "7. A database newer than the release refused"
sign_in "$target_vm"
# As zendiloosd's user: a write-ahead log root made would be root's.
on "$target_vm" "sudo -u zendiloos sqlite3 /var/lib/zendiloos/zendiloos.db \"INSERT INTO _sqlx_migrations (version, description, installed_on, success, checksum, execution_time) VALUES (9999, 'from the future', CURRENT_TIMESTAMP, 1, x'00', 0)\"" \
    || fail "cannot mark the target's database (sqlite3 installed?)"
curl -skf -b "$work/$target_vm.jar" -H "Origin: $(base "$target_vm")" -H "X-CSRF-Token: $(cat "$work/$target_vm.csrf")" \
    -H 'Content-Type: application/json' -d "$(jq -n --arg p "$passphrase" '{passphrase: $p}')" \
    -o "$work/future.tar.zst.age" "$(base "$target_vm")/api/v1/configuration/backup/download" || fail "no backup of VM $target_vm"
on "$target_vm" "sudo -u zendiloos sqlite3 /var/lib/zendiloos/zendiloos.db 'DELETE FROM _sqlx_migrations WHERE version = 9999'"
[[ $(restore "$source_vm" /configuration/restore "$work/future.tar.zst.age" "$passphrase") == 422 ]] \
    && jq -e '.code == "backup_too_new"' "$work/restored.json" >/dev/null || fail "taken: $(cat "$work/restored.json")"
check "refused: $(jq -r .detail "$work/restored.json")"

say "8. A backup taken while a share was being deleted, restored onto a share of its name made since"
pool=$(call "$source_vm" GET /shares | jq -r --arg name "$share_name" '.[] | select(.name == $name) | .pool')
sql() { on "$source_vm" "sudo -u zendiloos sqlite3 /var/lib/zendiloos/zendiloos.db \"$1\""; }
make_share() {
    call "$source_vm" POST /shares "$(jq -n --arg pool "$pool" '{name: "cfgdel", pool: $pool, access: [], nfs: []}')" \
        | jq -er .id
}
id=$(make_share) || fail "no share cfgdel"
cfgdel_made=yes
# As a deletion that could not finish leaves it: hidden, its data still there.
sql "UPDATE shares SET deleting = 1 WHERE id = $id"
curl -skf -b "$work/$source_vm.jar" -H "Origin: $(base "$source_vm")" -H "X-CSRF-Token: $(cat "$work/$source_vm.csrf")" \
    -H 'Content-Type: application/json' -d "$(jq -n --arg p "$passphrase" '{passphrase: $p}')" \
    -o "$work/deleting.tar.zst.age" "$(base "$source_vm")/api/v1/configuration/backup/download" || fail "no backup"
sql "UPDATE shares SET deleting = 0 WHERE id = $id"
job=$(call "$source_vm" POST "/shares/$id/delete" '{"confirm":"cfgdel"}' | jq -er .id) || fail "cfgdel not deleted"
wait_for "the deletion" "[[ \$(call $source_vm GET /jobs/$job | jq -r .state) != running ]]" 120
[[ $(call "$source_vm" GET "/jobs/$job" | jq -r .state) == succeeded ]] || fail "cfgdel's deletion failed"
make_share >/dev/null || fail "cfgdel not made anew"
on "$source_vm" "echo today | sudo tee /volume$share_volume/cfgdel/today.txt >/dev/null"
status=$(restore "$source_vm" /configuration/restore "$work/deleting.tar.zst.age" "$passphrase")
[[ $status == 200 ]] || fail "not restored ($status): $(cat "$work/restored.json")"
restored_source=yes
sleep 5
wait_for "zendiloosd on VM $source_vm" "curl -skf $(base "$source_vm")/api/v1/health" 180
status=$(curl -sk -o /dev/null -w '%{http_code}' -b "$work/$source_vm.jar" "$(base "$source_vm")/api/v1/auth/session")
[[ $status == 401 ]] || fail "the session the backup holds is good again ($status)"
sign_in "$source_vm" || fail "cannot sign in on VM $source_vm after the restore"
# What the start does with shares runs in the background: give it time.
sleep 20
on "$source_vm" "sudo zfs list -H -o name $pool/cfgdel >/dev/null && sudo grep -q today /volume$share_volume/cfgdel/today.txt" \
    || fail "today's cfgdel was destroyed by the restore"
shares=$(call "$source_vm" GET /shares)
[[ $(jq -r '.[] | select(.name == "cfgdel") | .id' <<<"$shares") == "$id" ]] \
    || fail "the share being deleted is not offered again: $shares"
noted=$(sql "SELECT dataset_guid FROM shares WHERE id = $id")
today=$(on "$source_vm" "sudo zfs get -H -p -o value guid $pool/cfgdel")
[[ -n $today && $noted == "$today" ]] \
    || fail "the share offered again is noted with $noted, not today's dataset of its name ($today)"
job=$(call "$source_vm" POST "/shares/$id/delete" '{"confirm":"cfgdel"}' | jq -er .id) || fail "cfgdel not deleted again"
wait_for "the deletion" "[[ \$(call $source_vm GET /jobs/$job | jq -r .state) != running ]]" 120
[[ $(call "$source_vm" GET "/jobs/$job" | jq -r .state) == succeeded ]] || fail "cfgdel's deletion failed again"
on "$source_vm" "! sudo zfs list -H -o name $pool/cfgdel >/dev/null 2>&1" || fail "cfgdel's dataset stayed"
check "today's cfgdel kept its data, the one being deleted offered again and deleted, the backup's session not good again"
# Restored once more, now that no dataset of its name is left (as when the
# deletion the backup caught finished after it): offered again, and its
# deletion removes what there is, not failing on what is not.
status=$(restore "$source_vm" /configuration/restore "$work/deleting.tar.zst.age" "$passphrase")
[[ $status == 200 ]] || fail "not restored again ($status): $(cat "$work/restored.json")"
sleep 5
wait_for "zendiloosd on VM $source_vm" "curl -skf $(base "$source_vm")/api/v1/health" 180
sign_in "$source_vm" || fail "cannot sign in on VM $source_vm after the second restore"
sleep 20
[[ $(call "$source_vm" GET /shares | jq -r '.[] | select(.name == "cfgdel") | .id') == "$id" ]] \
    || fail "the share being deleted is not offered again without its dataset: $(call "$source_vm" GET /shares)"
job=$(call "$source_vm" POST "/shares/$id/delete" '{"confirm":"cfgdel"}' | jq -er .id) \
    || fail "cfgdel without a dataset not deleted: $(call "$source_vm" POST "/shares/$id/delete" '{"confirm":"cfgdel"}')"
wait_for "the deletion" "[[ \$(call $source_vm GET /jobs/$job | jq -r .state) != running ]]" 120
[[ $(call "$source_vm" GET "/jobs/$job" | jq -r .state) == succeeded ]] \
    || fail "cfgdel without a dataset: $(call "$source_vm" GET "/jobs/$job" | jq -c '{error_code, error_detail}')"
call "$source_vm" GET /shares | jq -e 'all(.[]; .name != "cfgdel")' >/dev/null || fail "cfgdel is still offered"
[[ -z $(sql "SELECT id FROM shares WHERE name = 'cfgdel'") ]] || fail "cfgdel's record stayed"
cfgdel_made=
check "restored again with no dataset of its name, cfgdel offered again and deleted"

say "Passed: download, schedule with retention, refusals, a restore onto a fresh machine with its accounts, SMB passwords, settings and acme.sh's state (none of its hooks), a restore that finishes nothing the backup had under way"
