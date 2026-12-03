#!/usr/bin/env bash
# Fails when the tree carries Apple's software or keys: agent-sim ships none. macOS and Xcode come from Apple onto the
# user's machine, and the SMC key macOS asks QEMU for is read at run time from reims-ctl's source (docs/MAC.md).
# Run by CI on every change; run it yourself before a commit that touches the Mac.
set -Eeuo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
bad=0
# The SMC key, by two fragments of it (this script names them, so it is left out).
if git grep -nIi -e 'ourhardwork' -e 'pleasedontsteal' -- . ':!scripts/check-no-apple.sh'; then
	echo "check-no-apple: Apple's SMC key is in the tree; agent-sim reads it at run time instead" >&2
	bad=1
fi
# Apple's images, installers and archives, and VM disks (a golden disk is an installed macOS).
if git ls-files -- '*.xip' '*.dmg' '*.ipsw' '*.pkg' '*.qcow2' '*.vmdk' '*.chunklist' 'BaseSystem*' \
	'InstallAssistant*' '*.app/*' | grep .; then
	echo "check-no-apple: Apple software or a VM disk is in the tree" >&2
	bad=1
fi
exit $bad
