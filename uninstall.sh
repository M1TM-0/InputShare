#!/usr/bin/env bash
# Remove o que install.sh instalou. Nada mais é tocado.
#   ./uninstall.sh          mantém a configuração
#   ./uninstall.sh --tudo   apaga também ~/.config/input-share
set -euo pipefail

data="${XDG_DATA_HOME:-$HOME/.local/share}"
config="${XDG_CONFIG_HOME:-$HOME/.config}"

systemctl --user --quiet disable --now input-share.service 2>/dev/null || true

rm -f "$HOME/.local/bin/input-share" "$HOME/.local/bin/input-share-gui" \
  "$config/systemd/user/input-share.service" \
  "$data/applications/io.github.inputshare.desktop" \
  "$data/icons/hicolor/scalable/apps/input-share.svg" \
  "$data/icons/hicolor/scalable/apps/input-share-idle.svg" \
  "$data/icons/hicolor/scalable/apps/input-share-connected.svg" \
  "$data/icons/hicolor/scalable/apps/input-share-tablet.svg" \
  "$data/input-share/latencia-ble.sh"
rmdir "$data/input-share" 2>/dev/null || true
systemctl --user daemon-reload

if [[ ${1:-} == --tudo ]]; then
  rm -f "$config/input-share/config.toml"
  rmdir "$config/input-share" 2>/dev/null || true
  echo "Input Share e sua configuração foram removidos."
else
  echo "Input Share removido. A configuração continua em $config/input-share."
fi
echo "Pareamentos Bluetooth não foram alterados; remova o tablet com “bluetoothctl remove <endereço>”."
if [[ -e /etc/udev/rules.d/70-input-share.rules ]]; then
  echo "Se você instalou as regras udev: sudo rm /etc/udev/rules.d/70-input-share.rules"
fi
