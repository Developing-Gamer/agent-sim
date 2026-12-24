#!/usr/bin/env bash
# Rebuild x86Sim's ARM translator (libarm64jit.so) and Darling's server (darlingserver) with the fixes in patches/x86sim
# and install them into the unpacked x86Sim. Re-runnable; each original is kept next to it as <name>.orig.
#
#   scripts/patch-x86sim.sh            install them: the ones the release carries, else built here
#   scripts/patch-x86sim.sh restore    put x86Sim's own files back
#   scripts/patch-x86sim.sh dist DIR   build both for a release into DIR, with an archive of their source; needs no
#                                      x86Sim installed (.github/workflows/release.yml runs it)
#
# A release has both files in prebuilt/. They are used when they hold exactly the patches here and find their libraries
# on this machine. In a git checkout, or with patches of your own, both are built from source.
#
# The patches change x86Sim source and are under x86Sim's license (GPL-3.0-or-later). A patch named
# NNNN-darlingserver-*.patch applies to Darling's server (external/darling/src/external/darlingserver in x86Sim's
# tree), one named NNNN-dynarmic-*.patch to the translator's code generator (external/dynarmic, at dynarmic.commit);
# the others to x86Sim itself. NNNN-libsystem-kernel-*.py are scripts that edit the installed copies of a library,
# because building that one takes all of Darling. One of them puts in code that goes with the server: it is built with
# the server (from patches/x86sim/libsystem-kernel) and kept beside it, as darlingserver.client. The translator build
# fetches x86Sim's tagged source and dynarmic from GitHub and needs about 2 GB; the server build fetches the few parts
# of x86Sim's Darling it uses (about 70 MB) and builds them with patches/x86sim/darlingserver. On 8 cores of a Zen 5
# server the two take about two minutes.
#
# code-order-*.gz is the order in which the pre-translated image holds iOS's code. It goes beside the translator, which
# makes the image.
#
# Everything comes from public repositories: no GitHub account or key is used, and git never asks for one.
set -Eeuo pipefail
# a repository that is gone answers like a private one, and git would stop setup to ask for a username
export GIT_TERMINAL_PROMPT=0

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$HERE/x86sim-version.sh"
. "$HERE/apt.sh"
X86SIM_VERSION=${X86SIM_VERSION:-$X86SIM_DEFAULT}
ROOT=${AGENT_SIM_HOME:-$HOME/.local/share/agent-sim}
PATCHES=$HERE/../patches/x86sim
SRC=$ROOT/src/x86sim-$X86SIM_VERSION
BUILD=$ROOT/build/arm64jit-$X86SIM_VERSION
DBUILD=$ROOT/build/darlingserver-$X86SIM_VERSION
DATA=${X86SIM_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}
DS_SRC=$SRC/external/darling/src/external/darlingserver
mapfile -t JIT_PATCHES < <(find "$PATCHES" -maxdepth 1 -name '[0-9][0-9][0-9][0-9]-*.patch' ! -name '*-darlingserver-*' \
	! -name '*-dynarmic-*' ! -name '*-cli-*' | sort)
mapfile -t DYN_PATCHES < <(find "$PATCHES" -maxdepth 1 -name '[0-9][0-9][0-9][0-9]-dynarmic-*.patch' | sort)
mapfile -t DS_PATCHES < <(find "$PATCHES" -maxdepth 1 -name '[0-9][0-9][0-9][0-9]-darlingserver-*.patch' | sort)
# x86Sim's own scripts (cli/ in its tree), patched where they are installed
mapfile -t CLI_PATCHES < <(find "$PATCHES" -maxdepth 1 -name '[0-9][0-9][0-9][0-9]-cli-*.patch' | sort)
mapfile -t KERNEL_EDITS < <(find "$PATCHES" -maxdepth 1 -name '[0-9][0-9][0-9][0-9]-libsystem-kernel-*.py' | sort)
CODE_ORDER=$PATCHES/code-order-24B8117.gz
# the dynarmic commit the translator builds against, when the patches need a newer one than the release's
DYNARMIC=$(cat "$PATCHES/dynarmic.commit" 2>/dev/null || true)
# the unpacked AppImage, the copy x86Sim installs under its data directory on first run (userns mode), and the
# root-owned system-mode install under /opt/x86sim (the one phones load when it exists, unless
# X86SIM_DARLING_MODE=userns: then it is unused, and patching it would only ask for root)
mapfile -t LIBS < <(find "$ROOT/x86sim-$X86SIM_VERSION" "$DATA"/app/"$X86SIM_VERSION"* -name libarm64jit.so \
	-path '*libexec/darling*' 2>/dev/null)
