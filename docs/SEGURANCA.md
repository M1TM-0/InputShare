# Segurança

## Quem pode receber o que você digita

Um relatório só é enviado quando **todas** as condições valem:

1. o tablet está na lista de autorizados;
2. o enlace LE está criptografado, conferido no kernel;
3. ele ativou as notificações do teclado e do mouse;
4. o controle está no tablet.

As características HID exigem criptografia **com autenticação**. O pareamento aceita
apenas a comparação do código de seis dígitos (LE Secure Connections); métodos sem
proteção contra interceptação são recusados. Um aparelho não autorizado que tente usar
o serviço é desconectado. Se dois tablets autorizados conectarem, só um permanece.

O computador só fica visível durante os 3 minutos do pareamento.

## Dentro do computador

- **Barramento D-Bus.** Os relatórios são enviados ao BlueZ como sinais endereçados.
  Um sinal comum poderia ser lido por qualquer processo; há um teste que verifica isso.
- **Socket de controle.** Um socket Unix em um diretório 0700 do usuário, com
  conferência do usuário do outro lado. Não há porta de rede.
- **Registros.** Só estados e erros; nunca teclas. As mensagens internas da biblioteca
  de D-Bus, que conteriam os relatórios, são sempre descartadas.
- **Memória.** O processo desativa *core dumps* e a leitura por outros programas.
- **Configuração.** Arquivo 0600, gravado de forma atômica. Contém endereços e nomes dos
  tablets autorizados, sem segredos: as chaves ficam com o BlueZ.
- **Sem telemetria** e sem acesso à internet.

## Privilégios

O serviço roda como o seu usuário e recusa iniciar como root. A unidade do systemd
deixa o sistema de arquivos somente para leitura, permite apenas sockets Unix e
Bluetooth e filtra chamadas de sistema.

Ele precisa ler `/dev/input/event*`. `input-share udev-rules` gera regras para cada
aparelho, com `uaccess`: o acesso vale para quem está na sessão ativa.

**Vale saber:** qualquer permissão desse tipo, inclusive o grupo `input`, vale para
todos os programas do mesmo usuário, e não só para o Input Share. O grupo `input` é o
mais amplo, pois inclui todos os aparelhos e vale mesmo fora da sessão gráfica. Se você
só está nele por causa deste tipo de programa, as regras específicas são preferíveis.

## Nunca perder o controle

- A thread de captura não depende do Bluetooth nem do D-Bus: o atalho de emergência
  funciona mesmo com o resto travado.
- A captura é do kernel (`EVIOCGRAB`) e se desfaz quando o processo termina, por
  qualquer motivo.
- Um cão de guarda encerra o processo se ele travar, e o systemd o reinicia.
- Perda do enlace, tablet mudo por 3 s, suspensão ou fila cheia devolvem o controle.
- Ao alternar, todas as teclas e botões são soltos no tablet; e, ao conectar, também o
  que uma execução anterior possa ter deixado pressionado.

## Código `unsafe`

Proibido em todo o projeto, exceto em `src/sys.rs`. Esse arquivo reúne duas operações sem
equivalente seguro: a captura do touchpad e a lista de enlaces LE do kernel. Cada bloco
traz a justificativa ao lado.
