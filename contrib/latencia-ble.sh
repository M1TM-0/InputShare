#!/usr/bin/env bash
# Ajuste opcional do intervalo de conexão Bluetooth LE pedido pelo computador.
#
# O padrão do Linux é de 30 a 50 ms, o que sozinho soma até 50 ms de espera por
# relatório. "aplicar" pede de 11,25 a 15 ms; "minimo" pede 7,5 ms, o menor valor do
# Bluetooth LE. O tablet decide se aceita.
#
# A mudança vale para as próximas conexões LE do adaptador, inclusive de outros
# periféricos, e se desfaz sozinha ao reiniciar o computador ou o adaptador.
set -euo pipefail

usage() {
  echo "uso: $0 ler | sudo $0 aplicar|minimo|restaurar  [índice do adaptador, padrão 0]" >&2
  exit 2
}

action="${1:-}"
index="${2:-0}"
[[ $index =~ ^[0-9]+$ ]] || usage

set_interval() { # mínimo e máximo, em unidades de 1,25 ms (16 bits, little-endian)
  [[ $EUID -eq 0 ]] || { echo "é preciso usar sudo" >&2; exit 1; }
  timeout 5 btmgmt --index "$index" set-sysconfig -v "0017:2:$1" "0018:2:$2" </dev/null
}

read_interval() {
  # O btmgmt não termina sozinho sem um terminal; por isso o limite de tempo.
  { timeout 3 btmgmt --index "$index" read-sysconfig </dev/null || true; } |
    awk '/^Type: 0x0017/ { n = "mínimo" } /^Type: 0x0018/ { n = "máximo" }
         n { v = $NF; lo = substr(v, 1, 2); hi = substr(v, 3, 2)
             printf "%s: %.2f ms\n", n, (strtonum("0x" hi) * 256 + strtonum("0x" lo)) * 1.25; n = "" }'
}

case "$action" in
  ler) ;;
  aplicar) set_interval 0900 0c00 ;;
  minimo) set_interval 0600 0600 ;;
  restaurar) set_interval 1800 2800 ;;
  *) usage ;;
esac
read_interval
[[ $action == ler ]] || echo "Reconecte o tablet para o novo intervalo valer."
