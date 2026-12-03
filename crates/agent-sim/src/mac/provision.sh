# agent-sim mac provision: macOS set up for agents. Runs as root over SSH (`sudo bash -s`); every step is idempotent.
#   AGENT_SIM_USER         the user agents log in as
#   AGENT_SIM_KCPASSWORD   hex of /etc/kcpassword, for automatic login (optional)
#   AGENT_SIM_PASSWORD     the user's password, to turn FileVault off (optional)
set -u
U=${AGENT_SIM_USER:?}
say() { echo "provision: $*"; }

# Reims vGPU: without Metal's error mode 5, macOS 26's icon service crashes on the paravirtual GPU and the desktop
# never comes up whole. Harmless on VMware SVGA.
if [ "$(defaults read /Library/Preferences/.GlobalPreferences METAL_ERROR_MODE 2>/dev/null)" != 5 ]; then
	defaults write /Library/Preferences/.GlobalPreferences METAL_ERROR_MODE -int 5
	chmod 644 /Library/Preferences/.GlobalPreferences.plist
	say "METAL_ERROR_MODE 5 (applies at the next boot)"
fi

# No sleep of any kind; come back after a power loss. Keys a VM lacks are refused one by one, so set them one by one.
for kv in "sleep 0" "displaysleep 0" "disksleep 0" "standby 0" "powernap 0" "autorestart 1" "womp 0" "hibernatemode 0"; do
	pmset -a $kv >/dev/null 2>&1 || true
done
systemsetup -setcomputersleep Never >/dev/null 2>&1 || true
say "no sleep"

# No screen saver or screen lock for the user.
sudo -u "$U" defaults -currentHost write com.apple.screensaver idleTime -int 0
sudo -u "$U" defaults write com.apple.screensaver askForPassword -int 0 2>/dev/null || true
say "no screen saver"

# Spotlight indexing burns CPU and disk the VM doesn't have to spare.
mdutil -a -i off >/dev/null 2>&1 || true
say "Spotlight indexing off"

# No automatic macOS or App Store downloads (a new macOS would not boot on Reims's kexts until they catch up).
softwareupdate --schedule off >/dev/null 2>&1 || true
for k in AutomaticCheckEnabled AutomaticDownload AutomaticallyInstallMacOSUpdates ConfigDataInstall CriticalUpdateInstall; do
	defaults write /Library/Preferences/com.apple.SoftwareUpdate "$k" -bool false
done
defaults write /Library/Preferences/com.apple.commerce AutoUpdate -bool false
say "automatic updates off"

# Fewer things animating and blurring: less work for the GPU, on lavapipe above all.
sudo -u "$U" defaults write com.apple.universalaccess reduceTransparency -bool true 2>/dev/null || true
sudo -u "$U" defaults write com.apple.universalaccess reduceMotion -bool true 2>/dev/null || true
sudo -u "$U" defaults write NSGlobalDomain NSAutomaticWindowAnimationsEnabled -bool false
say "reduced transparency and motion"

# Developer tools: debugging without a password prompt, and the user in _developer.
DevToolsSecurity -enable >/dev/null 2>&1 || true
dseditgroup -o edit -a "$U" -t user _developer >/dev/null 2>&1 || true
say "developer mode on for $U"

# FileVault off: it stops automatic login and costs disk speed. Its password comes from the install, on stdin's
# behalf, as a plist fdesetup reads.
if fdesetup isactive >/dev/null 2>&1 && [ -n "${AGENT_SIM_PASSWORD:-}" ]; then
	printf '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>Username</key><string>%s</string><key>Password</key><string>%s</string></dict></plist>' \
		"$U" "$AGENT_SIM_PASSWORD" | fdesetup disable -inputplist >/dev/null 2>&1 && say "FileVault off (decrypting in the background)" ||
		say "FileVault: could not turn it off"
fi

# Log the user in at boot, so a GUI session (what Simulator.app and simctl's screen need) is there without a click.
if [ -n "${AGENT_SIM_KCPASSWORD:-}" ] && ! fdesetup isactive >/dev/null 2>&1; then
	echo "$AGENT_SIM_KCPASSWORD" | xxd -r -p >/etc/kcpassword
	chmod 600 /etc/kcpassword
	defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser "$U"
	say "automatic login as $U"
fi

# The Command Line Tools (git, clang, make, python3): Apple's own package, through softwareupdate. Xcode brings its own
# copy later; these make the Mac useful for builds without it.
if ! xcode-select -p >/dev/null 2>&1; then
	touch /tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress
	label=$(softwareupdate -l 2>/dev/null | sed -n 's/^\* Label: \(Command Line Tools.*\)$/\1/p' | sort -V | tail -1)
	if [ -n "$label" ]; then
		say "installing $label (a few minutes)"
		softwareupdate -i "$label" >/dev/null 2>&1 && say "Command Line Tools installed" || say "Command Line Tools: install failed (retry later)"
	else
		say "Command Line Tools: softwareupdate lists none (no network to Apple?)"
	fi
	rm -f /tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress
else
	say "developer tools at $(xcode-select -p)"
fi

# A place for agent-sim's files that macOS's privacy rules don't guard (unlike ~/Downloads over SSH).
sudo -u "$U" mkdir -p "/Users/$U/agent-sim/downloads"
say "done"
