pkgname=parch-installer
pkgver=0.1.0
pkgrel=13
pkgdesc="Native Rust GTK4/libadwaita system installer for Parch Linux"
arch=('x86_64')
url="https://parchlinux.com"
license=('GPL-3.0-or-later')
depends=(
  'gtk4'
  'libadwaita'
  'polkit'
  'arch-install-scripts'
  'btrfs-progs'
  'dosfstools'
  'e2fsprogs'
  'gptfdisk'
  'grub'
  'refind'
  'efibootmgr'
  'os-prober'
  'parted'
  'pciutils'
  'rsync'
  'smartmontools'
  'squashfs-tools'
  'util-linux'
)
makedepends=(
  'rust'
  'cargo'
  'blueprint-compiler'
  'pkgconf'
  'mold'
)
optdepends=(
  'ntfs-3g: NTFS resize probe improvements for Windows Dual-Boot'
)
backup=('etc/parch-installer/config.toml')

prepare() {
  cd "$startdir"
  export CARGO_HOME="${CARGO_HOME:-$srcdir/cargo}"
  cargo fetch --locked --target "$(rustc -vV | sed -n 's/host: //p')"
}

build() {
  cd "$startdir"
  export CARGO_HOME="${CARGO_HOME:-$srcdir/cargo}"
  cargo build --frozen --release --bins
}

check() {
  cd "$startdir"
  export CARGO_HOME="${CARGO_HOME:-$srcdir/cargo}"
  cargo test --frozen
}

package() {
  cd "$startdir"
  install -Dm755 target/release/parch-installer "$pkgdir/usr/bin/parch-installer"
  install -Dm755 target/release/parch-worker "$pkgdir/usr/bin/parch-worker"

  install -Dm644 data/defaults.toml "$pkgdir/usr/share/parch-installer/defaults.toml"
  install -Dm644 resources/assets/parch-logo.svg "$pkgdir/usr/share/icons/hicolor/scalable/apps/org.parchlinux.Installer.svg"
  install -Dm644 data/org.parchlinux.Installer.desktop "$pkgdir/usr/share/applications/org.parchlinux.Installer.desktop"
  install -Dm644 data/org.parchlinux.Installer.policy "$pkgdir/usr/share/polkit-1/actions/org.parchlinux.Installer.policy"

  install -d "$pkgdir/etc/parch-installer/conf.d" "$pkgdir/etc/parch-installer/plugins"
  cat <<'EOF' > "$pkgdir/etc/parch-installer/config.toml"
# ISO-specific overrides for parch-installer go here.
# Drop-in files can also be placed in /etc/parch-installer/conf.d/*.toml.
#
# Example:
# [distro]
# name = "Parch Linux"
# edition = "Hyprland"
EOF
}
