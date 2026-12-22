# On top of the disks for Remote Desktop: what a computer needs for the sign-ins, and the programs
# that play a site's gateway, WiFi, switch and drive.
ARG SYSTEM
FROM uur-core-${SYSTEM}
ARG MORE
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
  wireguard-tools nftables dnsmasq-base hostapd samba smbclient cifs-utils openssl ca-certificates iproute2 kmod \
  bsdutils ${MORE} && rm -rf /var/lib/apt/lists/*
RUN rm /etc/systemd/network/lan.network && systemctl mask smbd.service nmbd.service samba-ad-dc.service hostapd.service \
    systemd-networkd-wait-online.service NetworkManager-wait-online.service \
  && mkdir -p /etc/NetworkManager/conf.d \
  && printf '[main]\nno-auto-default=*\n[keyfile]\nunmanaged-devices=interface-name:lan0;interface-name:nas*;interface-name:switch0;interface-name:ap*;interface-name:uur*\n' \
    > /etc/NetworkManager/conf.d/test.conf
