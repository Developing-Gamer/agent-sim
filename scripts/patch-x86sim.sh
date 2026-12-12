#!/usr/bin/env bash
# Rebuild x86Sim's ARM translator (libarm64jit.so) and Darling's server (darlingserver) with the fixes in patches/x86sim
# and install them into the unpacked x86Sim. Re-runnable; each original is kept next to it as <name>.orig.
#
#   scripts/patch-x86sim.sh           build and install
#   scripts/patch-x86sim.sh restore   put x86Sim's own files back
#
# The patches change x86Sim source and are under x86Sim's license (GPL-3.0-or-later). A patch named
# NNNN-darlingserver-*.patch applies to Darling's server (external/darling/src/external/darlingserver in x86Sim's
# tree); the others to x86Sim itself. The translator build fetches x86Sim's tagged source and dynarmic from GitHub,
# needs about 2 GB and takes 5-10 minutes. The server build fetches x86Sim's Darling with its submodules (about 6 GB)
# and builds only darlingserver from it (10-20 minutes the first time).
set -Eeuo pipefail

X86SIM_VERSION=${X86SIM_VERSION:-0.8.1}
ROOT=${AGENT_SIM_HOME:-$HOME/.local/share/agent-sim}
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PATCHES=$HERE/../patches/x86sim
SRC=$ROOT/src/x86sim-$X86SIM_VERSION
BUILD=$ROOT/build/arm64jit-$X86SIM_VERSION
DBUILD=$ROOT/build/darling-$X86SIM_VERSION
DATA=${X86SIM_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}
DS_SRC=$SRC/external/darling/src/external/darlingserver
mapfile -t JIT_PATCHES < <(find "$PATCHES" -maxdepth 1 -name '[0-9][0-9][0-9][0-9]-*.patch' ! -name '*-darlingserver-*' \
	! -name '*-cli-*' | sort)
mapfile -t DS_PATCHES < <(find "$PATCHES" -maxdepth 1 -name '[0-9][0-9][0-9][0-9]-darlingserver-*.patch' | sort)
# x86Sim's own scripts (cli/ in its tree), patched where they are installed
mapfile -t CLI_PATCHES < <(find "$PATCHES" -maxdepth 1 -name '[0-9][0-9][0-9][0-9]-cli-*.patch' | sort)
# the dynarmic commit the translator builds against, when the patches need a newer one than the release's
DYNARMIC=$(cat "$PATCHES/dynarmic.commit" 2>/dev/null || true)
# the unpacked AppImage, the copy x86Sim installs under its data directory on first run (userns mode), and the
# root-owned system-mode install under /opt/x86sim (the one phones load when it exists, unless
# X86SIM_DARLING_MODE=userns: then it is unused, and patching it would only ask for root)
mapfile -t LIBS < <(find "$ROOT/x86sim-$X86SIM_VERSION" "$DATA"/app/"$X86SIM_VERSION"* -name libarm64jit.so \
	-path '*libexec/darling*' 2>/dev/null)
mapfile -t SERVERS < <(find "$ROOT/x86sim-$X86SIM_VERSION" "$DATA"/app/"$X86SIM_VERSION"* -name darlingserver -type f \
	-path '*darling/bin/*' 2>/dev/null)
OPT=$(readlink -f /opt/x86sim/darling 2>/dev/null || true)
if [ "${X86SIM_DARLING_MODE:-auto}" != userns ] && [ -n "$OPT" ]; then
	[ -f "$OPT/libexec/darling/usr/libexec/darling/libarm64jit.so" ] && LIBS+=("$OPT/libexec/darling/usr/libexec/darling/libarm64jit.so")
	[ -f "$OPT/bin/darlingserver" ] && SERVERS+=("$OPT/bin/darlingserver")
