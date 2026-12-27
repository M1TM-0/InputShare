# Arquitetura

Rust 2024, um único pacote com uma biblioteca e dois programas.

```
 teclado, mouse                                                tablet Android
      │ evdev / libinput                                            ▲
      ▼                                                             │ HOGP (BLE)
┌───────────────┐  relatórios  ┌────────┐   ┌──────────────┐   ┌──────────┐
│ capture       ├─────────────►│ outbox ├──►│ bluetooth::  ├──►│ bluetoothd│
│ (thread)      │              │ (fila) │   │ pump         │   │ (BlueZ)  │
│  └ router     │              └────────┘   └──────────────┘   └──────────┘
│  └ edge       │◄── comandos ──┐                                   ▲
└───────────────┘               │            ┌──────────────┐ D-Bus │
                            ┌───┴────┐◄──────┤ bluetooth::  ├───────┘
  janela, terminal ────────►│ daemon ├──────►│ Manager      │
  (socket Unix)      ipc    └────────┘       └──────────────┘
```

| Módulo | Responsabilidade |
| --- | --- |
| `hid` | Tabela de teclas do kernel para o HID, mapa e formato dos relatórios |
| `capture` | Periféricos: descoberta, conexão a quente, captura exclusiva |
| `router` | Estado das teclas, destino, atalhos, sensibilidade |
| `edge`, `hyprland` | Detecção da borda e geometria dos monitores |
| `outbox` | Fila limitada que agrupa apenas movimentos |
| `bluetooth` | Servidor GATT, anúncio, agente de pareamento e gerenciador |
| `daemon` | Une tudo, guarda a configuração, atende os clientes |
| `ipc` | Protocolo: um objeto JSON por linha |
| `desktop` | Notificações, bandeja, inibidor de ociosidade, systemd |
| `history`, `metrics` | Erros recentes e histogramas de latência |
| `src/main.rs` | Linha de comando e medição |
| `src/gui/` | Janela GTK 4, que é apenas um cliente do serviço |

## Decisões

**Captura em thread própria.** Assim o atalho de emergência não espera o D-Bus nem o
Bluetooth. Nada é lido enquanto não houver tablet pronto, e a captura exclusiva só
começa quando todas as teclas estão soltas; do contrário o compositor ficaria com uma
tecla presa.

**Posições físicas, não caracteres.** O mapeamento vai do código evdev ao uso HID, com a
mesma tabela do kernel, invertida e conferida em teste. O layout fica por conta do
Android. O modelo só muda duas teclas exclusivas do ABNT2.

**Reconciliação.** O gerenciador Bluetooth não segue uma sequência de passos: qualquer
sinal do BlueZ o faz reler o estado e corrigir a diferença. Reinício do bluetoothd,
suspensão e troca de adaptador passam pelo mesmo código.

**Envio por sinal, e não por `AcquireNotify`.** Em uma reconexão, o BlueZ mantém a
inscrição do tablet pareado e não chama a aplicação de novo; o descritor antigo morre e
nada mais seria enviado. O sinal `PropertiesChanged`, endereçado, não tem esse problema.

**Pareamento por LE.** Com o adaptador não visível e o anúncio visível, o BlueZ informa
que não há Bluetooth clássico, e o Android usa LE. Durante o pareamento, se
`Discoverable` ou `Pairable` precisarem mudar, os valores originais voltam ao final.

**Encerramento seguro.** Primeiro o controle volta ao computador, depois a fila escoa as
liberações e por fim o Bluetooth é desfeito.

## Testes

```sh
cargo test                    # unidade, BlueZ simulado e serviço isolado
cargo test --test capture_uinput -- --ignored --test-threads=1
```

O segundo cria periféricos virtuais em `/dev/uinput` e se restringe a eles; o teclado e
o mouse reais não são tocados. Os testes com D-Bus usam um barramento privado e exigem
`dbus-daemon`.

## Tradução

O texto em português é a chave. Para outro idioma, crie
`~/.local/share/input-share/i18n/<idioma>.toml`:

```toml
"Alternar controle" = "Switch control"
```

Por enquanto isso vale para a janela; mensagens do serviço e do terminal são em
português.
