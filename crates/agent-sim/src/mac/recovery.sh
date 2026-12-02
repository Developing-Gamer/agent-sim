#!/bin/bash
# agent-sim's first step in macOS Recovery: erase the VM's disk, leave the first-boot job on it, and start the
# installer. Typed as one line into Recovery's Terminal: bash /Volumes/AGENTSIM/recovery.sh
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

# The first-boot job: the installer keeps this volume as the system's Data volume, so these land in /Library.
mkdir -p "$V/Library/LaunchDaemons" "$V/Library/AgentSim"
cp "$S/firstboot.sh" "$S/user.env" "$S/authorized_keys" "$V/Library/AgentSim/"
cp "$S/com.agent-sim.firstboot.plist" "$V/Library/LaunchDaemons/"
chown -R 0:0 "$V/Library/AgentSim" "$V/Library/LaunchDaemons/com.agent-sim.firstboot.plist"
chmod 755 "$V/Library/AgentSim" "$V/Library/AgentSim/firstboot.sh"
chmod 600 "$V/Library/AgentSim/user.env"
chmod 644 "$V/Library/LaunchDaemons/com.agent-sim.firstboot.plist" "$V/Library/AgentSim/authorized_keys"
log "first-boot job in place"

app=$(ls -d /Install\ macOS*.app /Applications/Install\ macOS*.app 2>/dev/null | head -1)
[ -n "$app" ] || { log "FAIL no installer app"; exit 1; }
log "installing with $app"
"$app/Contents/Resources/startosinstall" --agreetolicense --nointeraction --volume "$V" 2>&1 |
	while IFS= read -r l; do log "installer: $l"; done
log "startosinstall exited"
