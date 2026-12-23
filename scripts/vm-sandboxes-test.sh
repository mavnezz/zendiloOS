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
#   4. a sandbox on a folder of a share, made from the base in a job: its
#      QEMU account in kvm, its zvols (a clone of base and a home disk), its
#      kernel, its domain; started, its guest ready, its serial log read;
#      its run directory root's (0700, passed through by its QEMU's group
#      and zendiloos-files alone), which the sandbox's account cannot add to,
#      rename in or remove from, its terminal's socket root's alone, QEMU as
#      its account and group, virtiofsd as its account with the pools'
#      folders hidden; through its terminal (the API's WebSocket, as the browser
#      opens it): a file written in /workspace as agent appears in the
#      share as the sandbox's account and zendiloos-files with 0660; a
#      public host is reached, the NAS's address and one of the LAN's are
#      refused; neither the sandbox's own account nor a second sandbox's
#      nor libvirt-qemu connects to its terminal's socket, and only its own
#      to its folder's; given an invalid Anthropic key while it runs, a
#      request through the gateway with no credential of the guest's gets
#      Anthropic's 401 for an invalid x-api-key (the stored key put in by
#      the relay), also after the relay started again; the relay refuses
#      the NAS's address and a LAN address asked for straight over vsock;
#      the connection log shows deb.debian.org, the gateway's request and
#      the refusals; the key is in no file of the guest, no answer of the
#      API and no line of the journal, and stays while the sandbox uses it;
#      Claude Code installed from its publisher on the first start onto the
#      home disk, its version said as agent; the base is not removed while the sandbox uses it; stopped,
#      its run directory, pin and units gone; reset, its home disk kept and
#      its system disk new; removed, nothing of it left (account, zvols,
#      kernel, run directory, units, domain)
#   4b. checkpoints: one taken at the start (a snapshot of the folder's share
#      naming the sandbox, in the share's list too, in the log as the
#      administrator's), one by hand while it runs; a file the guest changed
#      and one it added show in Changes; an undo is refused while it runs,
#      then brings the folder back once it is stopped (a checkpoint taken
#      first), the share's other folder and its snapshots untouched, never a
#      `zfs rollback`, no mount of the snapshot left in the host's namespace,
#      its unit gone, the checkpoint undone to destroyed afterwards; fewer
#      kept removes only the sandbox's own, never the share's own snapshot
#      nor another's
#   4c. through the relay: git over SSH reaches a public host (its refusal
#      of our key proves the connection) and Docker pulls a small image;
#      started with the NAS: the NAS restarted (ZENDILOOS_SANDBOXES_REBOOT=1,
#      as in CI; else the agent restarted for a new boot, as it is) and the
#      sandbox running again, a checkpoint taken at that start (in the log as
#      the system's)
#   4d. a configuration restored onto a NAS installed afresh, as far as one
#      machine shows it: its domain, QEMU account and kept files gone,
#      zendiloosd's start defines it again; its home disk gone, it says so
#      and cannot start, and is defined again once the disk is back
#   5. the base is not removed while a zvol is a clone of it (a sandbox's
#      system disk, stood in for by the test), and goes with its kernel once
#      none is; the storage is not taken off its pool while the base is
#      there
#   6. a build cut off leaves nothing: by the agent's restart (an update)
#      while the build's unit runs, cleared by the request; by the agent
#      killed (as by a power loss), cleared when the agent starts again
#   7. the storage comes off its pool once empty (dataset, mount and unit
#      gone), and is set up again
#
# Needs the VM running with the package installed and set up, a pool
# zendiloOS made (ZENDILOOS_SANDBOXES_POOL picks it, else the first), the
# network for apt and Debian's mirrors, memory for a sandbox of 2 GiB beside
# the NAS's reserve (scripts/vm-ci.sh starts the VM with 8 GiB), node for the
# terminal's WebSocket; account and password as for vm-storage-test.sh.
# Runs in the second VM by default: it installs packages there. The plugin
# stays installed and its storage set up; the test's sandboxes, share, base
# images, clone and second pool's dataset go, also when it fails.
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

urlencode() { jq -rn --arg v "$1" '$v | @uri'; }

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
sandboxes=()
share_id=""
clean() {
    local id name
    for id in "${sandboxes[@]}"; do
        name=$(call GET "/sandboxes/$id" | jq -r '.name // empty')
        [[ -n $name ]] || continue
        job=$(call POST "/sandboxes/$id/delete" "$(jq -nc --arg n "$name" '{confirm: $n}')" | jq -r '.id // empty')
        [[ $job =~ ^[0-9]+$ ]] && job_end "$job" 300 >/dev/null
    done
    sandboxes=()
    local key
    for key in $(call GET /sandboxes/keys | jq -r '.[]? | select(.name | startswith("zdl-test")) | .id'); do
        status POST "/sandboxes/keys/$key/delete" >/dev/null || true
    done
    if [[ -n $share_id ]]; then
        job=$(call POST "/shares/$share_id/delete" '{"confirm":"zsandbox"}' | jq -r '.id // empty')
        [[ $job =~ ^[0-9]+$ ]] && job_end "$job" 300 >/dev/null
        share_id=""
    fi
    [[ -n $clone ]] && vm "sudo zfs destroy $clone 2>/dev/null; true" >/dev/null 2>&1
    [[ -n $second ]] && vm "sudo zfs destroy $second 2>/dev/null; true" >/dev/null 2>&1
    [[ -z $dataset ]] && return 0
    local number
    for number in $(plugin | jq -r '.bases[]? | select(.state == "ready") | .number'); do
        status POST "/sandboxes/bases/$number/delete" >/dev/null || true
    done
    return 0
}

# A device in the LAN as the NAS sees one (an address in a network of its
# own: a veth into a namespace) serving HTTP, and the NAS itself serving
# on a port beside its services.
lan_up() {
    vm "set -e
        sudo ip netns add zdl-lan
        sudo ip link add zdl-lan0 type veth peer name zdl-lan1
        sudo ip link set zdl-lan1 netns zdl-lan
        sudo ip address add 192.168.77.1/24 dev zdl-lan0
        sudo ip link set zdl-lan0 up
        sudo ip netns exec zdl-lan ip address add 192.168.77.2/24 dev zdl-lan1
        sudo ip netns exec zdl-lan ip link set zdl-lan1 up
        sudo ip netns exec zdl-lan ip link set lo up
        mkdir -p /tmp/zdl-lan && echo zdl-lan-device > /tmp/zdl-lan/index.html
        sudo systemd-run --quiet --unit zdl-lan-http --collect \
            ip netns exec zdl-lan python3 -m http.server 8080 --bind 192.168.77.2 --directory /tmp/zdl-lan
        sudo systemd-run --quiet --unit zdl-nas-http --collect \
            python3 -m http.server 18080 --bind 0.0.0.0 --directory /tmp/zdl-lan"
}
lan_down() {
    vm "sudo systemctl stop zdl-lan-http zdl-nas-http; sudo ip link delete zdl-lan0; sudo ip netns delete zdl-lan
        rm -rf /tmp/zdl-lan; true" >/dev/null 2>&1
}

