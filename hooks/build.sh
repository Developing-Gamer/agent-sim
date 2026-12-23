#!/usr/bin/env bash
# Build agent-sim's hooks into hooks/prebuilt/:
#
#   hooks/build.sh
#
# On a Mac with Xcode's command line tools (no iOS SDK needed), the libraries the phone's own processes load: compiled
# for arm64 macOS, retagged as iOS simulator, ad-hoc signed. The test app bench/snapshot measures on is built the same
# way, into bench/fixture/prebuilt/. On x86-64 Linux with a C compiler and the Vulkan headers (libvulkan-dev), the
# Vulkan layer mtlvk loads.
set -Eeuo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
mkdir -p prebuilt
if [ "$(uname -s)" = Linux ]; then
	out=prebuilt/libagentsim-vkwait.so
	${CC:-cc} -O2 -Wall -Wextra -fPIC -shared -fvisibility=hidden -Wl,-s -o "$out" vkwait.c
	echo "built $out"
	exit 0
fi
SDK=${SDKROOT:-$(xcrun --sdk macosx --show-sdk-path)}
for src in springboard.c ax.c frames.c; do
	out=prebuilt/libagentsim-${src%.c}.dylib
	lib=-lobjc
	[ "$src" = frames.c ] && lib=SimFramebufferClient.tbd
	clang -arch arm64 -isysroot "$SDK" -mmacosx-version-min=14.0 -O2 -Wall -fblocks \
		-dynamiclib -install_name "@rpath/${out##*/}" $lib -o "$out" "$src"
	python3 retag.py "$out"
	codesign -f -s - "$out" 2>/dev/null
	echo "built $out"
done

# The app names iOS's frameworks by the paths they have in the simulator (macOS keeps its own elsewhere), through stubs
# that hold nothing but the path; dyld finds the symbols in them as it loads the app.
stubs=$(mktemp -d)
trap 'rm -rf "$stubs"' EXIT
libs=()
for lib in CoreFoundation Foundation UIKit; do
	printf '%s\n' '--- !tapi-tbd' 'tbd-version: 4' 'targets: [ arm64-macos ]' \
		"install-name: '/System/Library/Frameworks/$lib.framework/$lib'" ... >"$stubs/$lib.tbd"
	libs+=("-Wl,-needed_library,$stubs/$lib.tbd")
done
out=../bench/fixture/prebuilt/fixture
mkdir -p "${out%/*}"
clang -arch arm64 -isysroot "$SDK" -mmacosx-version-min=14.0 -O2 -Wall -fobjc-arc \
	-c -o "$stubs/fixture.o" ../bench/fixture/fixture.m
clang -arch arm64 -isysroot "$SDK" -mmacosx-version-min=14.0 -Wl,-undefined,dynamic_lookup "${libs[@]}" -lobjc \
	-o "$out" "$stubs/fixture.o"
python3 retag.py "$out" 18.0  # an app for iOS 18: at this phone's own size, and with no scene manifest needed
codesign -f -s - "$out" 2>/dev/null
echo "built ${out#../}"