mapfile -t SERVERS < <(find "$ROOT/x86sim-$X86SIM_VERSION" "$DATA"/app/"$X86SIM_VERSION"* -name darlingserver -type f \
	-path '*darling/bin/*' 2>/dev/null)
KERNEL=libexec/darling/usr/lib/system/libsystem_kernel.dylib
mapfile -t KERNELS < <(find "$ROOT/x86sim-$X86SIM_VERSION" "$DATA"/app/"$X86SIM_VERSION"* -path "*/$KERNEL" 2>/dev/null)
OPT=$(readlink -f /opt/x86sim/darling 2>/dev/null || true)
if [ "${X86SIM_DARLING_MODE:-auto}" != userns ] && [ -n "$OPT" ]; then
	[ -f "$OPT/libexec/darling/usr/libexec/darling/libarm64jit.so" ] && LIBS+=("$OPT/libexec/darling/usr/libexec/darling/libarm64jit.so")
	[ -f "$OPT/bin/darlingserver" ] && SERVERS+=("$OPT/bin/darlingserver")
	[ -f "$OPT/$KERNEL" ] && KERNELS+=("$OPT/$KERNEL")
fi
PREBUILT=${AGENT_SIM_PREBUILT:-$HERE/../prebuilt}/x86sim-$X86SIM_VERSION
DIST=
if [ "${1:-}" = dist ]; then
	DIST=${2:?usage: patch-x86sim.sh dist DIR}/x86sim-$X86SIM_VERSION
	mkdir -p "$DIST"
	# an x86Sim installed here stays as it is
	LIBS=() SERVERS=() KERNELS=() CLI_PATCHES=()
