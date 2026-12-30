#!/bin/sh
# Downloads third-party test programs and builds them into .test-data/, which is never committed.
# It needs Docker.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DATA="$ROOT/.test-data"
ROCKWRESTLER_COMMIT=b0067a06cddb9bbc9c46ecf0c60a2d572594e581
ARMWRESTLER_COMMIT=9702182be3d3452a1b07e3ae960070837c593ebf
ARM7WRESTLER_COMMIT=05137604887ee1d184ec5c26899782151dca270f
GBE_PLUS_NDS_COMMIT=a0df034a757afc29ff56271cde6d169477b6bdf9
DEVKITARM_IMAGE=devkitpro/devkitarm@sha256:116afba8df8453961de2936ffab20dd441edf4d682856c1ec8b0e53d7ed0bbf5
BLOCKSDS_IMAGE=skylyrac/blocksds@sha256:4ced2213a1b55ea0a0de3cf63e6d63bd8027cc88cfd9c56dca191d4191b02d60

mkdir -p "$DATA"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The DS test ROMs: rockwrestler as built by its author; mic's armwrestler for the ARM9,
# Arisotura's version of it for the ARM7, and gbe-plus-nds-tests, built here.
if [ ! -d "$DATA/nds" ]; then
  if docker info >/dev/null 2>&1; then
    fetch() {
      git -C "$work" init -q "$1"
      git -C "$work/$1" fetch -q --depth 1 "$2" "$3"
      git -C "$work/$1" checkout -q FETCH_HEAD
    }
    fetch rockwrestler https://github.com/RockPolish/rockwrestler.git "$ROCKWRESTLER_COMMIT"
    fetch armwrestler https://github.com/mic-/armwrestler.git "$ARMWRESTLER_COMMIT"
    fetch arm7wrestler https://github.com/Arisotura/arm7wrestler.git "$ARM7WRESTLER_COMMIT"
    fetch gbe-plus https://github.com/shonumi/gbe-plus-nds-tests.git "$GBE_PLUS_NDS_COMMIT"
    mkdir "$work/nds"
    cp "$work/rockwrestler/rockwrestler.nds" "$work/nds/"
    cat > "$work/nds-start.s" <<'EOF'
	.section .text.start, "ax"
	.global _start
_start:
#ifdef STACK
	ldr	sp, =STACK
#endif
	b	main
	.ltorg
EOF
    cat > "$work/nds-build.sh" <<'EOF'
set -eu
PATH=$PATH:/opt/devkitpro/devkitARM/bin:/opt/devkitpro/tools/bin
# Old sources: their own start-up code and makefiles need tools long gone. Only the start is
# different; the ARM9's stack goes where theirs puts it.
build() { # NAME ADDRESS FLAGS SOURCES...
  name=$1 at=$2 flags=$3; shift 3
  arm-none-eabi-gcc -march=armv5te $flags -nostdlib -nostartfiles -Wa,-W -Wl,-Ttext="$at" \
    -x assembler-with-cpp /work/nds-start.s -x assembler "$@" -o /tmp/$name.elf 2>/tmp/$name.log ||
    { cat /tmp/$name.log >&2; exit 1; }
  arm-none-eabi-objcopy -O binary /tmp/$name.elf /tmp/$name.bin
}
rom() { # NAME ARM9 ARM7
  ndstool -c "/work/nds/$1.nds" -9 "/tmp/$2.bin" -r9 0x2000000 -e9 0x2000000 \
    -7 "/tmp/$3.bin" -r7 0x2380000 -e7 0x2380000 >/dev/null
}
cp /work/arm7wrestler/arm7/data/font8x8.pat /work/armwrestler/
cd /work/armwrestler
build aw9 0x2000000 -DSTACK=0x803EC0 armwrestler-ds.asm thumbwrestler-ds.asm
printf '\376\377\377\352' > /tmp/idle.bin
rom armwrestler aw9 idle
# Its ARM9 side copies the picture in a loop; what it waits for in between never comes without
# an interrupt handler, which the old libnds set up.
sed -i '/swi #0x50000/d' /work/arm7wrestler/arm9/source/armwrestler-arm9.s
cd /work/arm7wrestler/arm7/source
build a7w9 0x2000000 -DSTACK=0x803EC0 ../../arm9/source/armwrestler-arm9.s
build a7w7 0x2380000 "" armwrestler-ds.s thumbwrestler-ds.s
rom arm7wrestler a7w9 a7w7
# Two functions of the Timer test are there twice, the second time never used.
cd /work/gbe-plus/src/ARM9
sed -i '168,212d' Timer/source/common.s
for test in DMA IRQ Math Memory THUMB Timer; do
  (cd $test && make) >/tmp/make.log 2>&1 || { cat /tmp/make.log >&2; exit 1; }
  cp $test/$test.nds /work/nds/gbe-plus-$test.nds
done
EOF
    docker run --rm -v "$work:/work" "$DEVKITARM_IMAGE" \
      sh -c "bash /work/nds-build.sh; built=\$?; chown -R $(id -u):$(id -g) /work; exit \$built"
    mv "$work/nds" "$DATA/nds"
  else
    echo "skipped the DS test ROMs: building them needs Docker running" >&2
  fi
fi

# BlocksDS's samples of its wireless library, in which one console is the host of others.
if [ ! -d "$DATA/nds-wireless" ]; then
  if docker info >/dev/null 2>&1; then
    mkdir "$work/nds-wireless"
    cat > "$work/nds-wireless.sh" <<'EOF'
set -eu
cp -r /opt/wonderful/thirdparty/blocksds/core/examples/dswifi /tmp/dswifi
for sample in local_multiplayer multiplayer_packets; do
  cd "/tmp/dswifi/$sample"
  make BLOCKSDS=/opt/wonderful/thirdparty/blocksds/core >/tmp/make.log 2>&1 ||
    { cat /tmp/make.log >&2; exit 1; }
  cp ./*.nds "/work/nds-wireless/$sample.nds"
done
EOF
    docker run --rm -v "$work:/work" "$BLOCKSDS_IMAGE" \
      sh -c "bash /work/nds-wireless.sh; built=\$?; chown -R $(id -u):$(id -g) /work; exit \$built"
    mv "$work/nds-wireless" "$DATA/nds-wireless"
  else
    echo "skipped the DS wireless samples: building them needs Docker running" >&2
  fi
fi
