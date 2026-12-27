# Relatório de validação — versão 1.0.1

Data: 26/12/2026. Máquina: notebook com CachyOS (kernel 7.3.9), Hyprland
0.57.2, Waybar 0.16, BlueZ 5.88, GTK 4.24.2, Rust 1.99.1, adaptador Bluetooth interno.

## Executado e aprovado

| Verificação | Resultado |
| --- | --- |
| `cargo fmt --check` | sem diferenças |
| `cargo clippy --all-targets --all-features -- -D warnings` | sem avisos |
| Testes de unidade | 63 de 63 |
| BlueZ simulado (`tests/bluez_mock.rs`) | 7 de 7 (na 1.0.0, repetidos 15 vezes) |
| Serviço isolado (`tests/daemon.rs`) | 7 de 7 (na 1.0.0, repetidos 40 vezes) |
| Captura com periféricos virtuais (`tests/capture_uinput.rs`) | 10 de 10 |
| `cargo build --release` | concluído |
| Pacote com `makepkg` | gerado e instalado com o pacman |
| `install.sh` e `uninstall.sh --tudo` (na 1.0.0) | arquivos do usuário idênticos aos de antes |

Na máquina real, com o adaptador real:

- o BlueZ aceitou o serviço HID e o anúncio, e voltou ao estado original ao encerrar;
- a unidade do systemd funcionou com todas as restrições;
- após `kill -9`, o serviço voltou sozinho; travado de propósito, foi reiniciado pelo cão
  de guarda;
- o ícone apareceu na bandeja do Waybar, e fechar a janela não parou o serviço.

Com um tablet Android, em uso real:

- pareamento, digitação, mouse e alternância por atalho e pela borda, nos dois sentidos;
- reconexão depois de uma queda do enlace;
- latência do rádio (ver [Desempenho](DESEMPENHO.md)).

O primeiro pareamento só ficou pronto na segunda tentativa. A causa não foi investigada.

## Não executado

- Conferência tecla a tecla do layout ABNT2, alcance e suspensão com o tablet conectado.
- Outros tablets e versões de Android.
- Latência de ponta a ponta.
- Configurações com mais de um monitor real.

## Roteiro para o tablet

1. Parear pela página Dispositivos e conferir o código nas duas telas.
2. Digitar `ação, você, ç ~ ^ / ? "` com o layout ABNT2; testar Ctrl+C e Ctrl+V.
3. Clicar, arrastar, rolar nos dois sentidos e usar o touchpad.
4. Alternar com uma tecla pressionada: nada pode ficar repetindo no tablet.
5. Desligar o Bluetooth do tablet enquanto o controla: o controle deve voltar em até 3 s.
6. Religar o Bluetooth e conferir a reconexão.
7. Suspender e retomar o computador.
8. Rodar `input-share benchmark --live` e anotar a ida e volta.
