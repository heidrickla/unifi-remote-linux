# The disk of a virtual machine with Arch Linux and a real GNOME desktop that signs "ada" in, for
# testing the packages as a person has them.
FROM archlinux:latest
RUN pacman -Syu --noconfirm --needed base linux mkinitcpio zstd sudo polkit openssl nodejs \
  gdm gnome-shell gnome-session gnome-settings-daemon gjs gtk4 libadwaita xorg-xwayland ttf-dejavu adwaita-icon-theme mesa \
  pipewire wireplumber gst-plugin-pipewire gst-plugins-base gst-plugins-bad gst-plugins-ugly \
  alsa-lib at-spi2-core cairo libcups expat glib2 nspr nss pango vulkan-icd-loader libx11 libxcb libxcomposite \
  libxdamage libxext libxfixes libxkbcommon libxrandr && pacman -Scc --noconfirm
# The image leaves manuals and documents out of what it installs; a computer does not.
RUN sed -i '/^NoExtract/d' /etc/pacman.conf \
  && printf 'MODULES=(virtio_pci virtio_blk virtio_gpu ext4)\nHOOKS=(base udev modconf block filesystems)\n' > /etc/mkinitcpio.conf \
  && kernel=$(ls /usr/lib/modules) && cp /usr/lib/modules/$kernel/vmlinuz /boot/vmlinuz-linux && mkinitcpio -k $kernel -g /boot/initrd.img-linux
RUN printf 'Defaults lecture=never\n%%wheel ALL=(ALL:ALL) ALL\n' > /etc/sudoers.d/wheel && chmod 440 /etc/sudoers.d/wheel \
  && useradd --create-home --shell /bin/bash --groups wheel ada \
  && mkdir -p /etc/gdm && printf '[daemon]\nAutomaticLoginEnable=True\nAutomaticLogin=ada\n' > /etc/gdm/custom.conf \
  && systemctl set-default graphical.target && systemctl enable gdm systemd-networkd \
  && systemctl mask systemd-networkd-wait-online.service systemd-firstboot.service serial-getty@ttyS0.service \
  && printf '[Match]\nName=en* eth*\n[Network]\nAddress=10.0.2.15/24\n' > /etc/systemd/network/lan.network
