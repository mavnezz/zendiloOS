#!/usr/bin/env bash
# The generators zendiloOS masks, listed in /etc/zendiloos/masked-generators:
# the package's installation adds its line beside the Sandboxes plugin's
# (never writing the list anew), and the purge unmasks every listed one that
# is still a link to /dev/null, and nothing else. Runs the maintainer
# scripts' own functions in a temporary folder; no host paths are changed.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fail() { echo "FAILED: $*" >&2; exit 1; }

# Just the scripts' definitions; none of their real host actions run.
sed '/^case "\$1" in/,$d' "$root/debian/zendiloos.postinst" >"$work/postinst"
sed '/^case "\$1" in/,$d' "$root/debian/zendiloos.postrm" >"$work/postrm"
generators=$work/etc/systemd/system-generators
list=$work/etc/zendiloos/masked-generators
# Runs function $2 of maintainer script $1 on the folder's places.
run_script() {
    /bin/sh -c '. "$1"; gpt_auto="$2"; generators="$3"; masked_generators="$4"; '"$2" \
        sh "$work/$1" "$generators/systemd-gpt-auto-generator" "$generators" "$list"
}
install() { run_script postinst mask_gpt_auto; }
purge() { run_script postrm unmask_generators; }

# The Sandboxes plugin masked the SSH generator first; then the package is
# configured with nothing in the GPT generator's place.
mkdir -p "$generators" "$(dirname "$list")"
ln -s /dev/null "$generators/systemd-ssh-generator"
echo "$generators/systemd-ssh-generator" >"$list"
install
[[ $(readlink "$generators/systemd-gpt-auto-generator") == /dev/null ]] || fail 'the GPT generator is not masked'
grep -qxF "$generators/systemd-ssh-generator" "$list" || fail "the plugin's line was dropped"
grep -qxF "$generators/systemd-gpt-auto-generator" "$list" || fail "the package's line is missing"
# Masked again (the link removed by hand): its line once.
rm "$generators/systemd-gpt-auto-generator"
install
[[ $(grep -cxF "$generators/systemd-gpt-auto-generator" "$list") == 1 ]] || fail 'a line listed twice'
[[ $(wc -l <"$list") == 2 ]] || fail 'the list holds more than the two'

# The purge: both masks go; an administrator's own file in a listed place,
# and a line outside the generators' folder, stay.
printf '#!/bin/sh\n' >"$work/elsewhere"
echo "$work/elsewhere" >>"$list"
rm "$generators/systemd-ssh-generator"
printf '#!/bin/sh\n' >"$generators/systemd-ssh-generator"
purge
[[ ! -e $generators/systemd-gpt-auto-generator && ! -L $generators/systemd-gpt-auto-generator ]] \
    || fail 'the GPT generator stays masked'
[[ -f $generators/systemd-ssh-generator ]] || fail "an administrator's generator was removed"
[[ -f $work/elsewhere ]] || fail 'a file outside the generators was removed'
[[ ! -e $list ]] || fail 'the list stays'
rm "$generators/systemd-ssh-generator"
ln -s /dev/null "$generators/systemd-ssh-generator"
echo "$generators/systemd-ssh-generator" >"$list"
purge
[[ ! -L $generators/systemd-ssh-generator ]] || fail "the plugin's mask stays"
[[ ! -d $generators ]] || fail 'the empty folder stays'

echo 'masked generators: listed beside each other, unmasked on purge'
