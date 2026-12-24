#!/bin/bash
# Stands in for pactl and adds a USB sound card with profiles, because Docker's kernel has no sound drivers.
# plug NUMBER and unplug are for the tests. The rest goes to the real pactl.
state=/tmp/fake_card
real() { /usr/bin/pactl "$@"; }
all=front-left,front-right,rear-left,rear-right,front-center,lfe,side-left,side-right
[ ! -e $state ] || read -r number profile module <$state
set_profile() { # NUMBER PROFILE
    local map
    case $2 in *stereo) map=front-left,front-right ;; *71) map=$all ;; off) echo "$1 off 0" >$state; return ;; esac
    module=$(real load-module module-null-sink sink_name=alsa_output.alsa_card_$1.${2#output:} rate=48000 channels=$(tr , '\n' <<<$map | wc -l) channel_map=$map \
        "sink_properties='alsa.card=$1 device.bus_path=/usb3/3-1/3-1:1.0/sound/card$1'") && echo "$1 $2 $module" >$state
}
case "$1 ${2:-}" in
"plug "*) echo $(($(cat $state.index 2>/dev/null || echo 0) + 1)) >$state.index; set_profile "$2" output:analog-stereo ;;
"unplug ") rm $state; [ "$module" = 0 ] || real unload-module "$module" ;;
"set-card-profile alsa_card.alsa_card_$number")
    # refuse holds how often the card is still not ready.
    refuse=$(cat $state.refuse 2>/dev/null || echo 0)
    [ "$refuse" = 0 ] || { echo $((refuse - 1)) >$state.refuse; echo "Failure: Input/Output error" >&2; exit 1; }
    [ "$module" = 0 ] || real unload-module "$module"
    set_profile "$number" "$3" ;;
# A real card keeps its module when the profile changes.
"list sinks") real list sinks | sed "s/^\tOwner Module: ${module:-none}$/\tOwner Module: 9999/" ;;
"list short") real "$@" | { [ "${3:-}" = sinks ] && sed '/alsa_card_/s/module-null-sink.c/module-alsa-card.c/' || cat; } ;;
"suspend-sink "*) echo "$2 $3" >>$state.suspend; real "$@" ;;
"list cards")
    [ ! -e $state ] || printf 'Card #%s\n\tName: alsa_card.alsa_card_%s\n\tDriver: module-alsa-card.c\n\tOwner Module: %s\n\tProperties:\n\t\talsa.card = "%s"\n\t\tdevice.bus_path = "/usb3/3-1/3-1:1.0/sound/card%s"\n\t\tdevice.description = "ICUSBAUDIO7D"\n\tProfiles:\n\t\toutput:analog-stereo: Analog Stereo Output (sinks: 1, sources: 0, priority: 6500, available: yes)\n\t\toutput:analog-surround-71: Analog Surround 7.1 Output (sinks: 1, sources: 0, priority: 1200, available: yes)\n\t\toff: Off (sinks: 0, sources: 0, priority: 0, available: yes)\n\tActive Profile: %s\n' \
        "$(cat $state.index)" "$number" 9999 "$number" "$number" "$profile" ;;
*) exec /usr/bin/pactl "$@" ;;
esac
