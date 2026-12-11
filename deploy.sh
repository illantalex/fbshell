#!/bin/sh
# deploy.sh -- copy fbshell, its apps and the launcher configuration to a phone over SSH.
#
#   ./deploy.sh [HOST]      (default root@192.168.7.2, the P1i's USB network)
#
# Binaries go to /usr/local/bin, examples/launcher.conf to /etc/fbshell/launcher.conf.
# A running fbshell keeps its old binary until it is restarted.
set -e

cd "$(dirname "$0")"
HOST=${1:-root@192.168.7.2}
R=target/armv5te-unknown-linux-gnueabi/release
BINS="fbshell fbshell-flashlight fbshell-radio fbshell-music fbshell-settings"

for b in $BINS; do
	[ -f $R/$b ] || { echo "$R/$b missing: run ./build.sh first"; exit 1; }
done
tar -C $R -cf - $BINS | ssh "$HOST" 'mkdir -p /usr/local/bin /etc/fbshell &&
	tar -C /tmp -xf - && for b in '"$BINS"'; do mv -f /tmp/$b /usr/local/bin/$b; done'
ssh "$HOST" 'cat > /etc/fbshell/launcher.conf' < examples/launcher.conf
echo "Deployed to $HOST: $BINS, /etc/fbshell/launcher.conf"
