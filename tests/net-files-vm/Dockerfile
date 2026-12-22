# The disk of a throwaway virtual machine with its own NetworkManager, WiFi radios, drives and users.
FROM debian:trixie-slim
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
  systemd systemd-sysv dbus dbus-user-session polkitd libpam-systemd login passwd iproute2 procps kmod udev e2fsprogs \
  linux-image-amd64 initramfs-tools zstd ca-certificates openssl \
  network-manager wpasupplicant hostapd iw wireless-regdb dnsmasq-base \
  samba smbclient cifs-utils gvfs gvfs-backends gvfs-daemons gvfs-fuse libglib2.0-bin \
  && rm -rf /var/lib/apt/lists/*
RUN systemctl mask systemd-networkd-wait-online.service NetworkManager-wait-online.service getty@tty1.service \
    smbd.service nmbd.service samba-ad-dc.service hostapd.service systemd-networkd.service \
  && useradd --create-home --shell /bin/bash --uid 1000 pat && useradd --create-home --shell /bin/bash --uid 1001 sam \
  && printf '[main]\nno-auto-default=*\n[keyfile]\nunmanaged-devices=interface-name:sw*;interface-name:ap*;interface-name:nas*\n' \
    > /etc/NetworkManager/conf.d/test.conf \
  && echo net-files > /etc/uur-test-machine
COPY test.service /etc/systemd/system/
RUN systemctl enable test.service
