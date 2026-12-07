#!/usr/bin/env bash
# Sandboxes' plugin end to end in a test VM (nested KVM), through the HTTPS
# API, with zfs, systemctl and debugfs inside the VM to look:
#
#   1. the plugin's hardware check sees KVM and vsock on amd64; its packages
#      are installed through the API as a job (apt in a unit of its own):
#      libvirt with its QEMU driver, QEMU for x86 with qboot, virtiofsd,
#      mmdebstrap, never libvirt's network, its filters or dnsmasq; QEMU's
#      folder of libvirt's 0751 for good (a statoverride), systemd's SSH
#      generator masked and noted for the purge, the relay's unit enabled
#      where the package brings it; the page sees every step of the host's
#   2. the storage goes on a pool in a job: zendiloos.sandboxes with setuid,
#      devices and exec off, mounted at /volume<N>/@sandboxes without exec,
#      libvirt running but never bound to it (no drop-in); another pool is
#      refused, and a second pool that carries the dataset (made by hand
#      here, as another installation would have) gets no mount unit when
#      its volume is mounted, the page names it as not in use
#   3. a base image is built in a job (mmdebstrap from Debian's mirrors, in
#      a unit of its own) with its log: the sparse zvol base-1 (volmode=dev,
#      ext4 labelled zendiloos-root) with @ready, kernel and initramfs beside
#      it, the build's tree and unit gone; inside the image (read with
#      debugfs, never mounted): the account agent (1000) with sudo and
#      docker, the umask 0007, the guest tools' unit enabled and its disk in
#      fstab by label, Docker on demand (docker.socket, not docker.service),
#      docker-cli, a small initramfs (MODULES=list), Debian's sources
#   4. the base is not removed while a zvol is a clone of it (a sandbox's
#      system disk, stood in for by the test), and goes with its kernel once
#      none is; the storage is not taken off its pool while the base is
#      there
#   5. a build cut off leaves nothing: by the agent's restart (an update)
#      while the build's unit runs, cleared by the request; by the agent
#      killed (as by a power loss), cleared when the agent starts again
#   6. the storage comes off its pool once empty (dataset, mount and unit
#      gone), and is set up again
#
# Needs the VM running with the package installed and set up, a pool
# zendiloOS made (ZENDILOOS_SANDBOXES_POOL picks it, else the first), the
# network for apt and Debian's mirrors; account and password as for
# vm-storage-test.sh. Runs in the second VM by default: it installs
# packages there. The plugin stays installed and its storage set up; the
# test's base images, clone and second pool's dataset go, also when it
# fails.
set -euo pipefail

export ZENDILOOS_VM=${ZENDILOOS_VM:-2}
root=$(cd "$(dirname "$0")/.." && pwd)
base="https://127.0.0.1:${ZENDILOOS_HTTPS_PORT:-$((8442 + ZENDILOOS_VM))}"
api="$base/api/v1"
user=${ZENDILOOS_USER:-admin}
password=${ZENDILOOS_PASSWORD:-correct horse battery}
work=$(mktemp -d)

say() { printf '\033[1m%s\033[0m\n' "$*"; }
note() { printf '   %s\n' "$*"; }
fail() { printf '\033[31mFAILED: %s\033[0m\n' "$*" >&2; exit 1; }
vm() { "$root/scripts/vm.sh" ssh "$@"; }

call() {
    local method=$1 path=$2 body=${3:-}
    local args=(-sk -b "$work/admin.jar" -c "$work/admin.jar" -X "$method" -H "Origin: $base"
                -H "X-CSRF-Token: $(cat "$work/admin.csrf" 2>/dev/null)")
    [[ -n $body ]] && args+=(-H 'Content-Type: application/json' -d "$body")
    curl "${args[@]}" "$api$path"
}

status() {
    local method=$1 path=$2 body=${3:-}
    local args=(-sk -o "$work/last" -w '%{http_code}' -b "$work/admin.jar" -X "$method" -H "Origin: $base"
                -H "X-CSRF-Token: $(cat "$work/admin.csrf")")
    [[ -n $body ]] && args+=(-H 'Content-Type: application/json' -d "$body")
    curl "${args[@]}" "$api$path"
}

