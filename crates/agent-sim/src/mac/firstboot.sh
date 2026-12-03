#!/bin/bash
# agent-sim's first-boot job (a LaunchDaemon recovery.sh leaves on the disk): makes the user, turns on Remote Login
# with agent-sim's key, passwordless sudo, Metal's error mode for Reims vGPU, and skips Setup Assistant. Runs at every
# boot until it has done its work once, then removes itself.
exec >>/var/log/agent-sim-firstboot.log 2>&1
D=/Library/AgentSim
echo "agent-sim first boot: start $(date)"
# shellcheck source=/dev/null
. "$D/user.env" # U, PW, KC (hex of /etc/kcpassword)
[ -n "${U:-}" ] || { echo "no user in $D/user.env"; exit 1; }

# Open Directory takes a moment at boot.
for _ in $(seq 1 90); do dscl . -read /Users/root >/dev/null 2>&1 && break; sleep 2; done

if ! id "$U" >/dev/null 2>&1; then
	sysadminctl -addUser "$U" -fullName "agent-sim" -password "$PW" -admin -home "/Users/$U" || { echo "addUser failed"; exit 1; }
	createhomedir -c -u "$U" >/dev/null 2>&1 || true
fi
h=/Users/$U
mkdir -p "$h/.ssh"
cat "$D/authorized_keys" >"$h/.ssh/authorized_keys"
chown -R "$U:staff" "$h/.ssh"
chmod 700 "$h/.ssh"
chmod 600 "$h/.ssh/authorized_keys"

echo "$U ALL=(ALL) NOPASSWD: ALL" >/etc/sudoers.d/agent-sim
chmod 440 /etc/sudoers.d/agent-sim

# Remote Login, as System Settings turns it on.
launchctl enable system/com.openssh.sshd
launchctl bootstrap system /System/Library/LaunchDaemons/ssh.plist 2>/dev/null || launchctl kickstart -k system/com.openssh.sshd

# Reims vGPU: without this macOS 26's icon service crashes on the paravirtual GPU.
defaults write /Library/Preferences/.GlobalPreferences METAL_ERROR_MODE -int 5
chmod 644 /Library/Preferences/.GlobalPreferences.plist

# Setup Assistant: the system's (done), and the user's first-login screens marked as seen.
setup_was_done=1
[ -f /var/db/.AppleSetupDone ] || setup_was_done=0
touch /var/db/.AppleSetupDone
ver=$(sw_vers -productVersion)
build=$(sw_vers -buildVersion)
# a home made by sysadminctl has no Library yet; defaults cannot write there without it
mkdir -p "$h/Library/Preferences"
chown -R "$U:staff" "$h/Library"
sa="$h/Library/Preferences/com.apple.SetupAssistant"
for k in DidSeeCloudSetup DidSeeSiriSetup DidSeePrivacy DidSeeScreenTime DidSeeAppearanceSetup DidSeeAccessibility \
	DidSeeTouchIDSetup DidSeeActivationLock DidSeeApplePaySetup DidSeeiCloudLoginForStorageServices DidSeeTrueTonePrivacy \
	DidSeeSyncSetup DidSeeSyncSetup2 DidSeeLockdownMode DidSeeIntelligence DidSeeTermsOfAddress DidSeeWallpaper \
	DidSeeAvatarSetup DidSeeKeyboardSetup DidSeeUpdateCompleted SkipFirstLoginOptimization; do
	sudo -u "$U" defaults write "$sa" "$k" -bool true
done
sudo -u "$U" defaults write "$sa" LastSeenCloudProductVersion "$ver"
sudo -u "$U" defaults write "$sa" LastSeenBuddyBuildVersion "$build"
sudo -u "$U" defaults write "$sa" LastPreLoginTasksPerformedVersion "$ver"
sudo -u "$U" defaults write "$sa" LastPreLoginTasksPerformedBuild "$build"
defaults write /Library/Preferences/com.apple.SetupAssistant.managed SkipSetupItems -array \
	Accessibility Appearance AppleID AppStore Biometric Diagnostics DisplayTone FileVault iCloudDiagnostics \
	iCloudStorage Intelligence Location Payment Privacy Restore ScreenTime Siri TermsOfAddress TOS UpdateCompleted \
	Wallpaper Welcome 2>/dev/null || true
# no analytics prompt
defaults write "/Library/Application Support/CrashReporter/DiagnosticMessagesHistory" AutoSubmit -bool false 2>/dev/null || true

# Log the user in at boot (FileVault is off on a new install).
if [ -n "${KC:-}" ]; then
	echo "$KC" | xxd -r -p >/etc/kcpassword
	chmod 600 /etc/kcpassword
	defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser "$U"
fi

echo "agent-sim first boot: done $(date)"
# Done once: remove the job and the password, and restart into the login the system Setup Assistant held back.
rm -f /Library/LaunchDaemons/com.agent-sim.firstboot.plist "$D/user.env"
touch "$D/done"
if [ "$setup_was_done" = 0 ]; then
	echo "restarting out of Setup Assistant"
	shutdown -r now
fi
