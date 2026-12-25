# Building and testing

Build on Debian 13 or newer, with Rust, [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) and zig, and with `cmake clang nasm dpkg-dev pkgconf libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libwayland-dev libxkbcommon-dev libgtk-4-dev libadwaita-1-dev` installed:

    packaging/build.sh amd64      # or arm64, on an arm64 computer

A second word, `server` or `desktop`, builds only that part. The release workflow builds the two side by side and keeps the dependencies' builds in GitHub's cache; a tag reads the cache that a run started by hand on `main` leaves.

For Arch Linux, then run `packaging/arch/build.sh` on an Arch system with `base-devel`, as an ordinary user. It makes its packages from the `.deb` files in `dist`.

To install what you built, copy `dist` and `packaging/install.sh` to the computer and run there:

    sudo UNIFI_REMOTE_FROM=./dist sh install.sh

## Tests

- `cargo test --workspace` runs the unit tests. Accounts, VPN and the cloud are tested against `crates/mock-console`, a stand-in for a UniFi site.
- `tests/e2e` runs whole sessions between the agent, a stand-in relay (`tests/mock`) and a browser.
- `tests/vm` installs the packages in virtual machines: Debian 13, Ubuntu 26.10 and Arch Linux, and the text console of Debian 13 on arm64.

No test contacts Ubiquiti's servers. Where the code or the tests speak of the specification, they mean the author's own notes on how a client talks to a UniFi site.

A tag `v<version>` builds every package on GitHub and puts them in a draft release.