wait_for() {
    local what=$1 check=$2 seconds=${3:-120}
    for _ in $(seq 1 "$seconds"); do
        if eval "$check" >/dev/null 2>&1; then return 0; fi
        sleep 1
    done
    fail "timed out waiting for $what"
}

# The state of job $1 once it ended: "succeeded …" or "failed <code> <detail>".
job_end() {
    local id=$1 seconds=${2:-600}
    [[ $id =~ ^[0-9]+$ ]] || fail "no job: $id"
    wait_for "job $id" "[[ \$(call GET /jobs/$id | jq -r .state) != running ]]" "$seconds"
    call GET "/jobs/$id" | jq -r '.state + " " + (.error_code // "") + " " + (.error_detail // "")'
}

# Fails unless job $1 succeeded; its output is shown when it did not.
job_succeeded() {
    local id=$1 seconds=${2:-600} state
    state=$(job_end "$id" "$seconds")
    if [[ $state != succeeded* ]]; then
        call GET "/jobs/$id" | jq -r '.output[]?' | tail -n 40 >&2 || true
        fail "job $id: $state"
    fi
}

plugin() { call GET /sandboxes/plugin; }

# A file of the base image's ext4, read with debugfs from the zvol's device
# without mounting it; empty if it is not there.
in_image() { vm "sudo debugfs -R 'cat $1' $device 2>/dev/null" || true; }
# What debugfs says of a path of the image: its type among it.
stat_in_image() { vm "sudo debugfs -R 'stat $1' $device 2>&1" || true; }

clone=""
dataset=""
second=""
clean() {
    [[ -n $clone ]] && vm "sudo zfs destroy $clone 2>/dev/null; true" >/dev/null 2>&1
    [[ -n $second ]] && vm "sudo zfs destroy $second 2>/dev/null; true" >/dev/null 2>&1
    [[ -z $dataset ]] && return 0
    local number
    for number in $(plugin | jq -r '.bases[]? | select(.state == "ready") | .number'); do
        status POST "/sandboxes/bases/$number/delete" >/dev/null || true
    done
    return 0
}

cleanup() {
    set +e
    [[ -s $work/admin.csrf ]] && clean
    rm -rf "$work"
}
trap cleanup EXIT

say "Signing in as $user"
curl -sk -c "$work/admin.jar" -H "Origin: $base" -H 'Content-Type: application/json' \
    -d "$(jq -n --arg name "$user" --arg password "$password" '{name: $name, password: $password}')" \
    "$api/auth/login" | jq -er .csrf_token >"$work/admin.csrf" || fail "cannot sign in"

say "1. The hardware check; the packages installed as a job"
facts=$(plugin)
[[ $(jq -r .hardware.kvm <<<"$facts") == true ]] || fail "no KVM: $(jq -c .hardware <<<"$facts")"
[[ $(jq -r .hardware.architecture <<<"$facts") == amd64 ]] || fail "not amd64: $(jq -c .hardware <<<"$facts")"
[[ $(jq -r .hardware.architecture_supported <<<"$facts") == true ]] || fail "amd64 not offered"
note "vsock: $(jq -r .hardware.vsock <<<"$facts"), memory low: $(jq -r .hardware.memory_low <<<"$facts")"
[[ $(jq -r .hardware.vsock <<<"$facts") == true ]] || fail "no /dev/vhost-vsock in the VM"
if [[ $(jq -r .installed <<<"$facts") != true ]]; then
    [[ $(jq -r '.missing_packages | index("mmdebstrap") != null' <<<"$facts") == true ]] \
        || fail "mmdebstrap is not named missing: $(jq -c .missing_packages <<<"$facts")"
    job=$(call POST /sandboxes/plugin/install | jq -r .id)
    job_succeeded "$job" 1800
else
    note "installed already"
fi
facts=$(plugin)
[[ $(jq -r .installed <<<"$facts") == true ]] || fail "still missing: $(jq -c .missing_packages <<<"$facts")"
code=$(status POST /sandboxes/plugin/install)
[[ $code == 409 && $(jq -r .code "$work/last") == sandboxes_installed ]] || fail "installed twice: $code $(cat "$work/last")"
for package in libvirt-daemon libvirt-daemon-driver-qemu libvirt-clients qemu-system-x86 qemu-system-data \
    virtiofsd mmdebstrap e2fsprogs; do
    state=$(vm "dpkg-query -W -f='\${Status}' $package" || true)
    [[ $state == *'install ok installed' ]] || fail "$package is not installed: $state"
