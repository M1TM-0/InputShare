# Input Share

Usa o teclado e o mouse deste computador Linux em um **tablet Android**, por
Bluetooth, sem cabos, internet, root ou aplicativo no tablet. Para o Android, o
computador é um teclado e mouse Bluetooth comum.

- Alterna com um atalho global, pela janela, pela bandeja, pela linha de comando ou
  levando o mouse até a borda da tela.
- Feito para Hyprland e Wayland, sem depender do X11.
- Serviço leve em segundo plano; a janela pode ficar fechada.
- Só envia eventos a tablets que você autorizou, por um enlace criptografado.

> **Estado da validação.** Testado em um notebook (CachyOS, Hyprland 0.57.2, BlueZ
> 5.88) com um tablet Android: pareamento, digitação, mouse e alternância funcionam em
> uso real. Outros aparelhos e alguns cenários ainda não foram testados; veja o
> [relatório](docs/VALIDACAO.md).

## Requisitos

- Linux com BlueZ (testado com a versão 5.88) e um adaptador Bluetooth 4.0+ que aceite
  o papel de periférico (`input-share diagnose` verifica).
- GTK 4.12 ou mais novo, libinput e systemd.
- Tablet Android com Bluetooth LE.
- Para compilar: Rust 1.89 ou mais novo.

## Instalação

**Pacote (Arch, CachyOS):**

```sh
cd packaging
makepkg -si
```

**Só para o seu usuário, sem root** (instala em `~/.local`):

```sh
./install.sh
```

### Permissão para ler o teclado e o mouse

Execute `input-share diagnose`. Se nenhum periférico estiver acessível, gere regras
que valem apenas para os seus aparelhos e só para quem está usando o computador:

```sh
input-share udev-rules | sudo tee /etc/udev/rules.d/70-input-share.rules
sudo udevadm control --reload
sudo udevadm trigger --subsystem-match=input
```

Quem já está no grupo `input` não precisa disso.

## Primeiro uso: parear o tablet

1. Abra **Input Share** no menu (ou `input-share-gui`). O serviço inicia sozinho.
2. Em **Dispositivos**, clique em **Parear tablet**. O computador fica visível por 3
   minutos.
3. No tablet: **Configurações → Dispositivos conectados → Parear novo dispositivo** e
   toque no nome do computador. Em alguns modelos o caminho é
   **Configurações → Conexões → Bluetooth**.
4. O mesmo código de seis dígitos aparece nas duas telas. Compare e confirme **nas
   duas**.
5. Pressione **Ctrl + Alt + Espaço** para controlar o tablet, e de novo para voltar.

No Android, escolha o layout em **Configurações → Sistema → Teclado físico**:
“Português (Brasil)” para ABNT2 ou “Inglês (EUA)”. É o Android que transforma as
teclas em caracteres.

Pelo terminal, o equivalente é `input-share start` e `input-share pair`.

## Como voltar ao computador

| Situação | O que acontece |
| --- | --- |
| **Ctrl + Alt + Espaço** | Alterna |
| **Ctrl + Alt + Backspace** | Emergência: sempre volta ao computador |
| Tablet desligado, fora de alcance ou sem responder por 3 s | Volta sozinho |
| Serviço encerrado, travado ou com falha | O kernel libera o teclado e o mouse |

Os dois atalhos podem ser mudados em **Configurações**.

## Linha de comando

```
input-share status [--json|--waybar] [--follow]
input-share devices              tablets, teclados e mouses
input-share scan                 busca aparelhos por perto
input-share pair                 pareia um tablet
input-share connect | disconnect
input-share switch [computer|tablet]
input-share authorize | forget <endereço>
input-share input <identificador> on|off
input-share config [show | path | set <chave> <valor>]
input-share diagnose
input-share benchmark [--live]
input-share start | stop | autostart on|off
```

## Problemas comuns

- **O tablet não encontra o computador.** Mantenha a página Dispositivos em modo de
  pareamento e o tablet na tela de busca. Rode `input-share diagnose`.
- **Pareou, mas não digita.** Remova o pareamento nos **dois** aparelhos e pareie de
  novo.
- **Não reconecta sozinho.** Toque no nome do computador na lista de Bluetooth do
  tablet. Quem inicia a conexão é sempre o Android.
- **Acentos ou símbolos trocados.** O layout do Android precisa ser igual ao do teclado.
- **Cursor com atraso.** Veja o ajuste de intervalo em
  [Desempenho](docs/DESEMPENHO.md).

## Remoção

Pacote: `sudo pacman -R input-share`. Instalação local: `./uninstall.sh`, ou
`./uninstall.sh --tudo` para apagar também a configuração. Se criou a regra udev,
apague `/etc/udev/rules.d/70-input-share.rules`. Nada mais do sistema é alterado.

## Documentação

- [Hyprland e Waybar](docs/HYPRLAND-WAYBAR.md)
- [Limitações](docs/LIMITACOES.md)
- [Desempenho](docs/DESEMPENHO.md)
- [Segurança](docs/SEGURANCA.md)
- [Arquitetura](docs/ARQUITETURA.md)
- [Relatório de validação](docs/VALIDACAO.md)

## Licença

GPL-3.0-or-later. Veja [LICENSE](LICENSE).
