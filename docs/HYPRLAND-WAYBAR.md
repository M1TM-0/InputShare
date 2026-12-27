# Hyprland e Waybar

Nenhuma configuração é obrigatória: os atalhos do Input Share são lidos direto do
teclado e funcionam sem uma linha no Hyprland.

## Hyprland

**Evite conflitos.** Com o computador no controle, o Hyprland também vê o atalho. Não
use em `hl.bind` as mesmas combinações escolhidas no Input Share (por padrão
Ctrl+Alt+Espaço e Ctrl+Alt+Backspace).

**Atalho extra (opcional)**, na configuração em Lua:

```lua
hl.bind("SUPER + F9", hl.dsp.exec_cmd("input-share switch tablet"))
```

Esse atalho só serve para **ir** ao tablet. Para voltar, o Hyprland não recebe as
teclas; use os atalhos do próprio Input Share.

**Janela flutuante (opcional):**

```lua
hl.window_rule({ match = { class = "io.github.inputshare" }, float = true })
```

**Início automático.** Use `input-share autostart on`. A unidade faz parte de
`graphical-session.target`, que o UWSM ativa. Se a sua sessão não usa o UWSM nem ativa
esse alvo, inicie pelo Hyprland com o comando `input-share start`.

**Bloqueio de tela.** Enquanto o tablet é controlado, o serviço pede ao logind que não
considere o computador ocioso. O hypridle respeita o pedido, a menos que
`ignore_systemd_inhibit = true`.

**Borda da tela.** A posição do cursor e a geometria dos monitores vêm do socket do
Hyprland. Só bordas externas contam: a divisa entre dois monitores nunca alterna.

## Waybar

O ícone aparece sozinho no módulo `tray`:

| Ícone | Significado |
| --- | --- |
| apagado | nenhum tablet pronto |
| contorno claro | tablet conectado, controle no computador |
| tablet preenchido | controlando o tablet |

Clique abre a janela, clique do meio alterna e o botão direito abre o menu.

**Módulo de texto (opcional)**, para adicionar ao `config.jsonc`:

```jsonc
"custom/input-share": {
    "exec": "input-share status --waybar --follow",
    "return-type": "json",
    "on-click": "input-share switch",
    "on-click-right": "input-share-gui"
}
```

As classes para o CSS são `tablet`, `connected`, `disconnected` e `stopped`:

```css
#custom-input-share.tablet { background: #dedede; color: #0a0a0a; }
```