cleanup() {
    set +e
    lan_down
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

say "4. A sandbox on a folder of a share: made, started, reached, stopped, reset and removed"
me=$(call GET /auth/session | jq -er .account.id)
share_id=$(call POST /shares "$(jq -nc --arg p "$pool" --argjson me "$me" \
    '{name: "zsandbox", pool: $p, access: [{kind: "account", id: $me, access: "read_write"}]}')" | jq -r '.id // empty')
[[ $share_id =~ ^[0-9]+$ ]] || fail "no share for the sandbox"
share_root=/volume$volume/zsandbox
vm "sudo install -d -m 2770 -o root -g zendiloos-files $share_root/website $share_root/other"
vm "echo then | sudo tee $share_root/website/index.html >/dev/null; echo mine | sudo tee $share_root/other/notes.txt >/dev/null
    sudo chown $user:zendiloos-files $share_root/website/index.html $share_root/other/notes.txt
    sudo chmod 0660 $share_root/website/index.html $share_root/other/notes.txt"
body=$(jq -nc --argjson s "$share_id" '{name: "ztest", agent: "claude-code",
    folder: {share_id: $s, path: "website", read_only: false},
    resources: {vcpus: 2, memory_mib: 2048, system_gib: 8, home_gib: 4}}')
created=$(call POST /sandboxes "$body")
id=$(jq -r '.sandbox.id // empty' <<<"$created")
[[ $id =~ ^[0-9a-f]{12}$ ]] || fail "no sandbox: $created"
sandboxes+=("$id")
job_succeeded "$(jq -r .job.id <<<"$created")" 600
account=zdl-sbx-$id
passwd_line=$(vm "getent passwd $account" || true)
[[ -n $passwd_line ]] || fail "no QEMU account $account"
groups=$(vm "id -nG $account")
[[ " $groups " == *' kvm '* && " $groups " == *" $account "* ]] || fail "$account is in: $groups"
origin=$(vm "sudo zfs get -H -o value origin $dataset/$id-system")
[[ $origin == "$dataset/base-$number@ready" ]] || fail "the system disk's origin: $origin"
vm "sudo zfs list -H $dataset/$id-home" >/dev/null || fail "no home disk"
[[ $(vm "sudo blkid -o value -s LABEL /dev/zvol/$dataset/$id-home" || true) == zendiloos-home ]] \
    || fail "the home disk is no ext4 labelled zendiloos-home"
vm "test -s /volume$volume/@sandboxes/$id/vmlinuz && test -s /volume$volume/@sandboxes/$id/initrd.img" \
    || fail "no kernel of its own"
domains=$(vm 'sudo virsh --connect qemu:///system list --all --name')
grep -qx "zendiloos-sandbox-$id" <<<"$domains" || fail "no domain: $domains"
code=$(status POST "/sandboxes/bases/$number/delete")
[[ $code == 409 && $(jq -r .code "$work/last") == sandbox_base_in_use ]] \
    || fail "the base was removed under a sandbox: $code $(cat "$work/last")"

started=$SECONDS
job=$(call POST "/sandboxes/$id/start" | jq -r .id)
if [[ $(job_end "$job" 900) != succeeded* ]]; then
    call GET "/jobs/$job" | jq -c . >&2
    call GET "/sandboxes/$id/serial-log" | jq -r .text | tail -n 60 >&2
    fail "the sandbox did not start"
fi
note "ready $((SECONDS - started)) s after the start"
[[ $(call GET "/sandboxes/$id" | jq -r .power) == running ]] || fail "not running: $(call GET "/sandboxes/$id")"
# A checkpoint before the start: the share's snapshot, naming the sandbox.
checkpoints=$(call GET "/sandboxes/$id/checkpoints")
[[ $(jq -r '.checkpoints | length' <<<"$checkpoints") == 1 ]] || fail "no checkpoint at the start: $checkpoints"
[[ $(jq -r '.checkpoints[0].why' <<<"$checkpoints") == start ]] || fail "the start's checkpoint: $checkpoints"
at_start=$(jq -r '.checkpoints[0].label' <<<"$checkpoints")
properties=$(vm "sudo zfs get -H -o property,value,source zendiloos:sandbox,zendiloos:checkpoint,zendiloos:note,zendiloos:schedule $pool/zsandbox@$at_start")
expected=$(printf '%s\t%s\t%s\n' zendiloos:sandbox "$id" local zendiloos:checkpoint start local \
    zendiloos:note 'sandbox ztest' local zendiloos:schedule - -)
[[ $properties == "$expected" ]] || fail "the checkpoint's properties: $properties"
listed=$(call GET "/shares/$share_id/snapshots")
[[ $(jq -r --arg l "$at_start" '[.snapshots[]? | select(.label == $l) | .note] | first' <<<"$listed") == 'sandbox ztest' ]] \
    || fail "the checkpoint is not among the share's snapshots: $listed"
log=$(call GET "/logs/audit?prefix=sandboxes.&search=$(urlencode "ztest@$at_start")&limit=10")
jq -e --arg t "ztest@$at_start" --arg u "$user" \
    '.entries | any(.action == "sandboxes.checkpoint" and .target == $t and .actor == $u)' <<<"$log" >/dev/null \
    || fail "the start's checkpoint is not in the log as $user's: $log"
note "a checkpoint at the start: $pool/zsandbox@$at_start, among the share's snapshots too, in the log as $user's"
run=/run/zendiloos-sandboxes/$id
[[ $(vm "sudo stat -c '%U:%G %a' $run") == "root:root 710" ]] || fail "the run directory: $(vm "sudo stat -c '%U:%G %a' $run")"
# Its ACL: execute for the QEMU's own group and zendiloos-files, nobody else.
acl=$(vm "sudo getfacl -cnE $run" | grep -E '^(group|mask|other):' | sort)
expected=$(printf '%s\n' "group::---" "group:$(vm "getent group $account | cut -d: -f3"):--x" \
    "group:$(vm "getent group zendiloos-files | cut -d: -f3"):--x" "mask::--x" "other::---" | sort)
[[ $acl == "$expected" ]] || fail "the run directory's ACL: $acl"
# The guest's configuration the QEMU's (libvirt labels it while the domain
# runs), the log root's, the folder's socket the QEMU's, the terminal's
# socket root's and closed to others.
entries=$(vm "sudo stat -c '%n %U:%G %a' $run/config.json $run/serial.log $run/folder.sock $run/term.sock" | sed "s#$run/##")
grep -qx "config.json $account:$account 440" <<<"$entries" || fail "the run directory's entries: $entries"
grep -qx 'serial.log root:root 600' <<<"$entries" || fail "the run directory's entries: $entries"
grep -qx "folder.sock $account:root 600" <<<"$entries" || fail "the run directory's entries: $entries"
grep -Eqx 'term.sock root:root [0-7][0-7][0145]' <<<"$entries" || fail "the run directory's entries: $entries"
before=$(vm "sudo ls -A $run")
tried=$(vm "sudo -u $account sh -c 'touch $run/x; ln -s /etc/passwd $run/serial.log.1; mv $run/serial.log $run/s; rm -f $run/config.json; mv $run/folder.sock $run/f' 2>&1" || true)
[[ $(grep -c 'Permission denied' <<<"$tried") -ge 5 ]] || fail "$account in its run directory: $tried"
[[ $(vm "sudo ls -A $run") == "$before" ]] || fail "$account changed its run directory: $(vm "sudo ls -A $run")"
processes=$(vm "ps -eo user:32=,group:32=,args=")
qemu_user=$(awk -v d="guest=zendiloos-sandbox-$id" 'index($0, d) { print $1 ":" $2 }' <<<"$processes" | sort -u)
[[ $qemu_user == "$account:$account" ]] || fail "QEMU runs as $qemu_user"
virtiofsd=$(awk -v r="--shared-dir=$run/folder" 'index($0, r) { print $1 ":" $2 }' <<<"$processes" | sort -u)
[[ $virtiofsd == "$user:zendiloos-files" ]] || fail "virtiofsd runs as $virtiofsd"
hidden=$(vm "systemctl show -p InaccessiblePaths --value zendiloos-sandbox-$id-folder.service")
[[ " $hidden " == *" -/volume$volume "* ]] || fail "virtiofsd sees the pools' folders: $hidden"
limits=$(vm "systemctl show -p LimitNOFILE -p MemoryMax zendiloos-sandbox-$id-folder.service" | sort | tr '\n' ' ')
[[ $limits == 'LimitNOFILE=524288 MemoryMax=4294967296 ' ]] || fail "virtiofsd's limits: $limits"
# At a shutdown the guests go first (libvirt-guests), then what they need.
for unit in "zendiloos-sandbox-$id-folder" "zendiloos-sandbox-$id" zendiloos-sandbox-relay; do
    order=$(vm "systemctl show -p Before --value $unit.service")
    [[ " $order " == *' libvirt-guests.service '* ]] || fail "$unit stops before the guests: $order"
done
[[ -n $(vm "findmnt -n $run/folder" || true) ]] || fail "the folder is not pinned"
# virtlogd writes the log as root, the agent reads it (the guest's getty
# says its greeting there at the latest).
log=""
for _ in $(seq 60); do
    log=$(call GET "/sandboxes/$id/serial-log" | jq -r .text)
    [[ -n ${log//[[:space:]]/} ]] && break
    sleep 2
done
[[ -n ${log//[[:space:]]/} ]] || fail "the serial log stays empty"
note "the run directory is root's, QEMU $qemu_user, virtiofsd $virtiofsd without $hidden"

session_cookie=$(awk '$6 ~ /zendiloos_session$/ { print $6 "=" $7 }' "$work/admin.jar")
probes=0
# Runs a command as agent in the sandbox's terminal; its output in
# $work/probe, its status the probe's.
in_sandbox() {
    probes=$((probes + 1))
    local wss="wss://${base#https://}/api/v1/sandboxes/$1/terminal?columns=200&rows=50&session=zt$probes"
    NODE_TLS_REJECT_UNAUTHORIZED=0 node "$root/scripts/vm-sandbox-terminal-probe.mjs" "$wss" "$session_cookie" \
        "$base" "$(cat "$work/admin.csrf")" "$2" "${3:-120}" >"$work/probe" 2>&1
}
# Values behind markers: tmux may draw its status line onto the same line.
in_sandbox "$id" 'echo "ZDLUSER=$(id -un)"; echo from-the-guest > /workspace/from-guest.txt; echo kept > ~/kept.txt; sudo touch /etc/zdl-system-marker' \
    || fail "the terminal: $(cat "$work/probe")"
grep -Eq 'ZDLUSER=agent([^a-z0-9_-]|$)' "$work/probe" || fail "the window does not run as agent: $(cat "$work/probe")"
# A UTF-8 locale in the window: without one, tmux draws every character
# past ASCII as `_`.
in_sandbox "$id" 'echo "ZDLLANG=$LANG"; echo "ZDLUTF8=$(tmux display -p "#{client_utf8}")"' \
    || fail "the window's locale: $(cat "$work/probe")"
grep -Eq 'ZDLLANG=C\.UTF-8([^A-Za-z0-9.-]|$)' "$work/probe" || fail "the window has no UTF-8 locale: $(cat "$work/probe")"
grep -Eq 'ZDLUTF8=1([^0-9]|$)' "$work/probe" || fail "tmux takes the window for one without UTF-8: $(cat "$work/probe")"
# No virtual machines of its own: the CPU's virtualization is not offered.
in_sandbox "$id" 'echo "ZDLVIRT=$(grep -cwE "vmx|svm" /proc/cpuinfo)"' || fail "the guest's CPU: $(cat "$work/probe")"
grep -Eq 'ZDLVIRT=0([^0-9]|$)' "$work/probe" || fail "the guest's CPU offers virtualization: $(cat "$work/probe")"
# systemd broke no ordering cycle at the guest's boot: it does so by
# dropping a job, which left disks, names or Docker missing now and then.
in_sandbox "$id" 'echo "ZDLCYCLES=$(sudo journalctl -b --no-pager | grep -ci "ordering cycle")"' \
    || fail "the guest's journal: $(cat "$work/probe")"
grep -Eq 'ZDLCYCLES=0([^0-9]|$)' "$work/probe" || fail "an ordering cycle at the guest's boot: $(cat "$work/probe")"
owner=$(vm "sudo stat -c '%U:%G %a' $share_root/website/from-guest.txt" || true)
[[ $owner == "$user:zendiloos-files 660" ]] || fail "the guest's file in the share: $owner"
[[ $(vm "sudo cat $share_root/website/from-guest.txt") == from-the-guest ]] || fail "the guest's file holds something else"
# What the name's way looks like when a public host is not reached: the
# NAS's own resolver, the relay's view (its log of DNS queries), and the
# guest's resolver and stub.
dns_state() {
    local probe
    probe=$(cat "$work/probe")
    echo "--- the guest's probe:"; echo "$probe"
    echo "--- the NAS: resolv.conf, its answer for deb.debian.org"
    vm "cat /etc/resolv.conf; getent ahosts deb.debian.org || echo 'getent failed'; resolvectl status 2>&1 | head -25" || true
    echo "--- the relay's journal"
    vm "sudo journalctl -u zendiloos-sandbox-relay --no-pager -n 40" || true
    echo "--- the sandbox's DNS entries in the connection log"
    call GET "/sandboxes/connections?sandbox=$id&limit=100" | jq -c '[.entries[] | select(.service == "dns")] | .[:40]' || true
    echo "--- the guest: resolv.conf, getent, the stub's sockets, the network unit"
    in_sandbox "$id" "cat /etc/resolv.conf; getent ahosts deb.debian.org || echo getent-failed; sudo ss -lunp | head; systemctl --no-pager status zendiloos-sandbox-network | tail -15" 60 || true
    cat "$work/probe"
}
# Retried: a DNS answer of the nested runner's now and then does not come.
if ! in_sandbox "$id" "curl -sS -m 30 --retry 3 --retry-delay 2 --retry-all-errors -o /dev/null -w 'ZDLCODE=%{http_code}\\n' https://deb.debian.org/debian/" 150 \
    || ! grep -q 'ZDLCODE=200' "$work/probe"; then
    fail "a public host is not reached: $(dns_state 2>&1)"
fi
nas=$(vm "ip -4 -o route get 1.1.1.1 | sed -n 's/.* src \\([0-9.]*\\).*/\\1/p'")
for closed in "$nas" 192.168.1.1; do
    # curl's exit status behind a marker (tmux's status line can be drawn
    # into its message): 7, not connected; 55 and 56, reset; 52, nothing came.
    in_sandbox "$id" "curl -sS -m 10 -o /dev/null http://$closed/; echo ZDLCURL=\$?" 60 \
        || fail "$closed: the probe: $(cat "$work/probe")"
    grep -Eq 'ZDLCURL=(7|52|55|56)([^0-9]|$)' "$work/probe" || fail "$closed was not refused: $(cat "$work/probe")"
done
note "the share's file is $owner; a public host answered, $nas and 192.168.1.1 were refused"

# Held, as QEMU holds it when its storage has no space left: said so, and
# it goes on when asked to.
vm "sudo virsh --connect qemu:///system suspend zendiloos-sandbox-$id >/dev/null"
[[ $(call GET "/sandboxes/$id" | jq -r .power) == paused ]] || fail "not paused: $(call GET "/sandboxes/$id")"
code=$(status POST "/sandboxes/$id/resume")
[[ $code == 204 ]] || fail "the paused sandbox: $code $(cat "$work/last")"
[[ $(call GET "/sandboxes/$id" | jq -r .power) == running ]] || fail "it does not go on: $(call GET "/sandboxes/$id")"
code=$(status POST "/sandboxes/$id/resume")
[[ $code == 409 && $(jq -r .code "$work/last") == sandbox_not_paused ]] || fail "resumed while it runs: $code"
in_sandbox "$id" 'echo "ZDLAGAIN=$(id -un)"' || fail "the terminal after it went on: $(cat "$work/probe")"
note "held and let go on"

say "4b. Keys through the gateway, the connection log and the agent"
# Deliberately invalid keys: the provider refuses them, and how it refuses
# says which credential reached it.
anthropic_secret=sk-ant-zendiloos-test-invalid
key=$(call POST /sandboxes/keys "$(jq -nc --arg s "$anthropic_secret" \
    '{name: "zdl-test-anthropic", kind: "anthropic_api_key", secret: $s}')" | jq -r '.id // empty')
[[ $key =~ ^[0-9]+$ ]] || fail "no key added"
# Given to the sandbox while it runs: the relay takes it at once.
given=$(call GET "/sandboxes/$id" | jq -c --argjson k "$key" \
    '{name, agent, account, folder, resources, autostart, run_at_start, keys: {anthropic: $k, openai: null}}')
code=$(status PUT "/sandboxes/$id" "$given")
[[ $code == 200 ]] || fail "the key was not given: $code $(cat "$work/last")"
[[ $(jq -r .keys.anthropic.name "$work/last") == zdl-test-anthropic ]] || fail "the sandbox names no key: $(cat "$work/last")"
# From inside the guest, through the gateway, with no credential of the
# guest's: Anthropic answers 401 for an invalid x-api-key (without one it
# says "x-api-key header is required"), so the stored key reached it, put
# in by the relay; the guest never had it.
gateway_probe=$(cat <<'EOF'
curl -sS -m 30 -o ~/gateway.json -w 'ZDLCODE=%{http_code}\n' -H 'anthropic-version: 2023-06-01' -H 'content-type: application/json' --data '{"model":"claude-haiku-4-5","max_tokens":1,"messages":[{"role":"user","content":"hi"}]}' http://127.0.0.1:3129/anthropic/v1/messages; tr -d '\n' < ~/gateway.json; echo
EOF
)
gateway_answers() {
    in_sandbox "$id" "$gateway_probe" 90 || fail "the gateway: $(cat "$work/probe")"
    grep -q 'ZDLCODE=401' "$work/probe" || fail "the gateway did not answer 401: $(cat "$work/probe")"
    grep -qi 'invalid x-api-key' "$work/probe" || fail "not the stored key that reached Anthropic: $(cat "$work/probe")"
}
gateway_answers
# The agent: Claude Code from its publisher, onto the home disk, as agent.
# One that writes nothing for a while is ended and tried again; the guest
# gives up after half an hour. On a fast machine it takes a minute, on a slow
# one, a guest in a guest, more than ten.
installed=""
for _ in $(seq 384); do
    installed=$(call GET "/sandboxes/$id" | jq -r '.agent_status.state // empty')
    [[ $installed == installed || $installed == failed ]] && break
    sleep 5
done
if [[ $installed != installed ]]; then
    in_sandbox "$id" 'tail -n 60 /var/log/zendiloos-sandbox/agent.log; ps -o pid,etime,args -u agent; sudo ss -tnp' 60 || true
    fail "Claude Code was not installed ($installed: $(call GET "/sandboxes/$id" | jq -c .agent_status)): $(cat "$work/probe")"
fi
in_sandbox "$id" 'echo "ZDLSTUCK=$(grep -c "was ended; trying again" /var/log/zendiloos-sandbox/agent.log)"' 60 || true
stuck=$(grep -Eo 'ZDLSTUCK=[0-9]+' "$work/probe" | tail -n 1 | cut -d= -f2)
note "Claude Code's installer was tried again ${stuck:-?} time(s) after getting stuck"
# Each value behind a marker of its own: tmux may draw its status line
# onto the same line of the probe's output.
in_sandbox "$id" 'program=$(readlink -f ~/.local/bin/claude); echo "ZDLUSER=$(id -un)"; echo "ZDLPATH=$program"; echo "ZDLVERSION=$(~/.local/bin/claude --version)"; echo "ZDLMOUNT=$(findmnt -n -o TARGET --target "$program")"' 120 \
    || fail "claude --version: $(cat "$work/probe")"
grep -Eq 'ZDLUSER=agent([^a-z0-9_-]|$)' "$work/probe" || fail "claude ran as someone else: $(cat "$work/probe")"
grep -Eq 'ZDLPATH=/home/agent/' "$work/probe" || fail "claude is not on the home disk: $(cat "$work/probe")"
grep -Eq 'ZDLVERSION=[0-9][0-9.]* \(Claude Code\)' "$work/probe" || fail "claude --version: $(cat "$work/probe")"
grep -Eq 'ZDLMOUNT=/home/agent([^/a-zA-Z0-9]|$)' "$work/probe" || fail "claude is not on the home disk's mount: $(cat "$work/probe")"
note "Claude Code $(call GET "/sandboxes/$id" | jq -r .agent_status.detail) installed into the home disk, run as agent"
# The relay restarted (once the agent is installed: a restart cuts what
# goes through it, its installer's downloads too): zendiloosd names the
# running set again, keys and all, as it reconnects.
vm "sudo systemctl restart zendiloos-sandbox-relay.service"
sleep 5
again=0
for _ in $(seq 20); do
    if in_sandbox "$id" "$gateway_probe" 60 && grep -qi 'invalid x-api-key' "$work/probe"; then again=1; break; fi
    sleep 3
done
[[ $again == 1 ]] || fail "after the relay's restart the key did not reach Anthropic: $(cat "$work/probe")"
note "the gateway put the stored key in, also after the relay started again"
# A guest that goes around its own rules straight to the relay is refused
# there, and logged.
for closed in "$nas" 192.168.1.1; do
    in_sandbox "$id" "sudo python3 -c 'import socket; s = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM); s.connect((2, 1080)); s.sendall(b\"C $closed 80\\n\"); print(\"ZDLRELAY\", s.recv(64))'" 60 \
        || fail "the relay probe for $closed: $(cat "$work/probe")"
    grep -q "ZDLRELAY b'ERR" "$work/probe" || fail "the relay let $closed through: $(cat "$work/probe")"
done
# The connection log: the public host reached, the gateway's request, the
# closed addresses refused.
log_has() {
    local filter=$1
    for _ in $(seq 30); do
        if call GET "/sandboxes/connections?sandbox=$id&limit=500" | jq -e "[.entries[] | $filter] | length > 0" >/dev/null; then
            return 0
        fi
        sleep 2
    done
    return 1
}
log_has 'select(.outcome == "ok" and .name == "deb.debian.org")' \
    || fail "the log shows no connection to deb.debian.org: $(call GET "/sandboxes/connections?sandbox=$id" | jq -c '.entries[:20]')"
log_has 'select(.service == "gateway" and .destination == "api.anthropic.com:443" and .status == 401)' \
    || fail "the log shows no gateway request: $(call GET "/sandboxes/connections?sandbox=$id" | jq -c '.entries[:20]')"
for closed in "$nas" 192.168.1.1; do
    log_has "select(.outcome == \"refused\" and .destination == \"$closed:80\")" \
        || fail "the log shows no refusal of $closed: $(call GET "/sandboxes/connections?refused=true" | jq -c '.entries[:20]')"
done
[[ $(call GET "/sandboxes/connections?refused=true&limit=500" | jq '[.entries[] | select(.sandbox == $id)] | length' --arg id "$id") -ge 2 ]] \
    || fail "the refused aren't listed apart"
note "the log has deb.debian.org, the gateway's 401 and $nas and 192.168.1.1 refused"
# The key is nowhere but the NAS's database and the relay's memory: not in
# the guest (looked for without typing it whole), not in any answer of the
# API, not in the journal.
# Where anything written at run time lands (the image's /usr is Debian's
# packages); looked for once the agent is installed, so the guest is quiet.
in_sandbox "$id" "sudo timeout 300 grep -rIl -s -D skip -e \"sk-ant-zendiloos-test-\"\"invalid\" /etc /home /root /run /tmp /var /workspace /opt /usr/local | sed 's/^/ZDL''FOUND: /'; echo ZDLSEARCHED=\${PIPESTATUS[0]}" 420 \
    || fail "looking for the key in the guest: $(cat "$work/probe")"
if grep -q 'ZDLFOUND: ' "$work/probe"; then fail "the key is in the guest: $(cat "$work/probe")"; fi
grep -Eq 'ZDLSEARCHED=[12]' "$work/probe" || fail "the guest was not searched through: $(cat "$work/probe")"
answers=""
for path in /sandboxes/keys "/sandboxes/$id" /sandboxes "/sandboxes/connections?limit=500" "/logs/audit?prefix=sandboxes."; do
    answers+=$(call GET "$path")
done
if grep -q "$anthropic_secret" <<<"$answers"; then fail "an answer of the API holds the key"; fi
[[ $(vm "sudo journalctl -b --no-pager | grep -c '$anthropic_secret' || true") == 0 ]] || fail "the journal holds the key"
# A key a sandbox uses stays.
code=$(status POST "/sandboxes/keys/$key/delete")
[[ $code == 409 && $(jq -r .code "$work/last") == key_used_by_sandboxes ]] || fail "a used key was removed: $code $(cat "$work/last")"
note "the key is in no file of the guest, no answer and no journal line, and stays while used"
say "4c. Through the relay: git over SSH and docker pull"
in_sandbox "$id" "GIT_SSH_COMMAND='ssh -o StrictHostKeyChecking=accept-new -o BatchMode=yes -o ConnectTimeout=30' \
    git ls-remote git@github.com:octocat/Hello-World.git 2>&1; echo ZDLGIT=\$?" 120 || true
git_said=$(cat "$work/probe")
[[ $git_said == *'Permission denied (publickey)'* ]] \
    || fail "git over SSH did not reach github.com: $git_said"
if ! in_sandbox "$id" 'docker pull hello-world 2>&1 || docker pull public.ecr.aws/docker/library/hello-world:latest 2>&1; docker images --format "ZDLIMAGE={{.Repository}}"' 420; then
    pulled=$(cat "$work/probe")
    in_sandbox "$id" 'systemctl status --no-pager docker.socket docker.service containerd.service 2>&1 | tail -n 40; sudo journalctl -b --no-pager -u docker -u containerd -u docker.socket | tail -n 60; free -m; df -h / /home/agent' 90 || true
    fail "docker pull: $pulled
$(cat "$work/probe")"
fi
pulled=$(cat "$work/probe")
[[ $pulled == *'ZDLIMAGE='*hello-world* ]] || fail "docker pull: $pulled"
note "github.com refused our key over SSH (so it was reached); Docker pulled hello-world"

say "4c. Openings: a device in the LAN and a port of the NAS, at once"
lan_down
lan_up || fail "no device in the LAN to try"
wait_for "the LAN device's and the NAS's servers" \
    "vm 'curl -sf -m 2 http://192.168.77.2:8080/ >/dev/null && curl -sf -m 2 http://127.0.0.1:18080/ >/dev/null'" 30
# What curl in the sandbox says of a destination: its HTTP code, or its
# exit status (7, 52, 55, 56: refused, nothing came, reset while sending,
# reset while receiving).
reach() {
    in_sandbox "$id" "curl -sS -m 10 -o /dev/null -w 'ZDLCODE=%{http_code}\\n' http://$1/; echo ZDLCURL=\$?" 60 \
        || fail "$1: the probe: $(cat "$work/probe")"
}
reached() { reach "$1"; grep -q 'ZDLCODE=200' "$work/probe"; }
refused() { reach "$1"; grep -Eq 'ZDLCURL=(7|52|55|56)([^0-9]|$)' "$work/probe"; }
open_to() {
    local code
    code=$(status PUT "/sandboxes/$id/openings" "$(jq -nc '{openings: $ARGS.positional}' --args "$@")")
    [[ $code == 200 ]] || fail "openings $*: $code $(cat "$work/last")"
}
refused 192.168.77.2:8080 || fail "a device in the LAN was reached unopened: $(cat "$work/probe")"
log_has 'select(.outcome == "refused" and .destination == "192.168.77.2:8080" and .opening == "192.168.77.2:8080")' \
    || fail "the log offers no opening for the device: $(call GET "/sandboxes/connections?sandbox=$id&refused=true" | jq -c '.entries[:10]')"
# Opened while it runs: at once. The device's network, and the NAS on one
# port and on SSH's.
open_to 192.168.77.0/24 "$nas:18080" "$nas:22"
[[ $(jq -c .openings "$work/last") == "[\"192.168.77.0/24\",\"$nas:18080\",\"$nas:22\"]" ]] \
    || fail "the openings kept: $(cat "$work/last")"
reached 192.168.77.2:8080 || fail "the device opened was not reached: $(cat "$work/probe")"
reached "$nas:18080" || fail "the NAS's port opened was not reached: $(cat "$work/probe")"
for closed in "$nas:22" "$nas:18081" 192.168.77.1:18080; do
    refused "$closed" || fail "$closed was reached: $(cat "$work/probe")"
done
log_has "select(.outcome == \"refused\" and .destination == \"$nas:22\" and .reason == \"host_service\")" \
    || fail "SSH of the NAS was not refused as its service: $(call GET "/sandboxes/connections?sandbox=$id&refused=true" | jq -c '.entries[:10]')"
log_has 'select(.outcome == "refused" and .destination == "192.168.77.1:18080" and .reason == "host_address")' \
    || fail "the NAS was opened by a network: $(call GET "/sandboxes/connections?sandbox=$id&refused=true" | jq -c '.entries[:10]')"
# Taken away: refused from the next connection on.
open_to
refused 192.168.77.2:8080 || fail "a device no longer opened was reached: $(cat "$work/probe")"
refused "$nas:18080" || fail "a port of the NAS no longer opened was reached: $(cat "$work/probe")"
lan_down
note "the device and the NAS's port were reached once opened, at once; SSH and the NAS by a network never; closed again at once"

# A second sandbox's QEMU account: never into the first's run directory.
created=$(call POST /sandboxes '{"name":"zother","agent":"codex","resources":{"vcpus":1,"memory_mib":1024,"system_gib":8,"home_gib":1}}')
other=$(jq -r '.sandbox.id // empty' <<<"$created")
[[ $other =~ ^[0-9a-f]{12}$ ]] || fail "no second sandbox: $created"
sandboxes+=("$other")
job_succeeded "$(jq -r .job.id <<<"$created")" 600
for intruder in "$account" "zdl-sbx-$other" libvirt-qemu; do
    if [[ -z $(vm "getent passwd $intruder" || true) ]]; then
        [[ $intruder == libvirt-qemu ]] && { note "there is no account libvirt-qemu"; continue; }
        fail "no account $intruder"
    fi
    if vm "sudo -u $intruder ls $run" >/dev/null 2>&1; then fail "$intruder lists $run"; fi
    # Nobody but its own QEMU (and virtiofsd) passes through it to the pin.
    if [[ $intruder != "$account" ]] && vm "sudo -u $intruder stat $run/folder" >/dev/null 2>&1; then
        fail "$intruder passes through $run to the pin"
    fi
    reached=$(vm "sudo -u $intruder python3 -c '
import socket, sys
for name in (\"term.sock\", \"folder.sock\"):
    s = socket.socket(socket.AF_UNIX)
    try:
        s.connect(\"$run/\" + name)
        print(\"reached\", name)
    except OSError as error:
        print(\"refused\", name, error.errno)
'" || true)
    if [[ $intruder == "$account" ]]; then
        # Its own QEMU: its folder's socket, never the terminal's.
        [[ $reached == *'reached folder.sock'* && $reached == *'refused term.sock'* ]] || fail "$intruder: $reached"
    else
        [[ $reached != *reached* && $reached == *refused* ]] || fail "$intruder: $reached"
    fi
done
note "the terminal's socket is root's alone; neither zdl-sbx-$other nor libvirt-qemu opens the first sandbox's sockets"

say "4b. Checkpoints: by hand, changes, undo, retention"
rollbacks=$(vm "sudo zpool history $pool" | grep -c ' rollback ' || true)
taken=$(call POST "/sandboxes/$id/checkpoints")
by_hand=$(jq -r '.label // empty' <<<"$taken")
[[ -n $by_hand && $(jq -r .why <<<"$taken") == hand ]] || fail "no checkpoint by hand while it runs: $taken"
in_sandbox "$id" 'echo broken > /workspace/index.html; echo added > /workspace/added.txt; sync' \
    || fail "the guest's change: $(cat "$work/probe")"
changes=$(call GET "/sandboxes/$id/checkpoints/$by_hand/changes?limit=100")
[[ $(jq -r '[.changes[] | select(.path == "index.html") | .kind] | first' <<<"$changes") == changed ]] \
    || fail "the changed file is not among the changes: $changes"
[[ $(jq -r '[.changes[] | select(.path == "added.txt") | .kind] | first' <<<"$changes") == added ]] \
    || fail "the added file is not among the changes: $changes"
[[ $(jq -r '[.changes[] | select(.path | startswith("..") or startswith("/"))] | length' <<<"$changes") == 0 ]] \
    || fail "changes beyond the folder: $changes"
note "changes since $by_hand: $(jq -c '[.changes[] | .kind + " " + .path]' <<<"$changes")"
code=$(status POST "/sandboxes/$id/checkpoints/$by_hand/undo" '{"confirm":"ztest"}')
[[ $code == 409 && $(jq -r .code "$work/last") == sandbox_running ]] || fail "undone while it runs: $code $(cat "$work/last")"
job=$(call POST "/sandboxes/$id/stop" '{"force":false}' | jq -r .id)
job_succeeded "$job" 300
code=$(status POST "/sandboxes/$id/checkpoints/$by_hand/undo" '{"confirm":"zother"}')
[[ $code == 422 ]] || fail "undone without its name: $code $(cat "$work/last")"
snapshots_before=$(vm "sudo zfs list -H -o name -t snapshot -d 1 $pool/zsandbox" | sort)
job=$(call POST "/sandboxes/$id/checkpoints/$by_hand/undo" '{"confirm":"ztest"}' | jq -r .id)
job_succeeded "$job" 600
[[ $(vm "sudo cat $share_root/website/index.html") == then ]] || fail "index.html was not brought back: $(vm "sudo cat $share_root/website/index.html")"
if vm "sudo test -e $share_root/website/added.txt"; then fail "added.txt, which the checkpoint lacks, stayed"; fi
[[ $(vm "sudo cat $share_root/website/from-guest.txt") == from-the-guest ]] || fail "from-guest.txt, which the checkpoint has, went"
[[ $(vm "sudo stat -c '%U:%G %a' $share_root/website/index.html") == "$user:zendiloos-files 660" ]] \
    || fail "index.html's owner and mode: $(vm "sudo stat -c '%U:%G %a' $share_root/website/index.html")"
[[ $(vm "sudo cat $share_root/other/notes.txt") == mine ]] || fail "the share's other folder changed"
snapshots_after=$(vm "sudo zfs list -H -o name -t snapshot -d 1 $pool/zsandbox" | sort)
gone=$(comm -23 <(echo "$snapshots_before") <(echo "$snapshots_after"))
[[ -z $gone ]] || fail "the undo took snapshots away: $gone"
[[ $(vm "sudo zpool history $pool" | grep -c ' rollback ' || true) == "$rollbacks" ]] || fail "a zfs rollback ran"
checkpoints=$(call GET "/sandboxes/$id/checkpoints")
[[ $(jq -r '[.checkpoints[].why] | join(",")' <<<"$checkpoints") == undo,hand,start ]] \
    || fail "the checkpoints after the undo: $checkpoints"
# The unit mounted the checkpoint in its own namespace alone: nothing of it
# is left in the host's, its unit is gone, and the checkpoint undone to is
# not busy.
mounts=$(vm "sudo cat /proc/1/mountinfo")
[[ $mounts != *"$pool/zsandbox@"* && $mounts != *"/zsandbox/.zfs/snapshot"* ]] \
    || fail "a mount of the share's snapshots is left in the host's namespace: $(grep -F "zsandbox" <<<"$mounts")"
undo_state=$(vm "systemctl show --property=ActiveState --value zendiloos-sandbox-$id-undo.service")
[[ $undo_state == inactive ]] || fail "the copy back's unit: $undo_state"
vm "sudo zfs destroy $pool/zsandbox@$by_hand" || fail "the checkpoint undone to cannot be destroyed"
note "undone to $by_hand: index.html back, added.txt gone, the other folder and the snapshots untouched, \
no mount left; $by_hand destroyed by hand afterwards"

# Fewer kept: only the sandbox's own oldest go.
own=$(call POST "/shares/$share_id/snapshots" '{"note":"the share'"'"'s own"}' | jq -r '.label // empty')
[[ -n $own ]] || fail "no snapshot of the share's own"
foreign=$pool/zsandbox@zdl-2001-01-01_00.00.00
vm "sudo zfs snapshot -o zendiloos:sandbox=0a1b2c3d4e6f -o zendiloos:checkpoint=hand -o 'zendiloos:note=sandbox elsewhere' $foreign"
# Its settings as they are (its agent and disks among them; its keys and
# command run at start left out, which keeps them), keeping one.
kept_keys=$(call GET "/sandboxes/$id" | jq -c '[.keys, .run_at_start]')
settings=$(call GET "/sandboxes/$id" | jq -c '{name, agent, account, folder, resources, autostart: false,
    checkpoints_keep: 1}')
code=$(status PUT "/sandboxes/$id" "$settings")
[[ $code == 200 && $(jq -r .checkpoints_keep "$work/last") == 1 ]] || fail "keeping one: $code $(cat "$work/last")"
[[ $(jq -c '[.keys, .run_at_start]' "$work/last") == "$kept_keys" ]] \
    || fail "its keys or command run at start changed though left out: $kept_keys, now $(cat "$work/last")"
checkpoints=$(call GET "/sandboxes/$id/checkpoints")
[[ $(jq -r '[.checkpoints[].why] | join(",")' <<<"$checkpoints") == undo ]] || fail "kept: $checkpoints"
if vm "sudo zfs list -H $pool/zsandbox@$at_start" >/dev/null 2>&1; then fail "the oldest checkpoint stayed"; fi
vm "sudo zfs list -H $pool/zsandbox@$own" >/dev/null || fail "the share's own snapshot went"
vm "sudo zfs list -H $foreign" >/dev/null || fail "another sandbox's checkpoint went"
vm "sudo zfs destroy $foreign"
note "one kept: the start's went, the share's own and another sandbox's stayed"

say "4c. Started with the NAS"
settings=$(jq -c '.autostart = true' <<<"$settings")
code=$(status PUT "/sandboxes/$id" "$settings")
[[ $code == 200 ]] || fail "start with the NAS: $code $(cat "$work/last")"
if [[ ${ZENDILOOS_SANDBOXES_REBOOT:-0} == 1 ]]; then
    boot=$(vm 'cat /proc/sys/kernel/random/boot_id')
    vm 'sudo systemctl reboot' || true
    wait_for "the NAS to start anew" "[[ -n \$(vm 'cat /proc/sys/kernel/random/boot_id' 2>/dev/null) && \$(vm 'cat /proc/sys/kernel/random/boot_id') != $boot ]]" 600
    wait_for "the API" "curl -sfk $api/health" 300
    curl -sk -c "$work/admin.jar" -H "Origin: $base" -H 'Content-Type: application/json' \
        -d "$(jq -n --arg name "$user" --arg password "$password" '{name: $name, password: $password}')" \
        "$api/auth/login" | jq -er .csrf_token >"$work/admin.csrf" || fail "cannot sign in after the restart"
    session_cookie=$(awk '$6 ~ /zendiloos_session$/ { print $6 "=" $7 }' "$work/admin.jar")
    note "the NAS restarted"
else
    # The agent starts the sandboxes marked once a boot: a boot it has not
    # seen yet is one it starts them in.
    vm 'sudo rm -f /var/lib/zendiloos-agent/sandboxes-started-boot; sudo systemctl restart zendiloos-agent.service'
    note "the agent restarted as in a new boot (no reboot of a shared test machine: ZENDILOOS_SANDBOXES_REBOOT=1 does)"
fi
wait_for "the sandbox to run again" "[[ \$(call GET /sandboxes/$id | jq -r .power) == running ]]" 600
wait_for "its terminal" "in_sandbox $id 'echo ZDL''BACK' 60 && grep -q ZDLBACK $work/probe" 300
# Its retention follows once zendiloosd sees it run that no job started,
# and the checkpoint of that start is in the log as the system's.
wait_for "the checkpoint of the start with the NAS, one kept" \
    "[[ \$(call GET /sandboxes/$id/checkpoints | jq -r '[.checkpoints[].why] | join(\",\")') == start ]]" 120
checkpoints=$(call GET "/sandboxes/$id/checkpoints")
[[ $(jq -r '[.checkpoints[].why] | join(",")' <<<"$checkpoints") == start ]] \
    || fail "no checkpoint at the start with the NAS: $checkpoints"
with_nas=$(jq -r '.checkpoints[0].label' <<<"$checkpoints")
log=$(call GET "/logs/audit?prefix=sandboxes.&search=$(urlencode "ztest@$with_nas")&limit=10")
jq -e --arg t "ztest@$with_nas" '.entries | any(.action == "sandboxes.checkpoint" and .target == $t and .actor == null)' \
    <<<"$log" >/dev/null || fail "the checkpoint of the start with the NAS is not in the log as the system's: $log"
settings=$(jq -c '.autostart = false | .checkpoints_keep = 10' <<<"$settings")
code=$(status PUT "/sandboxes/$id" "$settings")
[[ $code == 200 ]] || fail "settings back: $code $(cat "$work/last")"
note "running again with the NAS, a checkpoint taken at that start"

job=$(call POST "/sandboxes/$id/stop" '{"force":false}' | jq -r .id)
job_succeeded "$job" 300
[[ $(call GET "/sandboxes/$id" | jq -r .power) == stopped ]] || fail "still running"
if vm "test -e $run"; then fail "the run directory is left"; fi
units=$(vm "systemctl list-units --all --no-legend 'zendiloos-sandbox-$id*'" || true)
[[ -z $units ]] || fail "its units are left: $units"

say "4d. Defined again after a configuration restored onto a NAS installed afresh"
# What a NAS installed afresh lacks: libvirt's domain, the QEMU account and
# the agent's kept files; the pool, with the disks, came back.
forget_domain() {
    vm "sudo virsh --connect qemu:///system undefine zendiloos-sandbox-$id >/dev/null
        sudo rm -f /etc/zendiloos/sandboxes/zendiloos-sandbox-$id.*
        sudo userdel zdl-sbx-$id; sudo groupdel zdl-sbx-$id 2>/dev/null; true"
}
restart_zendiloosd() {
    vm 'sudo systemctl restart zendiloosd.service'
    wait_for "the API" "curl -sfk $api/health" 120
}
forget_domain
restart_zendiloosd
wait_for "the domain defined again" "grep -qx zendiloos-sandbox-$id <<<\"\$(vm 'sudo virsh --connect qemu:///system list --all --name')\"" 300
[[ -n $(vm "getent passwd zdl-sbx-$id" || true) ]] || fail "its QEMU account was not made again"
vm "sudo test -s /etc/zendiloos/sandboxes/zendiloos-sandbox-$id.json" || fail "its spec was not kept again"
[[ $(call GET "/sandboxes/$id" | jq -r '.power + " " + (.missing | tostring)') == 'stopped null' ]] \
    || fail "after it was defined again: $(call GET "/sandboxes/$id")"
# Its home disk gone (its pool another): it says so, and cannot start.
forget_domain
vm "sudo zfs rename $dataset/$id-home $dataset/$id-away"
restart_zendiloosd
wait_for "the missing disks said" "[[ \$(call GET /sandboxes/$id | jq -r .missing.reason) == disks ]]" 300
code=$(status POST "/sandboxes/$id/start")
[[ $code == 409 && $(jq -r .code "$work/last") == sandbox_disks_missing ]] || fail "started without its disks: $code $(cat "$work/last")"
vm "sudo zfs rename $dataset/$id-away $dataset/$id-home"
restart_zendiloosd
wait_for "the domain defined again" "[[ \$(call GET /sandboxes/$id | jq -r '.power + .missing') == stopped ]]" 300
note "defined again with its disks; without its home disk it said so and did not start"

job=$(call POST "/sandboxes/$id/reset" | jq -r .id)
job_succeeded "$job" 300
job=$(call POST "/sandboxes/$id/start" | jq -r .id)
[[ $(job_end "$job" 900) == succeeded* ]] || fail "no start after the reset: $(call GET "/sandboxes/$id/serial-log" | jq -r .text | tail -n 30)"
in_sandbox "$id" 'echo "ZDLKEPT=$(cat ~/kept.txt)"; test -e /etc/zdl-system-marker && echo "ZDL""STAYED"; true' \
    || fail "after the reset: $(cat "$work/probe")"
grep -Eq 'ZDLKEPT=kept([^a-z]|$)' "$work/probe" || fail "the home disk was not kept: $(cat "$work/probe")"
if grep -q 'ZDLSTAYED' "$work/probe"; then fail "the system disk is not new"; fi
note "reset: the home disk kept, the system disk new"

for sandbox in "$id" "$other"; do
    name=$(call GET "/sandboxes/$sandbox" | jq -r .name)
    job=$(call POST "/sandboxes/$sandbox/delete" "$(jq -nc --arg n "$name" '{confirm: $n}')" | jq -r .id)
    job_succeeded "$job" 300
    [[ -z $(vm "getent passwd zdl-sbx-$sandbox" || true) ]] || fail "zdl-sbx-$sandbox is left"
    [[ -z $(vm "getent group zdl-sbx-$sandbox" || true) ]] || fail "the group zdl-sbx-$sandbox is left"
    zvols=$(vm "sudo zfs list -H -o name -t volume -r $dataset" | grep "$sandbox" || true)
    [[ -z $zvols ]] || fail "its zvols are left: $zvols"
    if vm "test -e /volume$volume/@sandboxes/$sandbox"; then fail "its kernel is left"; fi
    if vm "test -e /run/zendiloos-sandboxes/$sandbox"; then fail "its run directory is left"; fi
    if vm "sudo test -e /etc/zendiloos/sandboxes/zendiloos-sandbox-$sandbox.xml"; then fail "its domain's file is left"; fi
    domains=$(vm 'sudo virsh --connect qemu:///system list --all --name')
    if grep -q "$sandbox" <<<"$domains"; then fail "its domain is left: $domains"; fi
done
sandboxes=()
[[ $(vm "sudo cat $share_root/website/from-guest.txt") == from-the-guest ]] || fail "the folder went with the sandbox"
job=$(call POST "/shares/$share_id/delete" '{"confirm":"zsandbox"}' | jq -r .id)
job_succeeded "$job" 300
share_id=""
note "removed: nothing of either sandbox is left; the folder's files stay in the share"
say "5. The base goes only once no disk is cloned from it, and the storage once no base is there"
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
    # The guest tools' disk of this release stays for the next sandbox.
    folders=$(vm "sudo ls -A /volume$volume/@sandboxes" | grep -v '^tools-.*\.img$' || true)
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

say "6. A build cut off leaves nothing"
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
wait_for "the build's folders to go" "[[ -z \$(vm 'sudo ls -A /volume$volume/@sandboxes | grep -v ^tools-') ]]" 120
nothing_left "after the agent was killed"

say "7. The storage comes off its pool once empty, and goes on again"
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
