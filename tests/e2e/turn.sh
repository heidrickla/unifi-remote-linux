#!/bin/sh
# Prepares a throwaway container for turn.mjs and runs it: a TURN server elsewhere in the network
# and a firewall that lets the browser out as an office does. The browser runs in a group of its own
# (7001) and so does the agent (7002), which is how the firewall knows them.
# The server is like a public one. It has a public address, listens on port 443 for UDP, TCP and TLS,
# and refuses to relay to any private address. This side has private addresses only, one that the
# server's answers never reach and one that has no route to it, as with a VPN beside the network.
# usage: turn.sh <directory with the binaries> [part of a test's name]     needs --privileged
set -eu
[ -f /.dockerenv ] && [ "$(id -u)" = 0 ] || { echo "only as root in a container" >&2; exit 2; }
here=$(dirname "$0")
work=/tmp/turn
mkdir -p $work "$HOME/.pki/nssdb"

ip netns add relay
ip link add near type veth peer name far netns relay
ip addr add 10.77.0.2/24 dev near
ip addr add fd00:77::2/64 dev near nodad
ip link set near up
ip route add 203.0.113.0/24 dev near src 10.77.0.2
ip -6 route add 2001:db8::/64 dev near src fd00:77::2
ip link add vpn type dummy
ip link set vpn up
ip addr add 100.64.0.9/32 dev vpn
ip addr add fd7a:115c:a1e0::9/128 dev vpn nodad
ip -6 rule add from fd7a:115c:a1e0::9 to 2001:db8::/64 unreachable
ip netns exec relay sh -e <<'END'
ip link set lo up
ip addr add 203.0.113.1/24 dev far
ip addr add 2001:db8::1/64 dev far nodad
ip link set far up
ip route add 10.77.0.0/24 dev far
ip route add 172.16.0.0/12 dev far
ip -6 route add fd00:77::/64 dev far
END

printf '203.0.113.1 turn.test\n2001:db8::1 turn.test\n' >> /etc/hosts
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout $work/ca.key -out $work/ca.pem -days 2 -subj "/CN=test authority" 2> /dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout $work/key.pem -out $work/csr -subj "/CN=turn.test" 2> /dev/null
printf 'subjectAltName=DNS:turn.test\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n' > $work/ext
openssl x509 -req -in $work/csr -CA $work/ca.pem -CAkey $work/ca.key -CAcreateserial -out $work/cert.pem -days 2 -extfile $work/ext 2> /dev/null
certutil -d "sql:$HOME/.pki/nssdb" -N --empty-password
certutil -d "sql:$HOME/.pki/nssdb" -A -t C,, -n test -i $work/ca.pem
ip netns exec relay turnserver -n --no-cli --listening-ip=203.0.113.1 --listening-ip=2001:db8::1 --relay-ip=203.0.113.1 --relay-ip=2001:db8::1 \
  --listening-port=443 --tls-listening-port=443 --cert=$work/cert.pem --pkey=$work/key.pem --no-dtls \
  --denied-peer-ip=10.0.0.0-10.255.255.255 --denied-peer-ip=100.64.0.0-100.127.255.255 --denied-peer-ip=172.16.0.0-172.31.255.255 \
  --denied-peer-ip=192.168.0.0-192.168.255.255 --denied-peer-ip=fc00::-fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff \
  --lt-cred-mech --user=test:test --realm=test --min-port=50000 --max-port=50200 --verbose --pidfile=$work/pid --log-file=stdout > $work/log 2>&1 &
for who in browser:7001 agent:7002; do
    name=${who%:*}
    cat > $work/$name <<END
#!/bin/sh
exec setpriv --regid ${who#*:} --clear-groups "$([ "$name" = browser ] && echo "$BROWSER" || echo "$1/unifi-remote-agent")" "\$@"
END
    chmod 755 $work/$name
done
# Show the server the browser's own addresses, not names that hide them.
export BROWSER=$work/browser AGENT=$work/agent BROWSER_ARGS=--disable-features=WebRtcHideLocalIpsWithMdns
exec node "$here/turn.mjs" "$@"