done
for unwanted in libvirt-daemon-system libvirt-daemon-config-network libvirt-daemon-config-nwfilter dnsmasq-base; do
    state=$(vm "dpkg-query -W -f='\${Status}' $unwanted 2>/dev/null" || true)
    [[ $state != *'install ok installed' ]] || fail "$unwanted came along"
done
mode=$(vm 'stat -c %a /var/lib/libvirt/qemu')
[[ $mode == 751 ]] || fail "/var/lib/libvirt/qemu is $mode, not 751"
override=$(vm 'sudo dpkg-statoverride --list /var/lib/libvirt/qemu' || true)
[[ $override == *' 0751 /var/lib/libvirt/qemu' || $override == *' 751 /var/lib/libvirt/qemu' ]] \
    || fail "no statoverride keeps the mode: $override"
generator=$(vm 'readlink /etc/systemd/system-generators/systemd-ssh-generator' || true)
[[ $generator == /dev/null ]] || fail "the SSH generator is not masked: $generator"
masked=$(vm 'cat /etc/zendiloos/masked-generators 2>/dev/null' || true)
grep -qx /etc/systemd/system-generators/systemd-ssh-generator <<<"$masked" \
    || fail "the mask is not noted for the purge: $masked"
if [[ $(vm 'test -e /usr/lib/systemd/system/zendiloos-sandbox-relay.service && echo yes || echo no') == yes ]]; then
    enabled=$(vm 'systemctl is-enabled zendiloos-sandbox-relay.service' || true)
    [[ $enabled == enabled ]] || fail "the relay's unit is $enabled"
    [[ $(jq -r .relay <<<"$facts") == true ]] || fail "the plugin does not see the relay"
    [[ $(jq -r .relay_enabled <<<"$facts") == true ]] || fail "the plugin does not see the relay enabled"
    note "the relay's unit is enabled"
else
    [[ $(jq -r .relay <<<"$facts") == false ]] || fail "the plugin sees a relay the package does not bring"
    note "this package brings no relay yet"
fi
[[ $(jq -r .host_prepared <<<"$facts") == true ]] || fail "the page misses a step of the host's: $(jq -c . <<<"$facts")"

say "2. The storage on a pool, as a job"
pool=${ZENDILOOS_SANDBOXES_POOL:-$(jq -r '.storage.pool // .pools[0].pool // empty' <<<"$facts")}
[[ -n $pool ]] || fail "no pool for the sandboxes' storage"
volume=$(jq -r --arg p "$pool" '.pools[] | select(.pool == $p) | .volume' <<<"$facts")
[[ $volume =~ ^[0-9]+$ ]] || fail "no volume of $pool"
dataset=$pool/zendiloos.sandboxes
job=$(call POST /sandboxes/plugin/storage "$(jq -nc --arg p "$pool" '{pool: $p}')" | jq -r .id)
job_succeeded "$job" 300
[[ $(plugin | jq -c .storage) == "$(jq -nc --arg p "$pool" --argjson v "$volume" '{pool: $p, volume: $v}')" ]] \
    || fail "the storage is $(plugin | jq -c .storage)"
properties=$(vm "sudo zfs get -H -o value setuid,devices,exec $dataset" | tr '\n' ' ')
[[ $properties == 'off off off ' ]] || fail "setuid, devices, exec of $dataset: $properties"
mounted=$(vm "findmnt -n -o FSTYPE,OPTIONS /volume$volume/@sandboxes" || true)
[[ $mounted == zfs* && $mounted == *noexec* && $mounted == *nosuid* ]] || fail "/volume$volume/@sandboxes: $mounted"
# libvirt is never bound to the storage: without its pool, libvirt and
# every VM would not start.
if vm 'test -e /etc/systemd/system/libvirtd.service.d/zendiloos-sandboxes.conf'; then
    fail "libvirt waits for the sandboxes' storage"
