#!/bin/bash
# The networks around the machine, each in a namespace of its own:
#
#     machine  192.0.2.10 (lan0), 10.73.0.1 (nas0), and its wired card and WiFi
#     isp      192.0.2.1 with its DNS server; the internet's 203.0.113.80
#     gw       198.51.100.5, WireGuard 10.9.0.1;     lan  10.20.0.10, DNS server 10.20.0.53
#     nas      10.73.0.20, a UniFi drive
#     switch   the other end of the wired card, which wants a sign-in;     air  the access point
set -e
trap 'echo "line $LINENO failed"' ERR
K=/opt/world
mkdir -p $K
cd $K
# Strict, the hardest case for replies that come another way than the routes say.
sysctl -qw net.ipv4.conf.all.rp_filter=1 net.ipv4.conf.default.rp_filter=1
node=$(command -v node)
for n in isp gw lan nas switch; do ip netns add $n; ip -n $n link set lo up; done
ip link add lan0 type veth peer name c0 netns isp
ip -n isp link add g0 type veth peer name i0 netns gw
ip -n gw link add l0 type veth peer name g0 netns lan
ip link add nas0 type veth peer name nas1 netns nas
for n in isp gw; do ip netns exec $n sysctl -qw net.ipv4.ip_forward=1; done
ip -n isp link add net type dummy
add() { ip -n $1 addr add $3 dev $2; ip -n $1 link set $2 up; }
add isp c0 192.0.2.1/24; add isp net 203.0.113.80/24; add isp g0 198.51.100.1/24
add gw i0 198.51.100.5/24; add gw l0 10.20.0.1/24
add lan g0 10.20.0.10/24; add lan g0 10.20.0.53/24; add nas nas1 10.73.0.20/24
ip -n gw route add default via 198.51.100.1
ip -n lan route add default via 10.20.0.1
ip addr add 192.0.2.10/24 dev lan0; ip link set lan0 up; ip route add default via 192.0.2.1 dev lan0
ip addr add 10.73.0.1/24 dev nas0; ip link set nas0 up
if [ -S /run/systemd/resolve/io.systemd.Resolve ]; then
    resolvectl dns lan0 192.0.2.1; resolvectl domain lan0 '~.'
else
    rm -f /etc/resolv.conf; echo nameserver 192.0.2.1 > /etc/resolv.conf
fi

umask 077
for k in server client; do [ -e $k ] || wg genkey > $k; wg pubkey < $k > $k.pub; done
umask 022
modprobe wireguard
ip -n gw link add wg0 type wireguard
ip netns exec gw wg set wg0 listen-port 51820 private-key server peer "$(cat client.pub)" allowed-ips 10.9.0.2/32
ip -n gw addr add 10.9.0.1/24 dev wg0; ip -n gw link set wg0 up
ip netns exec gw nft 'table inet nat { chain out { type nat hook postrouting priority 100; iifname "wg0" oifname "i0" masquerade; }; }'

# Says whom it sees.
cat > web.mjs <<'END'
import { createServer } from 'node:net';
createServer(s => s.on('error', () => {}).end(s.remoteAddress.replace('::ffff:', ''))).listen(80, '0.0.0.0');
END
for n in isp lan; do setsid ip netns exec $n "$node" web.mjs < /dev/null > /dev/null 2>&1 & done
dns() { # <namespace> <address> <more>
    ip netns exec "$1" dnsmasq --conf-file=/dev/null --no-resolv --no-hosts --bind-interfaces --listen-address="$2" --pid-file=$K/dns-$1.pid \
      --log-queries --log-facility=$K/dns-$1.log --address=/vpn.example/198.51.100.5 "${@:3}"
}
dns isp 192.0.2.1 --address=/web.example/203.0.113.80
dns lan 10.20.0.53 --address=/web.example/203.0.113.80 --address=/inside.acme.lan/10.20.0.10