fi
[ ${#LIBS[@]} -gt 0 ] || { echo "patch-x86sim.sh: x86Sim $X86SIM_VERSION is not installed; run scripts/setup-vm.sh" >&2; exit 1; }

# Copies $1 over each of the files after it, keeping the original as <file>.orig. Replaced by rename: running phones
# keep what they loaded until they restart.
install_over() {
	local new=$1 f sudo_
	shift
	for f in "$@"; do
		sudo_=""
		[ -w "$(dirname "$f")" ] || sudo_="sudo"
		[ -e "$f.orig" ] || $sudo_ cp -p "$f" "$f.orig"
		$sudo_ cp "$new" "$f.new" && $sudo_ chmod --reference="$f.orig" "$f.new" && $sudo_ mv -f "$f.new" "$f"
		echo "patch-x86sim.sh: installed the patched $(basename "$f") in $f"
	done
}
restore() {
	local f sudo_
	for f in "$@"; do
		sudo_=""
		[ -w "$(dirname "$f")" ] || sudo_="sudo"
		if [ -e "$f.orig" ]; then $sudo_ cp -p "$f.orig" "$f.new" && $sudo_ mv -f "$f.new" "$f"; fi
		$sudo_ rm -f "$f.patches"
	done
	return 0
}
# Records next to each file which patches it holds (the sha of the patch files; also when none applied): a copy of
# x86Sim restored from a cache (agent-sim's GitHub Action) carries it, and nothing is rebuilt
mark() {
	local sha=$1 f sudo_
	shift
	for f in "$@"; do
		sudo_=""
		[ -w "$(dirname "$f")" ] || sudo_="sudo"
		echo "$sha" | $sudo_ tee "$f.patches" >/dev/null
	done
}
marked() {
	local sha=$1 f
	shift
	for f in "$@"; do [ "$(cat "$f.patches" 2>/dev/null)" = "$sha" ] || return 1; done
}

if [ "${1:-}" = restore ]; then
	restore "${LIBS[@]}"
	restore "${SERVERS[@]}"
	for p in "${CLI_PATCHES[@]}"; do
		for root in "$ROOT/x86sim-$X86SIM_VERSION/usr/share/x86sim/payload" "$DATA"/app/"$X86SIM_VERSION"*; do
			[ -d "$root/cli" ] || continue
			patch -s -p1 -d "$root" --dry-run -R -f <"$p" >/dev/null 2>&1 &&
				patch -s -p1 -d "$root" -R -f --no-backup-if-mismatch <"$p" >/dev/null
		done
	done
	exit 0
fi

sha_of() { [ $# -eq 0 ] || cat "$@" | sha256sum | cut -d' ' -f1; }

# --- x86Sim's scripts: patched in place in each installed copy (the AppImage's payload and x86Sim's data directory).
# Cheap and idempotent, so done on every run, before the builds' early exit.
for p in "${CLI_PATCHES[@]}"; do
	for root in "$ROOT/x86sim-$X86SIM_VERSION/usr/share/x86sim/payload" "$DATA"/app/"$X86SIM_VERSION"*; do
		[ -d "$root/cli" ] || continue
		if patch -s -p1 -d "$root" --dry-run -f <"$p" >/dev/null 2>&1; then
			patch -s -p1 -d "$root" -f --no-backup-if-mismatch <"$p" >/dev/null && echo "patch-x86sim.sh: $(basename "$p") in $root"
		elif ! patch -s -p1 -d "$root" --dry-run -R -f <"$p" >/dev/null 2>&1; then
			echo "patch-x86sim.sh: $(basename "$p") does not apply to $root (that script changed); skipping it" >&2
		fi
	done
done

JIT_SHA=$(sha_of "${JIT_PATCHES[@]}" ${DYNARMIC:+"$PATCHES/dynarmic.commit"})
DS_SHA=$(sha_of "${DS_PATCHES[@]}")
if marked "$JIT_SHA" "${LIBS[@]}" && marked "$DS_SHA" "${SERVERS[@]}"; then
	echo "patch-x86sim.sh: the patched translator and server are already installed"
	exit 0
fi

have_build_packages() {
	for bin in clang clang++ cmake ninja git; do
		command -v "$bin" >/dev/null || return 1
	done
	[ -d /usr/include/boost ] || return 1
	# Darling's own build (darlingserver): its MIG needs bison and flex, its configure these libraries' headers
	[ ${#DS_PATCHES[@]} -eq 0 ] || { command -v bison >/dev/null && command -v flex >/dev/null &&
		[ -f /usr/include/fuse.h ] && [ -f /usr/include/libxml2/libxml/parser.h ] && [ -f /usr/include/openssl/ssl.h ] &&
		[ -f /usr/include/sys/capability.h ]; }
}

if ! have_build_packages; then
	if command -v apt-get >/dev/null; then
		sudo DEBIAN_FRONTEND=noninteractive apt-get install -yqq clang cmake ninja-build git libboost-dev >/dev/null
		# Darling's configure checks for every library its components use, though darlingserver needs few of them
		[ ${#DS_PATCHES[@]} -eq 0 ] || sudo DEBIAN_FRONTEND=noninteractive apt-get install -yqq --no-install-recommends \
			bison flex pkg-config libfuse-dev libudev-dev libcairo2-dev libgl1-mesa-dev libglu1-mesa-dev libtiff5-dev \
			libfreetype-dev libelf-dev libxml2-dev libegl1-mesa-dev libfontconfig1-dev libbsd-dev libxrandr-dev \
			libxcursor-dev libxi-dev libgif-dev libavutil-dev libpulse-dev libavformat-dev libavcodec-dev libswresample-dev \
			libdbus-1-dev libxkbfile-dev libssl-dev libcap-dev libvulkan-dev llvm-dev libclang-dev lld >/dev/null
	elif command -v pacman >/dev/null; then
		sudo pacman -S --needed --noconfirm clang cmake ninja git boost >/dev/null
	elif command -v dnf >/dev/null; then
		sudo dnf install -y -q clang cmake ninja-build git boost-devel >/dev/null
	else
		echo "patch-x86sim.sh: install clang, cmake, ninja, git and boost headers first" >&2
		exit 1
	fi
fi
if [ ! -d "$SRC/.git" ]; then
	git clone -q --depth 1 --branch "v$X86SIM_VERSION" https://github.com/x86sim/x86sim.git "$SRC"
fi
git -C "$SRC" checkout -q -- .
# x86Sim's submodule URLs are SSH; the same repositories over HTTPS need no GitHub key
https() { git -C "$1" config "submodule.$2.url" "https://github.com/x86sim/$3.git"; }

# Applies each patch of $2.. in the git checkout $1 on its own. One that this x86Sim release already contains, or that
# no longer matches because that code changed, is skipped with a note, so setup keeps working on newer releases.
# Prints how many applied.
apply_patches() {
	local dir=$1 p name n=0
	shift
	for p in "$@"; do
		name=$(basename "$p")
		if git -C "$dir" apply --check "$p" 2>/dev/null; then
			git -C "$dir" apply "$p"
			n=$((n + 1))
		elif git -C "$dir" apply --check --reverse "$p" 2>/dev/null; then
			echo "patch-x86sim.sh: x86Sim $X86SIM_VERSION already includes $name; skipping it" >&2
		else
			echo "patch-x86sim.sh: $name does not apply to x86Sim $X86SIM_VERSION (that code changed); skipping it." \
				"See patches/x86sim/README.md" >&2
		fi
	done
	echo "$n"
}

# --- the translator ---
if [ ${#JIT_PATCHES[@]} -gt 0 ]; then
	applied=$(apply_patches "$SRC" "${JIT_PATCHES[@]}")
	if [ "$applied" = 0 ]; then
		echo "patch-x86sim.sh: x86Sim $X86SIM_VERSION needs none of agent-sim's translator fixes; using its own translator"
		restore "${LIBS[@]}"
	else
		# the translator builds against dynarmic
		if [ ! -f "$SRC/external/dynarmic/CMakeLists.txt" ]; then
			https "$SRC" external/dynarmic dynarmic
			git -C "$SRC" submodule -q update --init --depth 1 external/dynarmic
			git -C "$SRC/external/dynarmic" submodule -q update --init --recursive --depth 1
		fi
		if [ -n "$DYNARMIC" ] && [ "$(git -C "$SRC/external/dynarmic" rev-parse HEAD)" != "$DYNARMIC" ]; then
			git -C "$SRC/external/dynarmic" fetch -q --depth 1 origin "$DYNARMIC"
			git -C "$SRC/external/dynarmic" checkout -q "$DYNARMIC"
			git -C "$SRC/external/dynarmic" submodule -q update --init --recursive --depth 1
		fi
		[ -f "$BUILD/build.ninja" ] || cmake -S "$SRC/linux/arm64jit" -B "$BUILD" -G Ninja -DCMAKE_BUILD_TYPE=Release \
			-DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ >/dev/null
		nice ninja -C "$BUILD" -j"$(nproc)" arm64jit >/dev/null
		install_over "$BUILD/libarm64jit.so" "${LIBS[@]}"
	fi
	mark "$JIT_SHA" "${LIBS[@]}"
fi

# --- Darling's server ---
if [ ${#DS_PATCHES[@]} -gt 0 ]; then
	if [ ${#SERVERS[@]} -eq 0 ]; then
		echo "patch-x86sim.sh: no darlingserver in this x86Sim install; skipping the server's fixes" >&2
		exit 0
	fi
	if [ ! -f "$DS_SRC/CMakeLists.txt" ]; then
		echo "patch-x86sim.sh: fetching x86Sim's Darling (about 6 GB)"
		https "$SRC" external/darling darling
		git -C "$SRC" submodule -q update --init --depth 1 external/darling
		# Darling's own submodules have SSH URLs too
		git -C "$SRC/external/darling" -c url."https://github.com/".insteadOf=git@github.com: \
			submodule -q update --init --recursive --depth 1 -j 8
	fi
	git -C "$DS_SRC" checkout -q -- .
	applied=$(apply_patches "$DS_SRC" "${DS_PATCHES[@]}")
	mkdir -p "$DBUILD"
	if [ "$applied" = 0 ]; then
		echo "patch-x86sim.sh: x86Sim $X86SIM_VERSION needs none of agent-sim's server fixes; using its own darlingserver"
		restore "${SERVERS[@]}"
	else
		# configured as x86Sim's release build configures Darling (less its Objective-C flag, which the distribution's
		# clang may lack and darlingserver, C and C++, does not use); only the darlingserver target is built
		[ -f "$DBUILD/build.ninja" ] || cmake -S "$SRC/external/darling" -B "$DBUILD" -G Ninja \
			-DCMAKE_BUILD_TYPE=RelWithDebInfo -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ \
			-DCMAKE_INSTALL_PREFIX=/opt/x86sim/darling -DTARGET_i386=OFF -DCOMPONENTS=stock -DENABLE_METAL=OFF \
			>"$DBUILD/configure.log" 2>&1 ||
			{ tail -20 "$DBUILD/configure.log" >&2; exit 1; }
		nice ninja -C "$DBUILD" -j"$(nproc)" darlingserver >"$DBUILD/build.log" 2>&1 ||
			{ grep -E 'FAILED|error:' "$DBUILD/build.log" | head -20 >&2; exit 1; }
		install_over "$DBUILD/src/external/darlingserver/darlingserver" "${SERVERS[@]}"
	fi
	mark "$DS_SHA" "${SERVERS[@]}"
fi