elif [ ${#LIBS[@]} -eq 0 ]; then
	echo "patch-x86sim.sh: x86Sim $X86SIM_VERSION is not installed; run scripts/setup-vm.sh" >&2
	exit 1
fi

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
		$sudo_ rm -f "$f.patches" "$f.order" "$f.client"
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

# Puts the patches $@ (none: x86Sim's own scripts again) on the scripts in each installed copy of x86Sim, the AppImage's
# payload and x86Sim's data directory. Each script is made anew from x86Sim's own, which is kept as <file>.orig, and
# replaced by rename when it comes out different from what is there: so a patch can build on the one before it, and be
# another one in the next agent-sim.
patch_scripts() {
	local root work f p i
	local -a files
	mapfile -t files < <(sed -n 's|^+++ b/\([^\t]*\).*|\1|p' /dev/null "${CLI_PATCHES[@]}" | sort -u)
	for root in "$ROOT/x86sim-$X86SIM_VERSION/usr/share/x86sim/payload" "$DATA"/app/"$X86SIM_VERSION"*; do
		[ -d "$root/cli" ] || continue
		work=$(mktemp -d)
		for f in "${files[@]}"; do
			[ -f "$root/$f" ] || continue
			mkdir -p "$work/$(dirname "$f")"
			cp -p "$root/$f" "$work/$f"
			[ ! -e "$root/$f.orig" ] || cp -p "$root/$f.orig" "$work/$f"
		done
		# agent-sim up to 0.3.1 patched them in place and kept no original: its patches are undone first, the last one first
		for ((i = ${#CLI_PATCHES[@]} - 1; i >= 0; i--)); do
			p=${CLI_PATCHES[i]}
			if patch -s -p1 -d "$work" --dry-run -R -f <"$p" >/dev/null 2>&1; then
				patch -s -p1 -d "$work" -R -f --no-backup-if-mismatch <"$p" >/dev/null
			fi
		done
		for f in "${files[@]}"; do
			[ ! -f "$work/$f" ] || [ -e "$root/$f.orig" ] || cp -p "$work/$f" "$root/$f.orig"
		done
		for p in "$@"; do
			if patch -s -p1 -d "$work" --dry-run -f <"$p" >/dev/null 2>&1; then
				patch -s -p1 -d "$work" -f --no-backup-if-mismatch <"$p" >/dev/null
			else
				echo "patch-x86sim.sh: $(basename "$p") does not apply to $root (that script changed); skipping it" >&2
			fi
		done
		for f in "${files[@]}"; do
			if [ -f "$work/$f" ] && ! cmp -s "$work/$f" "$root/$f"; then
				cp -p "$work/$f" "$root/$f.new" && mv -f "$root/$f.new" "$root/$f"
				[ $# -eq 0 ] || echo "patch-x86sim.sh: installed the patched $f in $root"
			fi
		done
		rm -rf "$work"
	done
}

# Makes each copy of libsystem_kernel.dylib from x86Sim's own, with the scripts. One of them (0053) puts in what goes
# with the server in the same copy of x86Sim. A library and a server that do not go together work, but slowly.
edit_kernels() {
	local work f p
	work=$(mktemp -d)
	for f in "${KERNELS[@]}"; do
		cp "$f" "$work/lib"
		[ ! -e "$f.orig" ] || cp "$f.orig" "$work/lib"
		for p in "${KERNEL_EDITS[@]}"; do
			if python3 -I "$p" "$work/lib" "$work/new" "${f%/"$KERNEL"}/bin/darlingserver.client"; then
				mv "$work/new" "$work/lib"
			else
				echo "patch-x86sim.sh: skipping $(basename "$p")" >&2
			fi
		done
		cmp -s "$work/lib" "$f" || install_over "$work/lib" "$f"
	done
	rm -rf "$work"
}

# Installs the server $1 over the copies after it, with $1.client (if there is one) beside each, and the libraries that
# go with it
install_server() {
	local new=$1 f sudo_
	shift
	for f in "$@"; do
		sudo_=""
		[ -w "$(dirname "$f")" ] || sudo_="sudo"
		$sudo_ rm -f "$f.client"
		[ ! -f "$new.client" ] || $sudo_ install -m 644 "$new.client" "$f.client"
	done
	install_over "$new" "$@"
	edit_kernels
	if pgrep -x darlingserver >/dev/null; then
		echo "patch-x86sim.sh: phones that are running keep their old server, and apps they start from now on are slower," \
			"until they are restarted (agent-sim down, agent-sim up)"
	fi
}

# Puts the order of the image's code beside each translator. Without it the image has x86Sim's order, which only runs
# slower, so nothing here stops setup.
install_order() {
	local work f sudo_
	work=$(mktemp)
	if ! gzip -dc "$CODE_ORDER" >"$work"; then
		echo "patch-x86sim.sh: the pre-translated image keeps x86Sim's order of the code"
		rm -f "$work"
		return 0
	fi
	chmod 644 "$work"
	for f in "${LIBS[@]}"; do
		cmp -s "$work" "$f.order" && continue
		sudo_=""
		[ -w "$(dirname "$f")" ] || sudo_="sudo"
		$sudo_ cp "$work" "$f.order.new" && $sudo_ mv -f "$f.order.new" "$f.order"
	done
	rm -f "$work"
}

if [ "${1:-}" = restore ]; then
	restore "${LIBS[@]}"
	restore "${SERVERS[@]}"
	restore "${KERNELS[@]}"
	patch_scripts
	exit 0
fi

sha_of() { [ $# -eq 0 ] || cat "$@" | sha256sum | cut -d' ' -f1; }

# Delivers the built file $1, which holds the patches with the sha $2: over the installed copies after them or, for a
# release, into its directory, without debug information (its symbols stay: x86Sim's pre-translator reads the version of
# the code the translator makes from one of them). $1.client goes with a server that has one.
deliver() {
	local new=$1 sha=$2 to
	shift 2
	if [ -n "$DIST" ]; then
		to=$DIST/$(basename "$new")
		strip --strip-debug -o "$to" "$new"
		[ ! -f "$new.client" ] || cp "$new.client" "$to.client"
		echo "$sha" >"$to.patches"
	elif [ "$(basename "$new")" = darlingserver ]; then
		install_server "$new" "$@"
	else
		install_over "$new" "$@"
	fi
}
# Whether the release's build of $1 holds the patches with the sha $2 and finds its libraries on this machine
prebuilt() {
	local libs
	[ -z "$DIST" ] && [ "$(cat "$PREBUILT/$1.patches" 2>/dev/null)" = "$2" ] || return 1
	libs=$(ldd "$PREBUILT/$1" 2>&1) && ! grep -q 'not found' <<<"$libs"
}

# --- x86Sim's scripts, libsystem_kernel, the image's order. Cheap, so done on every run, before the builds' early exit.
patch_scripts "${CLI_PATCHES[@]}"
edit_kernels
install_order

JIT_SHA=$(sha_of "${JIT_PATCHES[@]}" "${DYN_PATCHES[@]}" ${DYNARMIC:+"$PATCHES/dynarmic.commit"})
DS_SHA=$(sha_of "${DS_PATCHES[@]}" \
	${DS_PATCHES[0]:+"$PATCHES/darlingserver/CMakeLists.txt" "$PATCHES"/libsystem-kernel/*})
if [ -z "$DIST" ] && marked "$JIT_SHA" "${LIBS[@]}" && marked "$DS_SHA" "${SERVERS[@]}"; then
	echo "patch-x86sim.sh: the patched translator and server are already installed"
	exit 0
fi
if prebuilt libarm64jit.so "$JIT_SHA"; then
	install_over "$PREBUILT/libarm64jit.so" "${LIBS[@]}"
	mark "$JIT_SHA" "${LIBS[@]}"
	JIT_PATCHES=()
fi
if [ ${#SERVERS[@]} -gt 0 ] && prebuilt darlingserver "$DS_SHA"; then
	install_server "$PREBUILT/darlingserver" "${SERVERS[@]}"
	mark "$DS_SHA" "${SERVERS[@]}"
	DS_PATCHES=()
fi
[ $((${#JIT_PATCHES[@]} + ${#DS_PATCHES[@]})) -gt 0 ] || exit 0

have_build_packages() {
	for bin in clang clang++ cmake ninja git ld objcopy; do
		command -v "$bin" >/dev/null || return 1
	done
	[ -d /usr/include/boost ] || return 1
	# darlingserver: its MIG needs bison and flex, the server OpenSSL's and libxml2's headers
	[ ${#DS_PATCHES[@]} -eq 0 ] || { command -v bison >/dev/null && command -v flex >/dev/null &&
		[ -f /usr/include/libxml2/libxml/parser.h ] && [ -f /usr/include/openssl/ssl.h ]; }
}

if ! have_build_packages; then
	if command -v apt-get >/dev/null; then
		apt_get update -qq
		apt_get install -yqq --no-install-recommends clang binutils cmake ninja-build git \
			libboost-dev lld bison flex pkg-config libssl-dev libxml2-dev >/dev/null
	elif command -v pacman >/dev/null; then
		sudo pacman -S --needed --noconfirm clang binutils cmake ninja git boost lld bison flex openssl libxml2 >/dev/null
	elif command -v dnf >/dev/null; then
		sudo dnf install -y -q clang binutils cmake ninja-build git boost-devel lld bison flex openssl-devel \
			libxml2-devel >/dev/null
	else
		echo "patch-x86sim.sh: install clang, cmake, ninja, git, bison, flex and the headers of boost, OpenSSL and" \
			"libxml2 first" >&2
		exit 1
	fi
fi
if [ ! -d "$SRC/.git" ]; then
	git -c advice.detachedHead=false clone -q --depth 1 --branch "v$X86SIM_VERSION" \
		https://github.com/x86sim/x86sim.git "$SRC"
fi
# Puts a checkout back to its commit's files: a patch changes some and can add others, which would stop it applying again
pristine() { git -C "$1" checkout -q -- . && git -C "$1" clean -fdq; }
pristine "$SRC"

# Checks out commit $3 of the repository $2 in $1, without its history: only the paths after it when there are any.
fetch_commit() {
	local dir=$1 url=$2 commit=$3
	shift 3
	[ "$(git -C "$dir" rev-parse -q --verify HEAD 2>/dev/null)" = "$commit" ] && return 0
	[ -d "$dir/.git" ] || git init -q "$dir"
	[ $# -eq 0 ] || git -C "$dir" sparse-checkout set --no-cone "$@"
	git -C "$dir" fetch -q --depth 1 --filter=blob:none "$url" "$commit" || return 1
	# the files left out by the filter are fetched on checkout, from this remote
	git -C "$dir" remote add origin "$url" 2>/dev/null || git -C "$dir" remote set-url origin "$url"
	git -C "$dir" config remote.origin.promisor true
	git -C "$dir" config remote.origin.partialclonefilter blob:none
	git -C "$dir" -c advice.detachedHead=false checkout -q -f "$commit"
}
# The commit a checkout's submodule is pinned to
pin() { git -C "$1" ls-tree HEAD "$2" | awk '{ print $3 }'; }

# Applies each patch of $2.. in the git checkout $1 on its own. One that this x86Sim release already contains, or that
# no longer matches because that code changed, is skipped with a note, so a patch never stops setup (but a release has
# them all). Prints how many applied.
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
	[ -z "$DIST" ] || [ "$n" = $# ] || return 1
	echo "$n"
}

# Builds the target $2 in the directory $1 from the sources in $3, configured with the CMake arguments after them. Prints
# only what went wrong.
build() {
	local dir=$1 target=$2 src
	src=$(cd "$3" && pwd -P)
	shift 3
	# one that was configured from another checkout of agent-sim, which may be gone by now, is of no use
	grep -qsxF "CMAKE_HOME_DIRECTORY:INTERNAL=$src" "$dir/CMakeCache.txt" || rm -rf "$dir"
	mkdir -p "$dir"
	[ -f "$dir/build.ninja" ] || cmake -S "$src" -B "$dir" -G Ninja -Wno-dev -DCMAKE_C_COMPILER=clang \
		-DCMAKE_CXX_COMPILER=clang++ "$@" >"$dir/configure.log" 2>&1 || { tail -20 "$dir/configure.log" >&2; return 1; }
	nice ninja -C "$dir" -j"$(nproc)" "$target" >"$dir/build.log" 2>&1 ||
		{ grep -E 'FAILED|error:' "$dir/build.log" | head -20 >&2; return 1; }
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
			git -C "$SRC" config submodule.external/dynarmic.url https://github.com/x86sim/dynarmic.git
			git -C "$SRC" submodule -q update --init --depth 1 external/dynarmic
			git -C "$SRC/external/dynarmic" submodule -q update --init --recursive --depth 1
		fi
		if [ -n "$DYNARMIC" ] && [ "$(git -C "$SRC/external/dynarmic" rev-parse HEAD)" != "$DYNARMIC" ]; then
			git -C "$SRC/external/dynarmic" fetch -q --depth 1 origin "$DYNARMIC"
			git -C "$SRC/external/dynarmic" checkout -q -f "$DYNARMIC"
			git -C "$SRC/external/dynarmic" submodule -q update --init --recursive --depth 1
		fi
		pristine "$SRC/external/dynarmic"
		apply_patches "$SRC/external/dynarmic" "${DYN_PATCHES[@]}" >/dev/null
		build "$BUILD" arm64jit "$SRC/linux/arm64jit" -DCMAKE_BUILD_TYPE=Release
		deliver "$BUILD/libarm64jit.so" "$JIT_SHA" "${LIBS[@]}"
	fi
	mark "$JIT_SHA" "${LIBS[@]}"
fi

# The parts of x86Sim's Darling that darlingserver builds from, at the commits this x86Sim release pins. Darling has
# about 160 submodules and most of the copies x86Sim 0.8.1 names are no longer public, so cloning them all fails; the
# server needs four, and the three that are not its own code are in darlinghq's repositories too.
fetch_darling() {
	local darling=$SRC/external/darling ext=src/external
	local sdk=/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk/usr/include
	fetch_commit "$darling" https://github.com/x86sim/darling.git "$(pin "$SRC" external/darling)" \
		/cmake/ /src/startup/ /src/libsimple/ /src/include/ /basic-headers/ "$sdk/arm/" "$sdk/arm64/" "$sdk/i386/" \
		"$sdk/libkern/" "$sdk/mach/" "$sdk/machine/" "$sdk/sys/"
	fetch_commit "$darling/$ext/darlingserver" https://github.com/x86sim/darlingserver.git \
		"$(pin "$darling" $ext/darlingserver)"
	# MIG, which generates the server's Mach stubs, and the headers MIG is built with
	fetch_commit "$darling/$ext/bootstrap_cmds" https://github.com/darlinghq/darling-bootstrap_cmds.git \
		"$(pin "$darling" $ext/bootstrap_cmds)"
	fetch_commit "$darling/$ext/xnu" https://github.com/darlinghq/darling-xnu.git "$(pin "$darling" $ext/xnu)" \
		/osfmk/mach/ /osfmk/arm/ /osfmk/arm64/ /osfmk/i386/ /osfmk/machine/ /bsd/arm/ /bsd/i386/ /bsd/machine/ \
		/bsd/sys/ /libkern/libkern/
	fetch_commit "$darling/$ext/libpthread" https://github.com/darlinghq/darling-libpthread.git \
		"$(pin "$darling" $ext/libpthread)" /include/
}

# 0052 changes how the server shares message queues with the phone's programs, which libsystem_kernel.dylib has to know
# too: builds what 0053 puts into it from the server's sources, as $1. Where that is not possible (the library of
# another x86Sim, a compiler whose code is too large for its place) the server gets the other patches only.
build_client() {
	local out=$1 f ok=1
	rm -f "$out"
	grep -qsE '^#define DSQ_VERSION +4$' "$DS_SRC/include/darlingserver/mach-sq.h" || return 0
	mkdir -p "$(dirname "$out")"
	"$PATCHES/libsystem-kernel/build.sh" "$DS_SRC" "$out" || ok=0
	for f in "${KERNELS[@]}"; do
		[ ! -e "$f.orig" ] || f=$f.orig
		[ $ok = 0 ] || python3 -I "$PATCHES"/0053-*.py "$f" "$out.library" "$out" || ok=0
	done
	rm -f "$out.library"
	[ $ok = 0 ] || return 0
	[ -z "$DIST" ] || return 1
	echo "patch-x86sim.sh: libsystem_kernel.dylib can't have 0053 here, so the server is built without 0052" >&2
	rm -f "$out"
	pristine "$DS_SRC"
	mapfile -t DS_PATCHES < <(printf '%s\n' "${DS_PATCHES[@]}" | grep -v /0052-)
	apply_patches "$DS_SRC" "${DS_PATCHES[@]}" >/dev/null
}

# --- Darling's server ---
if [ ${#DS_PATCHES[@]} -gt 0 ]; then
	if [ -z "$DIST" ] && [ ${#SERVERS[@]} -eq 0 ]; then
		echo "patch-x86sim.sh: no darlingserver in this x86Sim install; skipping the server's fixes" >&2
		exit 0
	fi
	fetch_darling
	pristine "$DS_SRC"
	applied=$(apply_patches "$DS_SRC" "${DS_PATCHES[@]}")
	if [ "$applied" = 0 ]; then
		echo "patch-x86sim.sh: x86Sim $X86SIM_VERSION needs none of agent-sim's server fixes; using its own darlingserver"
		restore "${SERVERS[@]}"
		edit_kernels
	else
		server=$DBUILD/src/external/darlingserver/darlingserver
		build_client "$DBUILD.client"
		# with the flags and the install prefix of x86Sim's release build of Darling
		build "$DBUILD" darlingserver "$PATCHES/darlingserver" -DDARLING_SRC="$SRC/external/darling" \
			-DCMAKE_BUILD_TYPE=RelWithDebInfo -DCMAKE_INSTALL_PREFIX=/opt/x86sim/darling
		rm -f "$server.client"
		[ ! -f "$DBUILD.client" ] || mv "$DBUILD.client" "$server.client"
		deliver "$server" "$DS_SHA" "${SERVERS[@]}"
	fi
	mark "$DS_SHA" "${SERVERS[@]}"
fi

# --- a release: their source as it was built, patches applied, which the GPL has go with them ---
if [ -n "$DIST" ]; then
	cp "$SRC/LICENSE" "$SRC/NOTICE" "$DIST/"
	cat >"$DIST/README.md" <<-EOF
		x86Sim $X86SIM_VERSION's ARM translator (libarm64jit.so) and Darling's server (darlingserver), built with the patches in
		patches/x86sim. darlingserver.client is code that goes with the server, for Darling's libsystem_kernel.dylib. Like
		x86Sim they are free software under the GNU General Public License, version 3 or later (LICENSE; NOTICE has the parts
		under other licenses). Their source is x86sim-components-source.tar.xz in the same release of agent-sim;
		scripts/patch-x86sim.sh fetches it from x86Sim's repositories, patches and builds it.
	EOF
	tar -C "$ROOT/src" --exclude-vcs -cf - \
		"x86sim-$X86SIM_VERSION"/{LICENSE,NOTICE,linux/arm64jit,external/dynarmic,external/darling} \
		-C "$(readlink -f "$HERE/..")" scripts/patch-x86sim.sh scripts/x86sim-version.sh scripts/apt.sh patches/x86sim |
		xz -T0 >"$DIST/../x86sim-components-source.tar.xz"
	ls -l "$DIST" "$DIST/.."
fi