# The drive. Its password has everything that a careless use of a mounting program trips over.
id pat > /dev/null 2>&1 || useradd --system --no-create-home pat
mkdir -p nas/pat nas/docs samba /run/samba
echo 'from the drive' > nas/pat/note.txt
chown -R pat: nas
cat > smb.conf <<END
[global]
smb ports = 445
server min protocol = SMB3
map to guest = never
load printers = no
disable spoolss = yes
log file = $K/smbd.log
private dir = $K/samba
lock directory = $K/samba
state directory = $K/samba
cache directory = $K/samba
pid directory = $K/samba
[Pat]
path = $K/nas/pat
read only = no
[Shared Docs]
path = $K/nas/docs
read only = no
END
printf '%s\n%s\n' "$DRIVE" "$DRIVE" | smbpasswd -c $K/smb.conf -s -a pat > /dev/null
ip netns exec nas smbd -D -s $K/smb.conf
for i in $(seq 50); do
    ip netns exec nas smbclient -s $K/smb.conf -N -L 10.73.0.20 > /dev/null 2>&1 && break
    [ $i -lt 50 ] || { ip netns exec nas ss -ltnp; tail -n 40 $K/smbd.log; exit 1; }
    sleep 0.2
done

# Certificates: the site's sign-in server, and the authority for inspected traffic.
new() { openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes "$@" 2> /dev/null; }
if [ ! -e radius.pem ]; then
    new -x509 -days 30 -subj /CN=radius-ca -keyout radius-ca.key -out radius-ca.pem -addext basicConstraints=critical,CA:TRUE
    new -subj /CN=radius.example -keyout radius.key -out radius.csr
    openssl x509 -req -in radius.csr -CA radius-ca.pem -CAkey radius-ca.key -days 30 -extfile <(echo subjectAltName=DNS:radius.example) -out radius.pem 2> /dev/null
    new -x509 -days 30 -subj "/CN=Acme Inspection" -keyout inspect.key -out inspect.pem -addext basicConstraints=critical,CA:TRUE \
        -addext keyUsage=critical,keyCertSign,cRLSign
    new -subj /CN=inspected.example -keyout leaf.key -out leaf.csr
    openssl x509 -req -in leaf.csr -CA inspect.pem -CAkey inspect.key -days 30 -out leaf.pem 2> /dev/null
fi

[ "$1" = desktop ] || exit 0
# The switch asks for a sign-in on the port that the machine's own card leads to.
for d in /sys/class/net/*; do
    case $(cat $d/address) in 52:54:00:00:00:02) port=${d##*/} ;; 52:54:00:00:00:01) own=${d##*/} ;; esac
done
echo "$own" > own
ip link set "$port" netns switch
ip -n switch link set "$port" name port0
add switch port0 10.72.0.1/24
printf '* TTLS\n"pat" TTLS-PAP "%s" [2]\n"pat@radius" TTLS-PAP "%s" [2]\n' "$RADIUS" "$RADIUS" > users
echo '0.0.0.0/0 radius' > clients
server="eap_server=1
eap_user_file=$K/users
ca_cert=$K/radius-ca.pem
server_cert=$K/radius.pem
private_key=$K/radius.key"
printf 'interface=port0\ndriver=wired\nieee8021x=1\nuse_pae_group_addr=1\n%s\n' "$server" > switch.conf
ip netns exec switch hostapd -B -f switch.log switch.conf
dhcp() { ip netns exec "$1" dnsmasq --conf-file=/dev/null --port=0 --bind-interfaces --except-interface=lo --pid-file=$K/dhcp-$1.pid --dhcp-leasefile=$K/leases-$1 "${@:2}"; }
dhcp switch --dhcp-range=10.72.0.50,10.72.0.99 --dhcp-option=3 --dhcp-option=6

modprobe mac80211_hwsim radios=2
ip netns add air; ip -n air link set lo up
udevadm settle
iw phy "$(cat /sys/class/net/wlan1/phy80211/name)" set netns name air
ip -n air link set wlan1 address 02:00:00:00:01:00
printf 'driver=none\ninterface=lo\nradius_server_clients=%s/clients\nradius_server_auth_port=1812\n%s\n' $K "$server" > radius.conf
ip netns exec air hostapd -B -f radius.log radius.conf
cat > air.conf <<END
interface=wlan1
driver=nl80211
hw_mode=g
channel=1
ssid=Acme Office
ieee8021x=1
auth_server_addr=127.0.0.1
auth_server_shared_secret=radius
wpa=2
wpa_key_mgmt=WPA-EAP
rsn_pairwise=CCMP
bss=ap1
ssid=Home
wpa=2
wpa_key_mgmt=WPA-PSK
wpa_passphrase=the-persons-own
rsn_pairwise=CCMP
END
ip netns exec air hostapd -B -f air.log air.conf
add air wlan1 10.71.1.1/24; add air ap1 10.71.2.1/24
dhcp air --dhcp-range=10.71.1.50,10.71.1.99 --dhcp-range=10.71.2.50,10.71.2.99 --dhcp-option=3 --dhcp-option=6
