#!/bin/sh
# Stands in for pkexec, systemctl and xdg-open: writes down what was asked, and answers as the test
# decided in /tmp/<name>.code.
name=${0##*/}
echo "$name $*" >> /tmp/called
case "$name $*" in
systemctl*is-enabled*) [ -e /tmp/at-boot ]; exit ;;
esac
if [ -e "/tmp/$name.code" ]; then exit "$(cat "/tmp/$name.code")"; fi
case "$name $*" in
*"--at-boot on") : > /tmp/at-boot ;;
*"--at-boot off") rm -f /tmp/at-boot ;;
esac
