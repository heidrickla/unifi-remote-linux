# The disk of a small virtual machine that boots with systemd and has kernel WireGuard.
FROM debian:trixie-slim
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
  systemd systemd-sysv systemd-resolved dbus iproute2 nftables wireguard-tools openssh-server openssh-client \
  iputils-ping procps kmod udev util-linux linux-image-cloud-amd64 initramfs-tools zstd && rm -rf /var/lib/apt/lists/*
RUN systemctl mask systemd-networkd-wait-online.service getty@tty1.service serial-getty@ttyS0.service systemd-timesyncd.service \
  && systemctl enable systemd-networkd systemd-resolved ssh
