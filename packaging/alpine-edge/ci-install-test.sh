#!/bin/sh
# Installs onii-rainbow-agent in a clean alpine:edge container and checks the service answers on a private bus.
set -eu
arch=$(apk --print-arch); dir=/w/out/$arch
cp "$dir"/*.rsa.pub /etc/apk/keys/
apk add --no-cache "$dir"/onii-rainbow-agent-[0-9]*.apk "$dir"/libonii-windowcast-[0-9]*.apk "$dir"/libonii-sync-[0-9]*.apk dbus >/dev/null
ls /usr/lib/libonii-windowcast.so.* /usr/lib/libonii-sync.so.* /usr/lib/libonii-net.so.*
apk info -L onii-rainbow-agent
droidtop-agent --help | head -3
# The service on a private session bus, started by D-Bus activation from the installed .service file.
export HOME=/tmp/home; mkdir -p "$HOME"
eval "$(dbus-launch --sh-syntax 2>/dev/null || true)"
if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
    dbus-daemon --session --fork --print-address=3 3>/tmp/bus
    DBUS_SESSION_BUS_ADDRESS=$(cat /tmp/bus); export DBUS_SESSION_BUS_ADDRESS
fi
for i in 1 2 3 4 5 6 7 8 9 10; do
    if dbus-send --session --print-reply --dest=com.oniimediaworks.rainbow.Devices1 /com/oniimediaworks/rainbow/Devices1 \
        org.freedesktop.DBus.Properties.Get string:com.oniimediaworks.rainbow.Devices1 string:State 2>/tmp/err; then
        echo "Devices1 answered"; exit 0
    fi
    sleep 2
done
cat /tmp/err; echo "Devices1 did not answer" >&2; exit 1
