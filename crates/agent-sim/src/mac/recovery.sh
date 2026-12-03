#!/bin/bash
# agent-sim's first step in macOS Recovery: erase the VM's disk and start the installer (the first-boot job goes on
# after the install, from recovery2.sh: the installer moves what is on the volume aside into "Previous Content").
# Typed as one line into Recovery's Terminal: bash /Volumes/AGENTSIM/recovery.sh
# Its log goes to the seed volume, which agent-sim reads from the host.
S=/Volumes/AGENTSIM
log() { echo "$(date +%H:%M:%S) $*" | tee -a "$S/recovery.log"; sync; }
log "start"

# The disk to install on: the largest one (the VM's disk; the installer, OpenCore's image and this seed are small).
target=""
best=0
for d in /dev/disk[0-9] /dev/disk[0-9][0-9]; do
	[ -e "$d" ] || continue
	bytes=$(diskutil info "$d" 2>/dev/null | sed -n 's/.*Disk Size:.*(\([0-9]*\) Bytes).*/\1/p' | head -1)
	[ -n "$bytes" ] || continue
	if [ "$bytes" -gt "$best" ]; then best=$bytes target=$d; fi
done
[ -n "$target" ] && [ "$best" -gt 40000000000 ] || { log "FAIL no disk of 40 GB or more"; exit 1; }
log "erasing $target ($((best / 1000000000)) GB)"
diskutil eraseDisk APFS "Macintosh HD" GPT "$target" >>"$S/recovery.log" 2>&1 || { log "FAIL erase"; exit 1; }
V="/Volumes/Macintosh HD"
[ -d "$V" ] || { log "FAIL $V is not mounted"; exit 1; }
diskutil enableOwnership "$V" >/dev/null 2>&1

app=$(ls -d /Install\ macOS*.app /Applications/Install\ macOS*.app 2>/dev/null | head -1)
[ -n "$app" ] || { log "FAIL no installer app"; exit 1; }
log "installing with $app"
"$app/Contents/Resources/startosinstall" --agreetolicense --nointeraction --volume "$V" 2>&1 |
	while IFS= read -r l; do log "installer: $l"; done
log "startosinstall exited"
