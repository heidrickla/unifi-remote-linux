# The disk of a virtual machine with a real GNOME desktop that signs "ada" in, for testing the
# packages as a person has them.
FROM ubuntu:26.10
COPY --from=node:24-trixie-slim /usr/local/bin/node /usr/local/bin/node
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
  systemd systemd-sysv dbus dbus-user-session polkitd pkexec libpam-systemd login passwd sudo iproute2 procps kmod udev \
  e2fsprogs linux-image-generic initramfs-tools zstd curl openssl bsdutils dracut-core- \
  gdm3 gnome-shell gnome-session gnome-settings-daemon gnome-keyring- gjs gir1.2-gtk-4.0 libgtk-4-1 xwayland fonts-dejavu-core \
  adwaita-icon-theme pipewire wireplumber libgl1-mesa-dri libegl-mesa0 \
  gstreamer1.0-pipewire gstreamer1.0-gl gstreamer1.0-plugins-base gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly \
  libadwaita-1-0 libasound2t64 libatk-bridge2.0-0t64 libatk1.0-0t64 libatspi2.0-0t64 libcairo2 libcups2t64 libexpat1 libgbm1 \
  libglib2.0-0t64 libnspr4 libnss3 libpango-1.0-0 libvulkan1 libx11-6 libxcb1 libxcomposite1 libxdamage1 \
  libxext6 libxfixes3 libxkbcommon0 libxrandr2 && rm -rf /var/lib/apt/lists/*
RUN useradd --create-home --shell /bin/bash --groups sudo ada \
  && printf '[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=ada\n' > /etc/gdm3/custom.conf \
  && systemctl set-default graphical.target && systemctl enable gdm3 \
  && (systemctl mask systemd-networkd-wait-online.service serial-getty@ttyS0.service || true) && systemctl enable systemd-networkd \
  && printf '[Match]\nName=en* eth*\n[Network]\nAddress=10.0.2.15/24\n' > /etc/systemd/network/lan.network
