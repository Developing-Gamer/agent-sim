#!/usr/bin/env bash
# The steps of agent-sim's GitHub Action (action.yml, cleanup/action.yml), as a script so any CI system (GitLab CI,
# CircleCI, a shell on a self-hosted runner) runs the same ones:
#
#   scripts/ci-action.sh install [VERSION]   agent-sim on PATH: `source` builds this checkout (default), `latest` or a
#                                           tag (v0.4.1) downloads a release with install.sh
#   scripts/ci-action.sh cache-paths         the directories worth caching between jobs, one per line, and the key
#   scripts/ci-action.sh prepare             x86Sim, the iOS runtime and the pool's base phone (scripts/setup-vm.sh;
#                                           skips what a restored cache already holds)
#   scripts/ci-action.sh boot N              N phones booted (agent-sim pool up N); prints their names, comma-separated
#   scripts/ci-action.sh collect DIR         each running pool phone's screen, UI snapshot and state into DIR/phones/
#   scripts/ci-action.sh down                stop every pool phone
#
# Environment: X86SIM_VERSION, RUNTIME_BUILD, FIDELITY (as setup-vm.sh reads them), AGENT_SIM_HOME, X86SIM_DATA. In a
# GitHub Actions job, GITHUB_PATH, GITHUB_ENV and GITHUB_OUTPUT are written too.
set -Eeuo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SRC=$(cd "$HERE/.." && pwd)
. "$HERE/x86sim-version.sh"
X86SIM_VERSION=${X86SIM_VERSION:-$X86SIM_DEFAULT}
RUNTIME_BUILD=${RUNTIME_BUILD:-24B8117}
FIDELITY=${FIDELITY:-fast}
ROOT=${AGENT_SIM_HOME:-$HOME/.local/share/agent-sim}
DATA=${X86SIM_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}
CACHE=${X86SIM_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/x86sim}
BIN=${AGENT_SIM_BIN:-$HOME/.local/bin}

say() { printf '==> %s\n' "$*"; }
die() { printf 'ci-action.sh: %s\n' "$*" >&2; exit 1; }
# name=value into the job's outputs, when there is a job
output() { [ -z "${GITHUB_OUTPUT:-}" ] || printf '%s=%s\n' "$1" "$2" >>"$GITHUB_OUTPUT"; }

case ${1:-} in
install)
	version=${2:-source}
	mkdir -p "$BIN"
	if [ "$version" = source ]; then
		command -v cargo >/dev/null || die "building from source needs Rust (rustup); or install a release: version latest"
		say "Building agent-sim from $SRC"
		(cd "$SRC" && cargo build --release --locked)
		ln -sf "$SRC/target/release/agent-sim" "$BIN/agent-sim"
	else
		AGENT_SIM_VERSION=$version AGENT_SIM_BIN=$BIN "$SRC/install.sh"
	fi
	[ -z "${GITHUB_PATH:-}" ] || echo "$BIN" >>"$GITHUB_PATH"
	"$BIN/agent-sim" --version
	;;
cache-paths)
	# The iOS runtime (Apple's download, unpacked: the largest part) on its own key, since it changes least; x86Sim,
	# its pre-translated code for that runtime and the prepared base phone on a key that has the x86Sim release too.
	echo "runtime-key=agent-sim-runtime-$RUNTIME_BUILD"
	echo "runtime-path=$DATA/runtimes/*-$RUNTIME_BUILD-arm64"
	# the patches too: the cached x86Sim holds the translator, the server and the library made with them
	patches=$(cat "$SRC"/patches/x86sim/*.{patch,py} "$SRC"/patches/x86sim/libsystem-kernel/* | sha256sum | cut -c1-8)
	echo "phone-key=agent-sim-phone-x86sim$X86SIM_VERSION-$RUNTIME_BUILD-$FIDELITY-$patches-v2"
	echo "phone-path=$ROOT/x86sim-$X86SIM_VERSION $CACHE/jc-$RUNTIME_BUILD $DATA/var/device-a64-base-pool"
	;;
prepare)
	# setup-vm.sh is re-runnable: with a restored cache it installs packages and Darling and finds the rest done
	DEVICE=base-pool X86SIM_VERSION=$X86SIM_VERSION RUNTIME_BUILD=$RUNTIME_BUILD FIDELITY=$FIDELITY \
		AGENT_SIM_EXE=$BIN/agent-sim "$HERE/setup-vm.sh"
	;;
boot)
	n=${2:?usage: ci-action.sh boot N}
	case $n in '' | *[!0-9]* | 0) die "boot takes a number of phones (1 or more)" ;; esac
	# no terminal in CI: pool.sh uses a cached or password-less sudo for KSM, else goes on without it
	"$HERE/pool.sh" up "$n" </dev/null
	phones=$(seq -f 'pool%g' 1 "$n" | paste -sd, -)
	output devices "$phones"
	output device pool1
	# one phone: plain agent-sim commands use it without --device
	[ -z "${GITHUB_ENV:-}" ] || echo "AGENT_SIM_DEVICE=pool1" >>"$GITHUB_ENV"
	echo "$phones"
	;;
collect)
	dir=${2:?usage: ci-action.sh collect DIR}
	agent_sim=$(command -v agent-sim || echo "$BIN/agent-sim")
	mkdir -p "$dir/phones"
	for d in "$DATA"/var/device-a64-pool*; do
		[ -d "$d" ] || continue
		p=${d##*/device-a64-}
		[ "$("$HERE/phone.sh" status "$p" 2>/dev/null)" = active ] || continue
		"$agent_sim" --device "$p" artifacts collect "$dir/phones/$p" || echo "ci-action.sh: collecting from $p failed" >&2
	done
	;;
down)
	"$HERE/pool.sh" down || true
	;;
*)
	sed -n '2,16p' "$0" >&2
	exit 2
	;;
esac
