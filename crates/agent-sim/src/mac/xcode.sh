# agent-sim mac xcode: install Xcode from the .xip at $XIP. Runs as root over SSH (`sudo bash -s`).
set -euo pipefail
: "${XIP:?}"
say() { echo "xcode: $*"; }
work=$(dirname "$XIP")/expand
rm -rf "$work"
mkdir -p "$work"
say "expanding $(basename "$XIP") (15-40 minutes: xip checks Apple's signature first)"
(cd "$work" && xip --expand "$XIP")
app=$(find "$work" -maxdepth 1 -name 'Xcode*.app' -print -quit)
[ -n "$app" ] || { say "the .xip held no Xcode app"; exit 1; }
rm -rf "/Applications/$(basename "$app")"
mv "$app" /Applications/
app="/Applications/$(basename "$app")"
rm -rf "$work"
say "installed $app"
xcode-select -s "$app/Contents/Developer"
xcodebuild -license accept
xcodebuild -runFirstLaunch
say "license accepted, first launch done"
# grep without -q reads to the end: under pipefail, -q's early exit could fail simctl with SIGPIPE
if ! xcrun simctl list runtimes 2>/dev/null | grep '^iOS ' >/dev/null; then
	say "downloading the iOS Simulator runtime from Apple (about 8 GB)"
	xcodebuild -downloadPlatform iOS
fi
xcrun simctl list runtimes | sed 's/^/xcode: /'
say "done; next: agent-sim mac sims pool"
