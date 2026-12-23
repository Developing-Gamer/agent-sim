#!/usr/bin/env bash
# Uses the phone p as an agent does, for record.sh: apps, lists, sheets, settings, web pages, typing. The rounds A and B
# take other settings, pages and orders, so that a list made from one can be checked with the other.
#
#   tour.sh A|B
set -uo pipefail
export AGENT_SIM_PAUSE_AFTER=0
round=${1:?usage: tour.sh A|B}

# Runs one command and says how it went
run() {
	local out ok=ok
	out=$(timeout 100 agent-sim "$@" 2>&1) || ok=failed
	printf '%-6s %s\n' "$ok" "$(tr '\n' ' ' <<<"$*: $out" | cut -c1-110)"
}
quiet() { timeout 100 agent-sim "$@" >/dev/null 2>&1; }
look() { quiet snapshot; quiet screenshot --out "$shot"; }
scroll() { for way in "$@"; do quiet scroll "$way"; done; }

work=$(mktemp -d)
shot=$work/screen.png
python3 -u -m http.server --bind 127.0.0.1 --directory "$(dirname "${BASH_SOURCE[0]}")" 0 >"$work/server" 2>/dev/null &
trap 'kill %1; rm -rf "$work"' EXIT
sleep 20
form=http://127.0.0.1:$(sed -n 's/.* port \([0-9]*\) .*/\1/p' "$work/server")/form.html

quiet press home
look
for x in "350 450 50 450" "350 450 50 450" "50 450 350 450" "50 450 350 450"; do
	# shellcheck disable=SC2086 # four numbers
	quiet swipe $x
done

# The apps with an icon; iOS has another hundred that only open as a part of these
apps=(MobileSMS mobilesafari MobileAddressBook mobilecal mobileslideshow DocumentsApp Preview Passwords Fitness Health
	Maps news reminders Preferences shortcuts Passbook Bridge)
[ "$round" = A ] || mapfile -t apps < <(printf '%s\n' "${apps[@]}" | sort -r)
for app in "${apps[@]/#/com.apple.}"; do
	run launch "$app"
	look
	scroll down down up
	[ "$round" = A ] || scroll down down
	sleep 2
	quiet press home
	[ $((RANDOM % 2)) = 0 ] || quiet terminate "$app"
done

settings=com.apple.Preferences
run launch $settings
scroll down down down up up up
quiet terminate $settings
if [ "$round" = A ]; then
	rows=(General Accessibility "Display & Brightness" "Privacy & Security" Notifications)
	pages=("$form" https://example.com https://en.wikipedia.org/wiki/IPhone https://news.ycombinator.com)
else
	rows=(Camera "Home Screen & App Library" Safari Apps Developer "Screen Time")
	pages=("$form" https://www.apple.com https://github.com/facebook/react-native https://developer.mozilla.org/en-US/)
fi
for row in "${rows[@]}"; do
	quiet launch $settings
	for _ in 1 2 3 4 5; do # it may be further down
		if quiet tap "$row"; then break; fi
		scroll down
	done
	look
	scroll down up
	quiet terminate $settings
done
quiet launch $settings
run type wi --into Search
look
quiet terminate $settings

for page in "${pages[@]}"; do
	run open "$page"
	look
	scroll down down down up
	sleep 2
done
run open "$form"
run type Ada --into "First name"
run type $'Lovelace\n' --into "Last name"
look
quiet press home

run appearance dark
quiet launch $settings
scroll down
run appearance light
run rotate left
look
scroll down
run rotate right
quiet press home
run push $settings - <<<'{"aps":{"alert":{"title":"Hello","body":"A message"}}}'
sleep 3
look
quiet press lock
sleep 3
look
quiet press home
quiet press home
run location set 52.52,13.40
run clipboard text
run clipboard
quiet swipe 200 300 200 600
quiet type cal
look
quiet press home
sleep 60 # what the phone does by itself afterwards
