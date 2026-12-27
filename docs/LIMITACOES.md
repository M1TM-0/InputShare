# Limitações

## Pouca variedade de aparelhos

Só um modelo de tablet foi usado até agora. O comportamento do Bluetooth
varia entre modelos e versões de Android, principalmente na reconexão. Os cenários que
faltam estão no [relatório de validação](VALIDACAO.md).

## Voltar pela borda do tablet

**Causa.** O protocolo HID só leva dados do mouse para o tablet. O Android não informa
onde está o cursor, e sem um aplicativo no tablet não há como saber.

**Solução adotada.** A ida pela borda é exata; a volta é pelo atalho.

**Alternativa experimental** (“Voltar pela borda”, desligada por padrão). Ao entrar
pela borda, o cursor é empurrado até o canto correspondente do tablet, e a partir daí
o programa estima quanto ele se afastou. Para voltar, é preciso um movimento longo e
contínuo em direção ao computador.

**Impacto.** A aceleração do Android é desconhecida, então o ponto de retorno pode
errar. A estimativa é conservadora: prefere exigir mais movimento a voltar sem querer.
Ajuste em `edge.return_distance`.

## Latência do rádio

O Bluetooth LE só transmite em instantes combinados, e quem decide o intervalo é o
Android. Com o padrão do Linux (30 a 50 ms), a meta de 20 ms de ponta a ponta não é
alcançável; com intervalos de 7,5 a 15 ms, é plausível. Veja
[Desempenho](DESEMPENHO.md).

## Por que Bluetooth LE e não o clássico

O HID clássico exigiria desativar o plugin de entrada do BlueZ, o que faria controles e
teclados Bluetooth clássicos deixarem de funcionar neste computador, além de pedir
root. O HOGP (HID sobre LE) usa só interfaces públicas do BlueZ. O preço é o intervalo
de conexão descrito acima.

## Outras

- **Um tablet por vez.** Vários podem ser autorizados, mas só um conecta.
- **Reconexão.** É sempre o Android que inicia; o computador apenas se anuncia. Alguns
  aparelhos só reconectam ao ligar a tela ou ao tocar no nome do computador.
- **Gestos do touchpad.** Movimento, clique, toque e rolagem funcionam. Pinça e gestos
  de três dedos não têm equivalente em um mouse HID.
- **Teclas do fabricante.** Brilho, modo avião e teclas especiais são tratadas pelo
  firmware ou por outro dispositivo e continuam no computador, assim como o botão de
  energia.
- **LEDs.** O Caps Lock do tablet é independente e não acende a luz do teclado.
- **Limites do relatório.** Até 12 teclas comuns simultâneas, 2 de mídia e 8 botões de
  mouse.
- **Atalhos do sistema.** Com o tablet no controle, Ctrl+Alt+F1…F12 e SysRq também vão
  para ele. Use o atalho de emergência primeiro.
- **Alternância pela borda** depende do Hyprland. O resto funciona em qualquer
  compositor Wayland.
- **Contas simultâneas.** O serviço pertence a um usuário; não há compartilhamento entre
  sessões.
