#!/bin/sh
# deploy.sh -- copy fbshell, its apps and the launcher configuration to a phone over SSH.
#
#   ./deploy.sh [--console TTY] [HOST]      (default root@192.168.7.2, the P1i's USB network)
#
# --console tty1 also makes fbshell that console's program: /etc/inittab's getty line for it
# is commented out and replaced by fbshell-console (which falls back to the getty when
# fbshell is left with Exit), init re-reads the file and the console's session is hung up,
# so fbshell (re)starts there with the new binary.
#
# Binaries go to /usr/local/bin, examples/launcher.conf to /etc/fbshell/launcher.conf, and on
# a P1i examples/power-p1i.conf to /etc/fbshell/power.conf and recorder-p1i.conf to
# recorder.conf, bluetooth-p1i.conf to bluetooth.conf, keyboard-p1i.conf to keyboard.conf.
# A running fbshell keeps its old binary until it is restarted.
set -e

cd "$(dirname "$0")"
CONSOLE=
if [ "$1" = --console ]; then
	CONSOLE=$2
	shift 2
fi
HOST=${1:-root@192.168.7.2}
R=target/armv5te-unknown-linux-gnueabi/release
BINS="fbshell fbshell-flashlight fbshell-radio fbshell-music fbshell-tracker fbshell-settings fbshell-power fbshell-recorder fbshell-camera fbshell-messages fbshell-telegram"

for b in $BINS; do
	[ -f $R/$b ] || { echo "$R/$b missing: run ./build.sh first"; exit 1; }
done
tar -C $R -cf - $BINS | ssh "$HOST" 'mkdir -p /usr/local/bin /etc/fbshell &&
	tar -C /tmp -xf - && for b in '"$BINS"'; do mv -f /tmp/$b /usr/local/bin/$b; done'
ssh "$HOST" 'cat > /etc/fbshell/launcher.conf' < examples/launcher.conf
# the P1i cannot be switched off by its kernel yet: its own power menu
ssh "$HOST" 'grep -q P1i /proc/device-tree/model 2>/dev/null && cat > /etc/fbshell/power.conf || cat >/dev/null' \
	< examples/power-p1i.conf
# and its microphone needs the modem
ssh "$HOST" 'grep -q P1i /proc/device-tree/model 2>/dev/null && cat > /etc/fbshell/recorder.conf || cat >/dev/null' \
	< examples/recorder-p1i.conf
ssh "$HOST" 'grep -q P1i /proc/device-tree/model 2>/dev/null && cat > /etc/fbshell/bluetooth.conf || cat >/dev/null' \
	< examples/bluetooth-p1i.conf
ssh "$HOST" 'grep -q P1i /proc/device-tree/model 2>/dev/null && cat > /etc/fbshell/keyboard.conf || cat >/dev/null' \
	< examples/keyboard-p1i.conf
ssh "$HOST" 'mkdir -p /usr/local/sbin && cat > /usr/local/sbin/fbshell-console &&
	chmod +x /usr/local/sbin/fbshell-console' < examples/fbshell-console
if [ -n "$CONSOLE" ]; then
	ssh "$HOST" "C=$CONSOLE"'
	if ! grep -q "^[^#].*fbshell-console $C\$" /etc/inittab; then
		line=$(grep -E "^[^#][^:]*:[^:]*:respawn:.*getty.* $C( |\$)" /etc/inittab | head -n 1)
		[ -n "$line" ] || { echo "no getty for $C in /etc/inittab"; exit 1; }
		id=${line%%:*}
		levels=$(echo "$line" | cut -d: -f2)
		sed -i "/^$id:/s/^/#/" /etc/inittab
		echo "$id:$levels:respawn:/usr/local/sbin/fbshell-console $C" >> /etc/inittab
	fi
	telinit q
	# init does not end a running session for a changed entry: hang up the console, which
	# also restarts fbshell with the new binary
	pkill -HUP -t $C; sleep 1; pkill -KILL -t $C; true'
	echo "fbshell is now the program of $CONSOLE (restarted)"
fi
echo "Deployed to $HOST: $BINS, /etc/fbshell/launcher.conf, fbshell-console"
