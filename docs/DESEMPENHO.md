# Desempenho

## Três números diferentes

| Nome | O que é | Origem |
| --- | --- | --- |
| **Interna** | Do carimbo do kernel até a entrega ao BlueZ | Medida |
| **Transporte** | Do BlueZ até o tablet | Estimada: metade da ida e volta medida |
| **Ponta a ponta** | Da tecla até a imagem no tablet | Não medida pelo programa |

A ida e volta é uma leitura GATT que o tablet responde, feita uma vez por segundo só
enquanto ele é controlado. A ponta a ponta exige filmar o teclado e a tela do tablet a
240 quadros por segundo e contar os quadros.

## Resultados

Notebook com CachyOS (kernel 7.3.9), versão de produção, máquina em uso
normal. `input-share benchmark --samples 2000`, quatro execuções. O percurso vai de um
mouse virtual no kernel até um segundo processo que recebe pelo barramento D-Bus do
sistema, no lugar do BlueZ:

| | Mediana | p99 | Máximo |
| --- | --- | --- | --- |
| Cliques | 80 a 96 µs | 192 a 256 µs | 491 µs |
| Movimentos | 128 a 160 µs | 384 a 448 µs | 846 µs |

A meta interna, abaixo de 1 ms, foi atingida em todas as 16 000 amostras. Os
percentis vêm de um histograma com faixas de até 25%, arredondados para cima.

Serviço ocioso, sem tablet: 10 MB de memória, 10 ms de processador em 20 s (0,05%) e
cerca de uma troca de contexto por segundo. A janela aberta usa cerca de 120 MB;
fechada, nada.

Rádio, com um tablet Android (ida e volta medida, uso real):

| Intervalo pedido | Mediana | Pior caso | Amostras |
| --- | --- | --- | --- |
| 30 a 50 ms (padrão do Linux) | 82 ms | 471 ms | 211 |
| 11,25 a 15 ms | 29 ms | 48 ms | 38 |
| 7,5 ms | 20 a 25 ms | 34 ms | 48 |

Nas duas últimas medições, o canal de áudio entre o tablet e o computador também estava
desligado. A de 7,5 ms já usa o ritmo de envio de 4 ms da versão 1.0.1. **A latência de ponta a ponta continua sem medição.** Para medir o seu caso,
use `input-share benchmark --live`.

## Reduzir a latência do rádio

O intervalo de conexão costuma ser a maior parte do atraso. A página Diagnóstico mostra
o valor negociado. O Linux pede de 30 a 50 ms por padrão; para pedir de 11,25 a 15 ms:

```sh
sudo /usr/share/input-share/latencia-ble.sh aplicar    # ou contrib/latencia-ble.sh
```

Para pedir 7,5 ms, o mínimo do Bluetooth LE, troque `aplicar` por `minimo`. Reconecte
o tablet em seguida. `restaurar` volta ao padrão, e reiniciar o computador
também. Afeta as novas conexões LE de todos os aparelhos deste adaptador e gasta um
pouco mais de bateria do tablet.

Para deixar permanente, por sua conta, em `/etc/bluetooth/main.conf`:

```ini
[LE]
MinConnectionInterval=9
MaxConnectionInterval=12
```

(As unidades são de 1,25 ms; 6 equivale a 7,5 ms.)

Ajudam também: desligar **Áudio** nos detalhes deste computador, no Bluetooth do
tablet; tablet perto do computador, Wi-Fi em 5 GHz (o de 2,4 GHz disputa o mesmo
rádio) e desligar a economia de energia do tablet.

## Como o caminho crítico funciona

- Uma thread própria espera eventos com `epoll`; não há consultas periódicas.
- Teclas e cliques saem imediatamente e em ordem. Só movimentos são agrupados, no
  mínimo a cada 4 ms. Com o rádio lento, esse tempo cresce conforme o intervalo ou a ida
  e volta medida, para não formar fila.
- Movimentos agrupados são **somados**, e o que não cabe em um relatório segue no
  próximo: a distância total nunca se perde.
- A fila tem 256 posições. Se encher, o controle volta ao computador em vez de perder a
  liberação de uma tecla.
