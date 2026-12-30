#!/bin/sh
# Builds the stand-in BIOSes, arm9.bin and arm7.bin, which are in the repository so that the core
# builds without an ARM compiler. Needs Python, and Docker for devkitARM. DOCKER is the command to
# run it with, such as "sudo docker". With LISTING set, leaves arm9.lst and arm7.lst too.
#
# Save states keep the CPUs' places inside these images. So once they have been released, a
# rebuild that changes one makes states taken inside it go astray.
set -eu
cd "$(dirname "$0")"
IMAGE=${DEVKITARM_IMAGE:-devkitpro/devkitarm@sha256:116afba8df8453961de2936ffab20dd441edf4d682856c1ec8b0e53d7ed0bbf5}
trap 'rm -f tables.c' EXIT
python3 tables.py > tables.c
# No libgcc: anything the code would take from a library fails the link.
${DOCKER:-docker} run --rm -e LISTING="${LISTING:-}" -v "$PWD:/bios" -w /bios "$IMAGE" sh -euc '
  PATH=$PATH:/opt/devkitpro/devkitARM/bin
  # build name arch base code_end image_end options...
  build() {
    name=$1 arch=$2 base=$3 code_end=$4 image_end=$5
    shift 5
    out=/tmp/$name
    mkdir "$out"
    tables=
    if [ "$name" = arm7 ]; then
      arm-none-eabi-gcc -c -mcpu=arm7tdmi -ffreestanding -Wall -Wextra -Werror tables.c \
        -o "$out/tables.o"
      tables=$out/tables.o
    fi
    arm-none-eabi-gcc "$@" -mthumb-interwork -ffreestanding -nostdlib -fno-strict-aliasing \
      -fno-delete-null-pointer-checks -fno-tree-loop-distribute-patterns -Wall -Wextra -Werror \
      -Wl,--use-blx -Wl,--fatal-warnings -Wl,--no-warn-rwx-segments -Wl,-T,link.ld -Wl,--defsym=base="$base" \
      -Wl,--defsym=code_end="$code_end" \
      entries.S system.S maths.S copies.S unpack.c $tables -o "$out/bios.elf"
    arm-none-eabi-objcopy -O binary "$out/bios.elf" "$out/bios.bin"
    size=$(wc -c < "$out/bios.bin")
    if [ "$size" -gt $((image_end)) ]; then
      echo "$name.bin has $size bytes; it may have $((image_end))" >&2
      exit 1
    fi
    if [ -n "${LISTING:-}" ]; then arm-none-eabi-objdump -d -m $arch "$out/bios.elf" > "$out/bios.lst"; fi
  }
  # An uncached fetch takes the ARM9 as long for two Thumb instructions as for an ARM one.
  build arm9 armv5te 0xFFFF0000 0x1000 0x1000 -DARM9 -mcpu=arm946e-s -mthumb -O2
  # The console shows the ARM7 what is below 0x1204 only from there.
  build arm7 armv4t 0 0x1204 0x4000 -mcpu=arm7tdmi -marm -O2
  for name in arm9 arm7; do
    cp /tmp/$name/bios.bin $name.bin
    chown '"$(id -u):$(id -g)"' $name.bin
    if [ -n "${LISTING:-}" ]; then
      cp /tmp/$name/bios.lst $name.lst
      chown '"$(id -u):$(id -g)"' $name.lst
    fi
  done
'
ls -l arm9.bin arm7.bin
