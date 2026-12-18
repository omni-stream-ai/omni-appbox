{ pkgs ? import <nixpkgs> {} }:
pkgs.mkShell {
  packages = with pkgs; [
    cargo rustc rustfmt clippy
    ffmpeg imagemagick python3
    xorg-server xauth xdotool openbox dbus font-misc-misc
    qemu_kvm
  ];
}
