# A GNOME desktop in a container, for tests/window/run.sh.
ARG SYSTEM=ubuntu:26.10
FROM ${SYSTEM}
COPY --from=node:24-trixie-slim /usr/local/bin/node /usr/local/bin/node
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
  gnome-shell gnome-shell-extension-appindicator gjs gir1.2-atspi-2.0 gir1.2-gtk-4.0 gir1.2-gdm-1.0 at-spi2-core dbus dbus-bin \
  pipewire wireplumber adwaita-icon-theme fonts-dejavu-core fonts-cantarell libgl1-mesa-dri libegl-mesa0 \
  libadwaita-1-0 libglib2.0-bin gsettings-desktop-schemas xdg-utils procps locales \
  && (apt-get install -y --no-install-recommends fonts-adwaita || true) \
  && locale-gen en_US.UTF-8 && rm -rf /var/lib/apt/lists/*
# Ubuntu's image has somebody with this number, Debian's has not.
RUN getent passwd 1000 > /dev/null || useradd --uid 1000 --create-home ada