fi
[[ $(vm 'systemctl is-enabled libvirtd.service' || true) == enabled ]] || fail "libvirtd is not enabled"
[[ $(vm 'systemctl is-active libvirtd.service' || true) == active ]] || fail "libvirtd is not running"
other=$(plugin | jq -r --arg p "$pool" '[.pools[] | select(.pool != $p)][0].pool // empty')
if [[ -n $other ]]; then
    code=$(status POST /sandboxes/plugin/storage "$(jq -nc --arg p "$other" '{pool: $p}')")
    [[ $code == 409 && $(jq -r .code "$work/last") == sandboxes_storage_elsewhere ]] \
        || fail "a second pool: $code $(cat "$work/last")"
    # The second pool carries the dataset, as one of another installation's
    # would; mounting its volume again (as zendiloosd does at every start)
    # leaves it unmounted, and the storage as it is.
    other_volume=$(plugin | jq -r --arg p "$other" '.pools[] | select(.pool == $p) | .volume')
    if ! vm "sudo zfs list -H $other/zendiloos.sandboxes" >/dev/null 2>&1; then
        second=$other/zendiloos.sandboxes
        vm "sudo zfs create -o mountpoint=legacy -o setuid=off -o devices=off -o exec=off $second"
        answer=$(vm "sudo -u zendiloos python3 -c '
import json, socket, sys
s = socket.socket(socket.AF_UNIX)
s.connect(\"/run/zendiloos/agent.sock\")
request = {\"op\": \"mount_volume\", \"pool\": sys.argv[1], \"volume\": int(sys.argv[2]), \"shares\": []}
s.sendall((json.dumps({\"version\": 1, \"request\": request}) + \"\\n\").encode())
print(s.makefile().readline().strip())
' $other $other_volume")
        [[ $answer == *volume_mounted* ]] || fail "the second pool's volume was not mounted: $answer"
        if vm "test -e '/etc/systemd/system/volume$other_volume-\\x40sandboxes.mount'"; then
            fail "the second pool's dataset got a mount unit"
        fi
        [[ -z $(vm "findmnt -n /volume$other_volume/@sandboxes" || true) ]] || fail "the second pool's dataset is mounted"
        facts=$(plugin)
        [[ $(jq -c .unused_storage <<<"$facts") == "$(jq -nc --arg p "$other" '[$p]')" ]] \
            || fail "the page does not name the second pool: $(jq -c .unused_storage <<<"$facts")"
        [[ $(jq -r .storage.pool <<<"$facts") == "$pool" ]] || fail "the storage moved: $(jq -c .storage <<<"$facts")"
        job=$(call POST /sandboxes/plugin/storage "$(jq -nc --arg p "$pool" '{pool: $p}')" | jq -r .id)
        job_succeeded "$job" 300
        note "$other carries the dataset too: not mounted, named on the page; the base is built beside it"
    fi
fi

say "3. A base image built as a job, with its log"
clean
started=$SECONDS
job=$(call POST /sandboxes/bases | jq -r .id)
[[ $(call GET "/jobs/$job" | jq -r .kind) == sandboxes.image ]] || fail "not the build's job"
code=$(status POST /sandboxes/bases)
[[ $code == 409 && $(jq -r .code "$work/last") == sandbox_base_building ]] || fail "two builds at once: $code"
job_succeeded "$job" 3600
note "built in $((SECONDS - started)) s"
output=$(call GET "/jobs/$job" | jq -r '.output[]')
grep -q '^I: ' <<<"$output" || fail "no lines of mmdebstrap in the job's log: $(tail -n 5 <<<"$output")"
number=$(plugin | jq -r '[.bases[] | select(.state == "ready" and .newest)][0].number')
[[ $number =~ ^[0-9]+$ ]] || fail "no ready base: $(plugin | jq -c .bases)"
[[ $(plugin | jq -r .ready) == true ]] || fail "the plugin is not ready"
note "base-$number: Debian $(plugin | jq -r --argjson n "$number" '.bases[] | select(.number == $n) | .debian'), kernel $(plugin | jq -r --argjson n "$number" '.bases[] | select(.number == $n) | .kernel')"
zvol=$dataset/base-$number
listed=$(vm "sudo zfs get -H -o value volmode,compression,refreservation $zvol" | tr '\n' ' ')
[[ $listed == 'dev lz4 none ' ]] || fail "$zvol: volmode, compression, refreservation: $listed"
snapshots=$(vm "sudo zfs list -H -o name -t snapshot $zvol")
grep -qx "$zvol@ready" <<<"$snapshots" || fail "no @ready: $snapshots"
for file in vmlinuz initrd.img; do
    vm "test -s /volume$volume/@sandboxes/base-$number/$file" || fail "no $file beside the base"
done
initrd=$(vm "stat -c %s /volume$volume/@sandboxes/base-$number/initrd.img")
(( initrd < 20 * 1024 * 1024 )) || fail "the initramfs has $initrd bytes: not the small one"
if vm "sudo zfs list -H $dataset/build" >/dev/null 2>&1; then fail "the build's tree is left"; fi
if vm 'test -d '"/volume$volume/@sandboxes/build"; then fail "the build's folder is left"; fi
units=$(vm 'systemctl list-units --all --no-legend zendiloos-sandbox-base.service' || true)
[[ -z $units ]] || fail "the build's unit is left: $units"
device=/dev/zvol/$zvol
label=$(vm "sudo blkid -o value -s LABEL $device" || true)
[[ $label == zendiloos-root ]] || fail "the image's label: $label"
passwd=$(in_image /etc/passwd)
grep -q '^agent:x:1000:1000:' <<<"$passwd" || fail "no account agent: $(grep agent <<<"$passwd" || true)"
group=$(in_image /etc/group)
grep -q '^sudo:.*agent' <<<"$group" || fail "agent is not in sudo"
grep -q '^docker:.*agent' <<<"$group" || fail "agent is not in docker"
grep -qx 'agent ALL=(ALL) NOPASSWD:ALL' <<<"$(in_image /etc/sudoers.d/zendiloos)" || fail "no sudo for agent"
grep -q '^UMASK[[:space:]]*007$' <<<"$(in_image /etc/login.defs)" || fail "login.defs keeps another umask"
grep -qx 'umask 0007' <<<"$(in_image /etc/profile.d/zendiloos-umask.sh)" || fail "no umask 0007 in the profile"
fstab=$(in_image /etc/fstab)
grep -q '^LABEL=zendiloos-root  /  ext4  rw,errors=remount-ro,x-systemd.growfs' <<<"$fstab" || fail "fstab's /: $fstab"
grep -q '^LABEL=zendiloos-tools  /opt/zendiloos-guest  ext4  ro' <<<"$fstab" || fail "fstab's tools: $fstab"
for command in config network terminal; do
    unit=$(in_image "/etc/systemd/system/zendiloos-sandbox-$command.service")
    grep -qx "ExecStart=/opt/zendiloos-guest/zendiloos-sandbox-guest $command" <<<"$unit" \
        || fail "the guest tools' $command unit: $unit"
    [[ $(stat_in_image "/etc/systemd/system/multi-user.target.wants/zendiloos-sandbox-$command.service") == *'Type: symlink'* ]] \
        || fail "the guest tools' $command unit is not enabled"
done
grep -q 'After=zendiloos-sandbox-network.service' <<<"$(in_image /etc/systemd/system/docker.service.d/zendiloos.conf)" \
    || fail "Docker does not wait for the guest's network"
[[ $(stat_in_image /etc/systemd/system/sockets.target.wants/docker.socket) == *'Type: symlink'* ]] \
    || fail "docker.socket is not enabled"
[[ $(stat_in_image /etc/systemd/system/multi-user.target.wants/docker.service) != *'Type: symlink'* ]] \
    || fail "docker.service starts at every boot"
[[ $(stat_in_image /usr/bin/docker) == *'Type: regular'* ]] || fail "no docker command (docker-cli)"
grep -q '^MODULES=list' <<<"$(in_image /etc/initramfs-tools/initramfs.conf)" || fail "the initramfs is not MODULES=list"
sources=$(in_image /etc/apt/sources.list)
grep -q '^deb .*/debian-security trixie-security main' <<<"$sources" || fail "no security archive: $sources"
[[ -z $(in_image /etc/machine-id) ]] || fail "the image has a machine id"

say "4. The base goes only once no disk is cloned from it, and the storage once no base is there"
code=$(status POST /sandboxes/plugin/storage/delete)
[[ $code == 409 && $(jq -r .code "$work/last") == sandboxes_storage_in_use ]] \
    || fail "the storage was taken off with base-$number on it: $code $(cat "$work/last")"
vm "sudo zfs list -H $zvol" >/dev/null || fail "the base went with the storage"
clone=$dataset/ztest-system
vm "sudo zfs clone $zvol@ready $clone"
code=$(status POST "/sandboxes/bases/$number/delete")
[[ $code == 409 && $(jq -r .code "$work/last") == refused ]] || fail "removed while cloned: $code $(cat "$work/last")"
vm "sudo zfs list -H $zvol" >/dev/null || fail "the base went"
vm "sudo zfs destroy $clone"
clone=""
code=$(status POST "/sandboxes/bases/$number/delete")
[[ $code == 204 ]] || fail "not removed: $code $(cat "$work/last")"
if vm "sudo zfs list -H $zvol" >/dev/null 2>&1; then fail "$zvol is left"; fi
if vm "test -e /volume$volume/@sandboxes/base-$number"; then fail "its kernel is left"; fi
[[ $(plugin | jq -c .bases) == '[]' ]] || fail "still listed: $(plugin | jq -c .bases)"

# Nothing of a build is left: no zvol below the dataset, no tree, no
# folders but the storage's own.
nothing_left() {
    local zvols folders
    zvols=$(vm "sudo zfs list -H -o name -t volume -r $dataset" || true)
    [[ -z $zvols ]] || fail "$1: zvols are left: $zvols"
    if vm "sudo zfs list -H $dataset/build" >/dev/null 2>&1; then fail "$1: the build's tree is left"; fi
    folders=$(vm "sudo ls -A /volume$volume/@sandboxes" || true)
    [[ -z $folders ]] || fail "$1: folders are left: $folders"
    [[ $(vm 'systemctl is-active zendiloos-sandbox-base.service' || true) != active ]] \
        || fail "$1: the build's unit runs on"
}

# Starts a build and waits until mmdebstrap runs in its unit; the job's id.
build_under_way() {
    local job
    job=$(call POST /sandboxes/bases | jq -r .id)
    [[ $job =~ ^[0-9]+$ ]] || fail "no build: $job"
    wait_for "the build's unit" "[[ \$(vm 'systemctl is-active zendiloos-sandbox-base.service') == active ]]" 300
    wait_for "mmdebstrap" "vm 'pgrep -x mmdebstrap'" 300
    sleep 10
    echo "$job"
}

say "5. A build cut off leaves nothing"
job=$(build_under_way)
note "the agent restarts during the build, as an update restarts it"
vm 'sudo systemctl restart zendiloos-agent.service'
state=$(job_end "$job" 600)
[[ $state == failed* ]] || fail "the cut-off build: $state"
nothing_left "after the agent's restart"
[[ $(plugin | jq -c .bases) == '[]' ]] || fail "a cut-off build is listed: $(plugin | jq -c .bases)"
job=$(build_under_way)
note "the agent is killed during the build, as by a power loss"
vm 'sudo systemctl kill -s KILL zendiloos-agent.service'
state=$(job_end "$job" 600)
[[ $state == failed* ]] || fail "the killed build: $state"
# The socket starts the agent again at the next request; it clears what the
# build left in the background.
plugin >/dev/null
wait_for "what the killed build left to go" \
    "[[ -z \$(vm 'sudo zfs list -H -o name -t volume -r $dataset') ]] && ! vm 'sudo zfs list -H $dataset/build'" 300
wait_for "the build's folders to go" "[[ -z \$(vm 'sudo ls -A /volume$volume/@sandboxes') ]]" 120
nothing_left "after the agent was killed"

say "6. The storage comes off its pool once empty, and goes on again"
code=$(status POST /sandboxes/plugin/storage/delete)
[[ $code == 204 ]] || fail "the storage was not taken off: $code $(cat "$work/last")"
if vm "sudo zfs list -H $dataset" >/dev/null 2>&1; then fail "$dataset is left"; fi
if vm "test -e '/etc/systemd/system/volume$volume-\\x40sandboxes.mount'"; then fail "its mount unit is left"; fi
[[ -z $(vm "findmnt -n /volume$volume/@sandboxes" || true) ]] || fail "it is still mounted"
[[ $(plugin | jq -c .storage) == null ]] || fail "the page still shows the storage: $(plugin | jq -c .storage)"
job=$(call POST /sandboxes/plugin/storage "$(jq -nc --arg p "$pool" '{pool: $p}')" | jq -r .id)
job_succeeded "$job" 300
[[ $(plugin | jq -r .storage.pool) == "$pool" ]] || fail "the storage did not come back"

say "Sandboxes: all checks passed"
