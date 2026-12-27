#!/usr/bin/env bash
# Instala só para o usuário atual, em ~/.local, sem root.
# Para instalar no sistema, prefira o pacote: cd packaging && makepkg -si
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"

if [[ $EUID -eq 0 ]]; then
  echo "Execute como o seu usuário, e não como root." >&2
  exit 1
fi

data="${XDG_DATA_HOME:-$HOME/.local/share}"
units="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
bin="$HOME/.local/bin"

cargo build --release --locked

# Troca o binário com o serviço parado e o religa se ele estava ativo.
was_active=no
if systemctl --user --quiet is-active input-share.service; then
  was_active=yes
  systemctl --user stop input-share.service
fi

install -Dm755 -t "$bin" target/release/input-share target/release/input-share-gui
install -Dm644 -t "$data/icons/hicolor/scalable/apps" packaging/icons/input-share*.svg
install -Dm755 -t "$data/input-share" contrib/latencia-ble.sh
mkdir -p "$units" "$data/applications"
sed "s|/usr/bin/|$bin/|; s|/usr/share/doc/input-share/README.md|$PWD/README.md|" \
  packaging/input-share.service >"$units/input-share.service"
sed "s|^Exec=|Exec=$bin/|" packaging/io.github.inputshare.desktop \
  >"$data/applications/io.github.inputshare.desktop"
systemctl --user daemon-reload

[[ $was_active == yes ]] && systemctl --user start input-share.service

echo
echo "Instalado. Abra “Input Share” no menu ou execute: $bin/input-share-gui"
echo "Início automático (opcional): $bin/input-share autostart on"
case ":$PATH:" in
  *":$bin:"*) ;;
  *) echo "Aviso: $bin não está no PATH." ;;
esac
