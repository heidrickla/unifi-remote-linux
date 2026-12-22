#!/bin/sh
# Stands in for loginctl: one graphical session, c1, of the user "ada", or of the one that the file
# "user" names.
state=/run/uur-logind
case $1 in
show-seat) echo c1 ;;
show-session) printf 'Type=wayland\nClass=user\nState=active\nUser=%s\nLockedHint=%s\n' "$(id -u "$(cat $state/user 2> /dev/null || echo ada)")" "$(cat $state/locked)" ;;
lock-session) echo "$*" >> $state/calls; echo yes > $state/locked ;;
unlock-session) echo "$*" >> $state/calls; echo no > $state/locked ;;
*) exit 1 ;;
esac
