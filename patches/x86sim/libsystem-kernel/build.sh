#!/usr/bin/env bash
# Builds the code 0053-libsystem-kernel-run-loops-without-calls.py puts into Darling's libsystem_kernel.dylib:
# mach_sq.c, with the shared queues' own code from the server's (patched) sources, for the addresses in block.lds.
#
#   build.sh SERVER_SOURCE OUT
#
# scripts/patch-x86sim.sh runs it when it has built the server: the two go together. It needs clang and binutils.
# Under x86Sim's license, GPL-3.0-or-later, like the patches here.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
server=${1:?usage: build.sh SERVER_SOURCE OUT}
out=${2:?usage: build.sh SERVER_SOURCE OUT}
clang=${CLANG:-clang}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

"$clang" --target=x86_64-linux-gnu -c -o "$work/entry.o" "$here/entry.S"
# There is room for 14,724 bytes. A compiler that needs more with -Os may not with -Oz
for size in -Os -Oz; do
	"$clang" --target=x86_64-linux-gnu -std=gnu11 "$size" -Wall -Wextra -Wno-unused-parameter -ffreestanding \
		-fno-stack-protector -fPIC -fvisibility=hidden -fno-jump-tables -fno-asynchronous-unwind-tables \
		-fno-omit-frame-pointer -ffunction-sections -I"$server/include" -I"$server/sq" \
		-c -o "$work/mach_sq.o" "$here/mach_sq.c"
	# for two places in memory: the library moves, so the code must be the same for both
	for slide in 0 0x10000000; do
		ld -m elf_x86_64 -static --gc-sections --defsym=SLIDE="$slide" -T "$here/block.lds" -e mach_sq_msg \
			-o "$work/$slide.elf" "$work/entry.o" "$work/mach_sq.o" 2>"$work/log" || continue 2
		objcopy -O binary -j .block "$work/$slide.elf" "$work/$slide.bin"
	done
	cmp "$work/0.bin" "$work/0x10000000.bin"
	mv "$work/0.bin" "$out"
	chmod 644 "$out"
	exit 0
done
cat "$work/log" >&2
exit 1
