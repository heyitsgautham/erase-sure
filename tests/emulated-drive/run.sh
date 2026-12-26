#!/bin/bash
# PURGE tests with the real nvme-cli and hdparm against an emulated drive.
#
#   tests/emulated-drive/run.sh                          builds the image and runs every case
#   BASE=debian:sid-slim tests/emulated-drive/run.sh     same, with that distro's tools
#
# The container may only open loop devices (major 7), so it cannot reach a real disk.
set -euo pipefail

if [ "${1:-}" != --inside ]; then
    cd "$(dirname "$0")/../.."
    docker build -q --build-arg BASE="${BASE:-ubuntu:24.04}" -f tests/emulated-drive/Dockerfile -t securewipe-emulated-drive . >/dev/null
    exec docker run --rm --cap-add SYS_ADMIN --security-opt apparmor=unconfined \
        --device-cgroup-rule 'b 7:* rmw' --device-cgroup-rule 'c 10:237 rmw' \
        securewipe-emulated-drive
fi

export EMU_STATE=/tmp/state EMU_LOG=/tmp/log SECUREWIPE_DANGER=1 SECUREWIPE_CONFIRM_TOKEN='CONFIRM WIPE'
failures=0
[ -e /dev/loop-control ] || mknod /dev/loop-control c 10 237
for i in $(seq 0 63); do [ -e "/dev/loop$i" ] || mknod "/dev/loop$i" b 7 "$i"; done

# purge <name> <device> <expected method, or "refused"> <expected drive log> [VAR=value ...]
purge() {
    local name=$1 device=$2 want=$3 want_log=$4 loop out method log left problem=
    shift 4
    rm -f "$EMU_STATE" "$EMU_LOG" "$device"
    touch "$EMU_LOG"
    { yes SECRET-DATA || true; } | head -c 4194304 >/tmp/disk.img
    loop=$(losetup --find --show /tmp/disk.img)
    mknod "$device" b 7 "${loop#/dev/loop}"

    if [ "${HOLD:-}" ]; then
        perl -e 'sysopen(F, $ARGV[0], 0200) or die; sleep 60' "$device" &
        sleep 1
    fi
    out=$(env "$@" PATH="/emu:$PATH" securewipe wipe --device "$device" --policy PURGE \
        --danger-allow-wipe 2>&1) && method=$(sed -n 's/^Method used: //p' <<<"$out") || method=refused
    if [ "${HOLD:-}" ]; then kill $!; wait $! 2>/dev/null || true; fi

    log=$(paste -sd, "$EMU_LOG")
    left=$(grep -ac SECRET-DATA "$device" || true)
    [ "$method" = "$want" ] || problem="method was $method"
    [ "$log" = "$want_log" ] || problem="$problem drive saw [$log]"
    if [ "$want" = refused ]; then
        [ "$left" -gt 0 ] || problem="$problem data was overwritten"
    else
        [ "$left" = 0 ] || problem="$problem $left lines of data left"
    fi
    losetup -d "$loop"
    if [ "$problem" ]; then
        failures=$((failures + 1))
        printf 'FAIL  %s: %s\n' "$name" "$problem"
        grep -vE '^[{} ]|^$' <<<"$out" | tail -5
        grep -oE '"(command|reason)":"[^"]*"(,"exit_code":-?[0-9]+)?' <<<"$out" || true
    else
        printf 'ok    %s (%s)\n' "$name" "$method"
    fi
}

nvme version | head -1
hdparm -V
n=/dev/nvme0n1 s=/dev/sda
NVME=(EMU_LSBLK='disk nvme' EMU_NAMESPACES=1)
SATA=(EMU_LSBLK='disk sata')

purge 'NVMe block erase' $n nvme_sanitize_block_erase 'nvme sanitize block,media erased' "${NVME[@]}" EMU_SANICAP=3
purge 'NVMe crypto erase' $n nvme_sanitize_crypto_erase 'nvme sanitize crypto,media erased' "${NVME[@]}" EMU_SANICAP=1
purge 'NVMe without sanitize' $n overwrite '' "${NVME[@]}" EMU_SANICAP=0
purge 'NVMe with two namespaces' $n overwrite '' "${NVME[@]}" EMU_SANICAP=3 EMU_NAMESPACES=2
purge 'NVMe sanitize fails' $n overwrite 'nvme sanitize block,nvme exit failure mode' "${NVME[@]}" EMU_SANICAP=3 EMU_SANITIZE_FAILS=1
purge 'SATA block erase' $s ata_sanitize_block_erase 'ata sanitize block,media erased' "${SATA[@]}" EMU_ATA_SANITIZE=0xb000
purge 'SATA crypto scramble' $s ata_sanitize_crypto_scramble 'ata sanitize crypto,media erased' "${SATA[@]}" EMU_ATA_SANITIZE=0x3000
purge 'SATA sanitize fails' $s refused 'ata sanitize block' "${SATA[@]}" EMU_ATA_SANITIZE=0xb000 EMU_SANITIZE_FAILS=1
purge 'SATA enhanced security erase' $s ata_security_erase_enhanced 'ata password set,ata security erase enhanced,media erased' "${SATA[@]}" EMU_ATA_SECURITY=1
purge 'SATA security erase fails' $s overwrite 'ata password set,ata password removed' "${SATA[@]}" EMU_ATA_SECURITY=1 EMU_ERASE_FAILS=1
purge 'SATA security frozen' $s overwrite '' "${SATA[@]}" EMU_ATA_SECURITY=1 EMU_FROZEN=1
purge 'USB drive' $s overwrite '' EMU_LSBLK='disk usb' EMU_ATA_SANITIZE=0xb000
purge 'partition' /dev/nvme0n1p1 overwrite '' EMU_LSBLK='part nvme' EMU_NAMESPACES=1 EMU_SANICAP=3
purge 'NVMe lies about erasing' $n refused 'nvme sanitize block' "${NVME[@]}" EMU_SANICAP=3 EMU_LIES=1
purge 'SATA lies about erasing' $s refused 'ata password set,ata security erase enhanced' "${SATA[@]}" EMU_ATA_SECURITY=1 EMU_LIES=1
HOLD=1 purge 'drive still in use' $n refused '' "${NVME[@]}" EMU_SANICAP=3

[ "$failures" = 0 ] || { echo "$failures failed"; exit 1; }
