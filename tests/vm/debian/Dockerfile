# The disk of a small virtual machine that boots with systemd, for testing the package as installed.
FROM node:24-trixie-slim
RUN arch=$(dpkg --print-architecture) && apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
  systemd systemd-sysv dbus polkitd libpam-systemd login passwd sudo iproute2 procps kmod udev e2fsprogs \
  linux-image-cloud-$arch initramfs-tools zstd curl openssl bsdutils $([ $arch = amd64 ] || echo chromium-headless-shell) \
  libasound2t64 libatk-bridge2.0-0t64 libatk1.0-0t64 libatspi2.0-0t64 libcairo2 libcups2t64 libexpat1 libgbm1 \
  libglib2.0-0t64 libnspr4 libnss3 libpango-1.0-0 libvulkan1 libx11-6 libxcb1 libxcomposite1 libxdamage1 \
  libxext6 libxfixes3 libxkbcommon0 libxrandr2 && rm -rf /var/lib/apt/lists/*
RUN systemctl mask systemd-networkd-wait-online.service getty@tty1.service serial-getty@ttyS0.service serial-getty@ttyAMA0.service && systemctl enable systemd-networkd \
  && printf '[Match]\nName=en* eth*\n[Network]\nAddress=10.0.2.15/24\n' > /etc/systemd/network/lan.network \
  && useradd --create-home --shell /bin/bash --groups sudo ada
