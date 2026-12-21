pkgname=parch-installer
pkgver=0.1.0
pkgrel=29
pkgdesc="Native Rust GTK4/libadwaita system installer for Parch Linux"
arch=('x86_64')
url="https://parchlinux.com"
license=('AGPL-3.0-or-later')
depends=(
  'gtk4'
  'libadwaita'
  'polkit'
  'arch-install-scripts'
  'btrfs-progs'
  'cryptsetup'
  'dosfstools'
  'e2fsprogs'
  'gptfdisk'
  'lvm2'
  'mdadm'
  'efibootmgr'
  'os-prober'
  'parted'
  'pciutils'
  'rsync'
  'smartmontools'
  'squashfs-tools'
  'util-linux'
  'xfsprogs'
)
makedepends=(
  'rust'
  'cargo'
  'blueprint-compiler'
  'pkgconf'
  'mold'
)
optdepends=(
  'grub: GRUB bootloader installation support'
  'refind: rEFInd EFI boot manager installation support'
  'ntfs-3g: NTFS resize probe and shrink support for Dual-Boot'
  'chntpw: experimental Windows UTC registry tweak (reged) for dual-boot clock sync'
  'tpm2-tss: TPM2 automatic LUKS2 disk unlock via systemd-cryptenroll'
  'fatresize: FAT32 EFI partition resizing support'
)
backup=('etc/parch-installer/config.toml')

prepare() {
  cd "$startdir"
  cargo fetch --locked --target "$(rustc -vV | sed -n 's/host: //p')"
}

build() {
  cd "$startdir"
  cargo build --frozen --release --bins --workspace
}

check() {
  cd "$startdir"
  cargo test --frozen --workspace
}

package() {
  cd "$startdir"
  install -Dm755 target/release/parch-installer "$pkgdir/usr/bin/parch-installer"
  install -Dm755 target/release/parch-worker "$pkgdir/usr/bin/parch-worker"

  install -Dm644 crates/core/data/defaults.toml "$pkgdir/usr/share/parch-installer/defaults.toml"
  install -Dm644 data/com.parchlinux.installer.svg "$pkgdir/usr/share/icons/hicolor/scalable/apps/com.parchlinux.installer.svg"
  install -Dm644 data/com.parchlinux.installer.desktop "$pkgdir/usr/share/applications/com.parchlinux.installer.desktop"
  install -Dm644 data/com.parchlinux.installer.policy "$pkgdir/usr/share/polkit-1/actions/com.parchlinux.installer.policy"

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
