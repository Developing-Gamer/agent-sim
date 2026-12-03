# agent-sim: the user's first-login Setup Assistant marked done over SSH (as root); the restart
# after it logs the user in without them. The system's is done by
# the first-boot job; the user's has screens (Apple Account, Siri, Screen Time...) that need no answer for a VM.
U=${AGENT_SIM_USER:?}
h=/Users/$U
mkdir -p "$h/Library/Preferences"
chown "$U:staff" "$h/Library" "$h/Library/Preferences"
sa="$h/Library/Preferences/com.apple.SetupAssistant"
ver=$(sw_vers -productVersion)
build=$(sw_vers -buildVersion)
for k in DidSeeCloudSetup DidSeeSiriSetup DidSeePrivacy DidSeeScreenTime DidSeeAppearanceSetup DidSeeAccessibility \
	DidSeeTouchIDSetup DidSeeActivationLock DidSeeApplePaySetup DidSeeiCloudLoginForStorageServices DidSeeTrueTonePrivacy \
	DidSeeSyncSetup DidSeeSyncSetup2 DidSeeLockdownMode DidSeeIntelligence DidSeeTermsOfAddress DidSeeWallpaper \
	DidSeeAvatarSetup DidSeeKeyboardSetup DidSeeUpdateCompleted DidSeeAppStore DidSeeFileVault SkipFirstLoginOptimization; do
	sudo -u "$U" defaults write "$sa" "$k" -bool true
done
# the keys macOS 26.7 writes as each screen is passed (read from a Mac that went through them)
for k in LastSeenCloudProductVersion LastPreLoginTasksPerformedVersion LastSeenAgeRangeSelectionProductVersion \
	LastSeenDiagnosticsProductVersion InitialSetupProductVersion; do sudo -u "$U" defaults write "$sa" "$k" "$ver"; done
for k in LastSeenBuddyBuildVersion LastPreLoginTasksPerformedBuild InitialSetupBuildVersion; do
	sudo -u "$U" defaults write "$sa" "$k" "$build"
done
sudo -u "$U" defaults write "$sa" LastPrivacyBundleVersion -int 2
for k in MiniBuddyLaunchReason MiniBuddyLaunchedPostMigration MiniBuddyShouldLaunchToResumeSetup; do
	sudo -u "$U" defaults write "$sa" "$k" -int 0
done
true
