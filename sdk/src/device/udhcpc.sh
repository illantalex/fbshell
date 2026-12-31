#!/bin/sh
# written by fbshell, run by udhcpc for the Wi-Fi: address, routes and DNS.
#
# Private addresses always go over the Wi-Fi. Everything else does so only while the Wi-Fi
# reaches the internet, or when there is no other connection (LTE modem, USB): "watch" runs in
# the background and checks. The Wi-Fi's own default route has a high metric, so another
# interface's goes first; two half routes put the Wi-Fi in front without removing that one.
# All of the routes vanish with the address.
# shellcheck disable=SC2154 # interface, ip, mask, router, dns come from udhcpc
SAVED=/etc/fbshell/resolv.conf.saved
PROBE="1.1.1.1 9.9.9.9"
EVERY=20
gw=${router%% *}

if command -v ping >/dev/null; then PING=ping; else PING="busybox ping"; fi

# another interface has a default route and is not unplugged
other_way() {
	ip -4 route show default | grep -v "linkdown" | grep -qv " dev $interface "
}

online() {
	for h in $PROBE; do
		$PING -I "$interface" -c 2 -W 3 "$h" >/dev/null 2>&1 && return 0
	done
	return 1
}

wifi_first() {
	ip route replace 0.0.0.0/1 via "$gw" dev "$interface" &&
	ip route replace 128.0.0.0/1 via "$gw" dev "$interface" || return
	[ -n "$dns" ] || return 0
	# the saved copy is complete or not there
	[ -e "$SAVED" ] || { cat /etc/resolv.conf > "$SAVED.new" && mv "$SAVED.new" "$SAVED"; }
	for d in $dns; do echo "nameserver $d"; done > /etc/resolv.conf
}

dns_back() {
	[ ! -e "$SAVED" ] || { cat "$SAVED" > /etc/resolv.conf && rm "$SAVED"; }
}

wifi_last() {
	ip route del 0.0.0.0/1 dev "$interface" 2>/dev/null
	ip route del 128.0.0.0/1 dev "$interface" 2>/dev/null
	dns_back
}

watch_stop() {
	pkill -f "udhcpc.sh watch $interface\$"
}

case "$1" in
bound|renew)
	watch_stop
	[ "$1" = renew ] || ip addr flush dev "$interface"
	ip addr replace "$ip/${mask:-24}" dev "$interface"
	if [ -n "$gw" ]; then
		ip route replace default via "$gw" dev "$interface" metric 600
		for n in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16; do
			ip route replace "$n" via "$gw" dev "$interface"
		done
		# reached over the Wi-Fi even if the LTE modem uses the same network
		for h in $gw $dns; do
			case $h in 10.*|192.168.*|172.1[6-9].*|172.2?.*|172.3[01].*)
				if [ "$h" = "$gw" ]; then
					ip route replace "$h" dev "$interface"
				else
					ip route replace "$h" via "$gw" dev "$interface"
				fi ;;
			esac
		done
		setsid "$0" watch "$interface" </dev/null >/dev/null 2>&1 &
	fi ;;
watch)
	failed=0 first=
	while ip -4 addr show dev "$interface" | grep -q " $ip/"; do
		if ! other_way || online; then
			failed=0
			[ "$first" = yes ] || { wifi_first && first=yes; }
		else
			# one lost check is no reason to leave
			failed=$((failed + 1))
			[ $failed -lt 2 ] || [ "$first" = no ] || { wifi_last; first=no; }
		fi
		[ $failed -eq 1 ] || sleep $EVERY
	done ;;
deconfig)
	watch_stop
	ip addr flush dev "$interface"
	dns_back ;;
esac
exit 0
