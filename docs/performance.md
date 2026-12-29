# Desempenho do relay

Medições de quanto o relay gasta por ligação. Cada entrada diz o que foi
medido, como repetir a medição e o que ficou de fora.

---

## 29 de dezembro de 2026: e se os servidores fossem ARM

O último teste de 26 de dezembro (abaixo), com os mesmos relays na versão `0581159`, para saber o que mudava ao
trocar as t3.small por t4g.small, que têm processador ARM e os mesmos 2 núcleos e 2 GB.

**A velocidade do ARM é uma suposição, não foi medida.** O PC do teste não é ARM: cada servidor foi imitado como uma
t3.small com mais 35 % de processador. O valor vem de números publicados: a AWS anuncia
[40 % a mais no pico](https://aws.amazon.com/ec2/instance-types/t4/), e a Arm mediu
[até 35 % a mais no Redis](https://developer.arm.com/community/arm-community-blogs/b/servers-and-cloud-computing-blog/posts/redis-on-aws-graviton2),
noutras máquinas com o mesmo processador. Os relays continuam em t3.small.

| Servidores, em federação | Pessoas ao mesmo tempo | Em cada | Mensagens por segundo | Processador no limite | Sem memória às |
|---|---|---|---|---|---|
| 2 × t3.small (26/12) | 55 575 | 27 787 | 1 483 | 98 % | 57 907 |
| 2 × t4g.small | **60 392** | 30 196 | 1 761 | 99 % | 64 600 |
| 4 × t3.small (26/12) | 89 637 | 22 409 | 2 479 | 93 % | 100 442 |
| 4 × t4g.small | **110 066** | 27 516 | 3 252 | 80 % | 117 034 |

Até aos números da segunda coluna não houve falhas nem quedas.

- **Com dois servidores são mais 9 %,** menos do que o teste já variou entre corridas iguais (até 17 %). Mais processador
  serve de pouco quando a memória é a mesma: com 2 GB, acaba perto das 32 000 pessoas por servidor.
- **Com quatro são mais 23 %.** Três em cada quatro mensagens passam de um servidor para outro e gastam mais processador,
  que é o que aqui se aumentou. Parte da diferença vem da cópia das contas: em 26 de dezembro o teste parou a meio dela,
  e desta vez houve folga para a acabar.
- **Com as mesmas pessoas, sobra mais processador:** com 50 000 em dois servidores vai a 67 % em vez de 80 %, e com
  80 000 em quatro vai a 61 % em vez de 80 %.

É uma corrida de cada. Houve outra com dois servidores, que deu 64 647, e não conta: outro programa ocupava o PC e
desacertou a velocidade. Falta medir uma t4g.small a sério, e vale tudo o que está em "O que estes números não
garantem", abaixo.

---

## 26 de dezembro de 2026: pessoas ao mesmo tempo, com o processador mais bem imitado

O mesmo teste de 25 de dezembro (abaixo), com os relays na versão `0581159`. Mudou a forma de travar o
processador do PC à velocidade de uma t3.small. O limite do Docker deixava-o parado aos bocados e baixava
os resultados. Agora uma parte fixa de cada 2 ms fica ocupada em cada núcleo do servidor, e a velocidade é
medida e acertada antes de cada corrida (margem de 5 %).

| Servidores | Cada um | Pessoas ao mesmo tempo | Mensagens por segundo | O que chegou ao limite |
|---|---|---|---|---|
| 1 | 2 núcleos, 2 GB | 33 508 | 975 | a memória, com o processador a 90 % |
| 2, em federação | 2 núcleos, 2 GB | **46 602** (23 301 em cada) | 1 304 | o processador, a 88 %: os áudios atrasam-se primeiro |
| 1 | 4 núcleos, 8 GB | 55 443 | 1 400 | o processador; a memória ficou em 2,6 GB |

As mensagens por segundo contam textos, áudios, reações e recibos. Até estes números não houve falhas.
Nestas corridas, dois servidores aguentaram 1,4 vezes o que aguentou um, porque metade das mensagens dá
trabalho aos dois.

### Antes e depois das correções de 25 de dezembro

O mesmo teste, com os mesmos dois servidores em federação:

| Versão | Pessoas ao mesmo tempo | Mensagens por segundo |
|---|---|---|
| `f50ffb1`, contas no disco, antes das correções | 28 601 | 798 |
| `0581159`, com as correções | **46 602** | 1 304 |

São mais 63 %. Na versão antiga as mensagens foram-se atrasando a partir das 28 601 pessoas, até 14 segundos
às 35 801, sem falhas nem quedas. Aí o teste foi parado à mão.

### Um, dois e quatro servidores, medidos da mesma maneira

Para caberem quatro servidores no mesmo PC, cada um passou a usar os dois lados de um só núcleo
(hyper-threading), com a velocidade acertada 12 % abaixo da dos testes de cima.

| Servidores de 2 núcleos e 2 GB | Pessoas ao mesmo tempo | Em cada | Mensagens por segundo | Processador |
|---|---|---|---|---|
| 1 | 28 847 | 28 847 | 854 | 100 % |
| 2, em federação | 55 575 | 27 787 | 1 483 | 98 % |
| 4, em federação | **89 637** | 22 409 | 2 479 | 93 % |

O teste com quatro foi feito duas vezes a esta velocidade: 88 398 e 89 637. Sem os 12 % a menos deu 111 062.
Com quatro, três em cada quatro mensagens passam de um servidor para outro, e cada um aguenta menos.

As duas maneiras de medir não dão o mesmo: com dois servidores, uma deu 46 602 e a outra 55 575. O site e o
README usam a segunda, que é a do último teste e a que se pode comparar com um e com quatro servidores.

### O que os dados mostram

- **A cópia das contas calha a meio do teste.** Cinco minutos depois de arrancar, o relay verifica os ficheiros
  e faz a cópia do `contas.db`. Durante cerca de 40 segundos gasta mais do dobro do processador, e os áudios
  passam de 40 para 800 ms ou mais. As 46 602, as 88 398 e as 89 637 pessoas foram atingidas durante essa
  cópia, por isso o limite sem ela pode ser maior. Nos relays a cópia corre às 03:00, com muito poucas contas.
  Com centenas de milhares vai pesar, e convém fazê-la mais devagar.
- **O HAProxy gasta cerca de metade do processador** de cada servidor, e mais memória do que o relay: 478 MB contra 353,
  com 25 000 pessoas. Tratar do TLS no próprio relay é onde há mais a ganhar.
- **Entre servidores:** 95 % dos áudios chegam em 132 ms quando vão para outro servidor e em 62 ms dentro do
  mesmo, com 55 000 pessoas em dois.

### Como crescer

Juntam-se relays pequenos, em vez de trocar por um maior: juntam-se aos poucos, sem trocar de máquina, e se um
parar, as contas dos outros continuam a funcionar. Mais memória só ajuda um servidor sozinho, e pouco, porque o
processador já estava a 90 %.

### O que estes números não garantem

É uma corrida de cada, e com o travão antigo o mesmo programa variou até 17 % entre corridas. Continua a
ser uma simulação: sem rede real, sem telemóveis lentos e sem os créditos de processador das t3. O travão
dos relays fica nas 15 000 ligações em cada um.

---

## 25 de dezembro de 2026: quantas pessoas e quantas contas

Os números de pessoas ao mesmo tempo desta secção foram medidos com um travão do processador que os
baixava. Para isso valem os de 26 de dezembro, acima. Os das contas no disco mantêm-se.

Testes num PC com contas de teste, sem tocar nos relays. Cada servidor simulado corre o que os relays
correm (HAProxy com TLS, relay e Redis), com 2 núcleos travados à velocidade medida numa t3.small,
1,5 GB de memória e 3 ms por gravação no disco.

### Pessoas ao mesmo tempo

Entra gente sem parar (60 pessoas por segundo em cada relay, depois das primeiras 5 000). Cada pessoa
manda uma mensagem por minuto: 60 % texto, 20 % áudio de 10 segundos, 20 % reação, com recibos. Conta
como aguentar: sem falhas, 95 % dos textos em menos de 1 segundo e 95 % dos áudios em menos de 5.

| Relays | Versão | Pessoas ao mesmo tempo | Por relay |
|---|---|---|---|
| 1 | contas no disco, antes das correções | 12 799 | 12 799 |
| 1 | menos consultas e gravações juntas | 21 800 | 21 800 |
| 2, em federação | a mesma | 37 605 | 18 802 |
| 2, em federação | com a entrega direta | **42 984** | **21 492** |

Com dois relays, metade das mensagens passa de um para o outro e dá trabalho aos dois. Com 42 402
pessoas passavam por segundo 418 textos, 144 áudios, 149 reações e 561 recibos; os textos demoravam
10 ms (metade) e 56 ms (95 %). O limite é o processador, a cerca de 90 %. Acima dele as mensagens
atrasam-se, primeiro os áudios. O travão de 15 000 ligações por relay fica abaixo disso.

### O que mudou no relay

- **Consultas:** preparam-se uma só vez.
- **Filas vazias:** o relay sabe de memória que filas estão vazias, e na dúvida lê o disco.
- **Gravações:** com mais de 100 escritas por segundo, o grupo junta as que chegam em 15 ms, em vez de 2.
- **Entrega direta:** com mais de 100 mensagens por segundo, quem está ligado e sem nada à espera recebe
  a mensagem sem ela ir ao disco. Se não a confirmar em 0,4 segundos, é gravada. O relay só responde
  "aceite" com a mensagem confirmada ou gravada.
- **Entre relays:** uma mensagem para uma conta que se sabe estar no outro vai logo para lá.

Processador do relay, do HAProxy e do Redis juntos, em percentagem de um núcleo, com 7 000 pessoas já
ligadas (outra máquina, só serve para comparar; entre medições iguais varia cerca de 5 %): 43 % antes,
24 % com as três primeiras mudanças. A entrega direta, medida noutra altura e com menos carga, baixou
de 20,7 % para 17,3 %.

**Porque são 15 ms e não 25 (26/12/2026):** com um só relay e 4 000 pessoas ligadas, juntar durante 25 ms
baixava o relay e o HAProxy de 50,5 % para 46,9 % de um núcleo. Com dois relays em federação, em quatro
corridas seguidas (15, 25, 25 e 15 ms) do teste de cima, não se viu diferença, e ficou nos 15:

| Espera | Pessoas ao mesmo tempo | Processador, entre 10 000 e 30 000 pessoas |
|---|---|---|
| 15 ms | 42 994 e 35 792 | 79,6 % e 78,3 % |
| 25 ms | 42 995 e 42 406 | 78,6 % e 77,6 % |

O próprio teste varia: o mesmo programa, com os mesmos 15 ms, aguentou 42 994 pessoas numa corrida e 35 792
noutra. Uma corrida anterior, com 25 ms, ficou nas 36 996. Os números da primeira tabela são de uma só
corrida cada.

### Contas no disco

Cada disco de teste tinha 18,3 GB livres, como um relay com 30 GB.

| Relays | Contas até encher o disco | Ligadas ao mesmo tempo |
|---|---|---|
| 1 | 713 765 | 25 000, sem falhas |
| 2 | **1 366 652** | 50 000, sem falhas |

Com a reserva de 2 GB (`RELAY_DB_MIN_FREE_MB`), os dois relays deixaram de aceitar contas novas às
1 185 806. Para planear contam-se 375 mil por relay de 30 GB, para sobrar espaço para a cópia diária, os
anexos e as mensagens: são cerca de 7 KB por conta no `contas.db`, mais 16 KB das cópias de recuperação
dos dois relays, mais a cópia diária.

### O que ficou de fora

- **A AWS a sério:** a velocidade da t3.small foi imitada. As t3 têm créditos de processador: a 90 %
  durante horas, a máquina pode ser abrandada ou custar mais.
- **A rede:** tudo correu na mesma máquina. Com telemóveis reais as confirmações demoram mais, e uma
  parte das mensagens volta a passar pelo disco.
- **As contas** foram criadas por ordem de ID, e o conteúdo das cópias só reservou o espaço.

---

## 24 de dezembro de 2026: contas e mensagens à espera no disco

As contas e as filas passam do Redis (memória) para duas bases SQLCipher no disco de cada relay, e o
relay só responde "aceite" depois do `fsync`. Antes e depois na mesma máquina (4 vCPU, 16 GB, a mesma
do gerador de carga), relay e Redis em `--release`. As correções de 25 de dezembro, acima, baixaram o
processador e mudaram a forma de juntar as escritas.

### Envio e entrega

`relaybench`, mensagens de 4 KB, contas já registadas, 10 s depois de 3 s de aquecimento, entrega
imediata (`--wait-secs 2`). O `fsync` desta máquina demora 0,2 a 0,6 ms; nos relays demora 3 ms. Por
isso há uma terceira coluna, com 2,8 ms a mais em cada `fsync`: é a que mostra o que esperar nos relays.
Valores p50 / p95 / p99, em ms:

| Carga | | Antes (Redis) | Depois | Depois, com o `fsync` dos relays |
|---|---|---|---|---|
| 300 mensagens/s (300 pares) | resposta a um envio | 0,7 / 1,0 / 1,4 | 3,6 / 4,6 / 5,3 | **7,7 / 10,6 / 11,9** |
| | ponta a ponta | 1,1 / 1,5 / 1,9 | 4,3 / 5,4 / 6,0 | **8,5 / 11,4 / 12,6** |
| 900 mensagens/s (300 pares) | resposta a um envio | 0,7 / 1,2 / 1,7 | 3,8 / 5,6 / 9,1 | **9,5 / 15,1 / 21,5** |
| | ponta a ponta | 1,1 / 1,8 / 2,5 | 4,7 / 6,7 / 10,9 | **11,0 / 18,0 / 25,3** |
| 2 000 mensagens/s (400 pares) | resposta a um envio | 0,8 / 1,5 / 2,6 | 4,8 / 8,3 / 10,0 | **12,1 / 17,5 / 20,7** |
| | ponta a ponta | 1,2 / 2,3 / 3,7 | 6,3 / 11,1 / 14,1 | **14,6 / 21,0 / 25,2** |
| 4 000 mensagens/s (400 pares) | resposta a um envio | 1,7 / 7,3 / 17,2 | 33,8 / 66,4 / 88,9 | **43,6 / 80,5 / 101,1** |

Mensagens perdidas ou repetidas: 0 em todas. A 4 000 por segundo os destinatários passam do limite de
pedidos por minuto (antes e depois), por isso a ponta a ponta não diz nada do relay. Com os 400 pares a
enviar sem parar, o relay aceitou 4 370 mensagens por segundo antes e 4 120 depois.

Para uma pessoa a diferença não se nota: são uns 10 ms, e a rede até ao relay leva 50 a 60 ms. Em
troca, uma mensagem aceite já não se perde se a máquina parar de repente. Com o Redis
(`appendfsync everysec`) podia perder-se o último segundo.

CPU do relay e do Redis juntos, em percentagem de um núcleo: 27 % antes e 41 % depois a 300 por segundo,
67 % e 88 % a 900, 127 % e 161 % a 2 000. A diferença é a cifra das bases. A 2 000 mensagens por
segundo já é mais de uma vCPU e meia, das duas que um relay tem.

### Quantas escritas vão em cada grupo

Uma mensagem dá duas escritas: guardar e confirmar. O relay junta numa transação (um `fsync`) as que
chegam em 2 ms, até 200, e as que chegaram durante o `fsync` anterior. Com o `fsync` dos relays:

| Mensagens por segundo | `fsync` por segundo | Escritas por grupo | Das quais, envios |
|---|---|---|---|
| 300 | 155 | 4 | 2 |
| 900 | 137 a 153 | 12 a 13 | 6 a 7 |
| 2 000 | 116 | 35 | 17 |
| 4 000 | 45 | 137 | 89 |

Com 3 ms por `fsync` e uma escrita de cada vez, um relay não passava de cerca de 300 escritas por
segundo, ou 150 mensagens.

### Memória e disco

Contas com 100 one-time prekeys, token das notificações e cópia de recuperação. A memória do relay é
medida depois de pedir o bundle e gastar uma prekey a 40 000 delas.

| | 50 000 contas | 100 000 contas |
|---|---|---|
| Antes: memória do Redis | 405 MB | 801 MB (não cabe nos 512 MB dos relays) |
| Antes: memória do relay | 13 MB | 13 MB |
| Depois: memória do Redis | 7 MB | 7 MB |
| Depois: memória do relay, ao arrancar / em uso | 17 / 52 MB | 19 / 52 MB |
| Depois: `contas.db` | 321 MB | 642 MB |
| Passar do Redis para o disco (o relay só abre a porta no fim) | 24 s | 46 s |
| Memória do relay durante essa passagem | 146 MB | 261 MB |

São cerca de 6,7 KB por conta no `contas.db`, contra 8 KB de memória no Redis. A cópia diária ocupa
outro tanto, e enquanto a nova se faz há duas. Num relay o que mais espaço leva são as cópias de
recuperação: um ficheiro de 8 a 16 KB por conta, guardado nos dois relays.

### Para repetir

```bash
./scripts/relay-medir.sh disco -- --pairs 50 --rate 5 --size 4096 --secs 20 --wait-secs 2
```

O atraso a mais no `fsync` foi posto por uma biblioteca só desta medição, que não está no repositório.

### O que ficou de fora

- **A máquina dos relays:** a t3.small tem duas vCPU e o CPU dela pode ser limitado quando se gastam os
  créditos. Os tempos são desta máquina, com o `fsync` dos relays imitado.
- **TLS e rede:** como nas outras medições, o HAProxy e a rede não entram.

---

## 29 de outubro de 2026: teste de carga com 32 500 pessoas

Máquina limitada a 2 processadores e 1,8 GB. Pessoas ligadas ao mesmo tempo, a trocar mensagens,
áudios e recibos.

| | |
|---|---|
| Pessoas ligadas ao mesmo tempo | 32 500 |
| Mensagens, áudios e recibos por segundo | mais de 1 000 |
| Erros | nenhum, até a máquina chegar ao limite |

Antes dele, o relay passou a gastar menos memória por ligação (CHANGELOG, 29/10). Depois dele, o
`maxconn` do HAProxy ficou no travão do relay mais 3000, com `maxsslrate 300`
(`deploy/aws/setup-ec2.sh`). Esta entrada é só o resumo: o relatório completo não está no
repositório.

---

## 22 de outubro de 2026: abuso (encher o Redis)

Teste de abuso controlado: `server/examples/abuso.rs`. Relay de teste em 127.0.0.1:9550 com um
Redis que usa o `deploy/redis/qt-redis.conf` de produção (ACL e `noeviction`), mas com
`maxmemory 64mb` e a porta 6390. Antes e depois do ataque, duas contas normais trocam uma mensagem.

```
cargo run -p qt_server --example abuso -- --relay ws://127.0.0.1:9550 --modo descartaveis --ligacoes 20 --msgs 300
cargo run -p qt_server --example abuso -- --relay ws://127.0.0.1:9550 --modo contas --contas 10 --msgs 300
```

| Ataque (build de debug, 2 núcleos) | Antes da correção | Depois |
|---|---|---|
| 20 chaves descartáveis, 6000 × 15 KB para IDs inventados | 4007 aceites (60 MB) em 45 s; Redis cheio; contas normais deixam de se registar | 0 aceites; contas normais OK |
| 20 tokens de notificações de 4 KB sem conta | aceites | recusados |
| 10 contas com prova de trabalho (0,24 s cada), 300 × 15 KB cada | (igual) | 3000 aceites (45 MB) em 26 s; contas normais OK |

O ataque sem custo ficou fechado. Estes números são de outubro e já não valem: desde então há limites por conta e por
fila, as filas passaram para o disco (25/12/2026) e o espaço está repartido entre contas novas e antigas (29/12/2026).
Os limites de hoje estão em `docs/protocol-spec.md`, secção 11.

Em produção, depois de atualizar o relay, um teste pequeno (1 ligação, até 10 mensagens, nada fica
guardado se for recusado):

```
cargo run --release -p qt_server --example abuso -- --relay wss://relay.sealerapp.com --pin <pin> --modo descartaveis
```

---

## 16 de outubro de 2026: entrega imediata (`WaitMessages`)

As apps perguntavam ao relay se havia mensagens de 3 em 3 s; uma mensagem
esperava em média ~1,5 s na fila só por isso. Com `WaitMessages`, o
destinatário fica à espera numa ligação própria e o relay responde no instante
em que a mensagem chega.

Medido com `relaybench` (3 pares, 0,5 mensagens/s por remetente, 30 s), relay e
Redis em `--release` na mesma máquina, sem atraso de rede:

| | Perguntar de 3 em 3 s (antes) | Entrega imediata |
|---|---|---|
| Ponta a ponta, p50 / p95 / máx. | 1 011 / 2 035 / 2 042 ms | **0,96 / 1,3 / 3,5 ms** |
| Tempo médio de entrega medido pelo relay (até ao `Ack`) | 1 016 ms | **0 ms** (arredondado) |
| Pedidos de mensagens em 30 s | 69 | 58 |

Com telemóveis reais soma-se a rede (uma ida e volta ao relay, ~50 a 60 ms de
Lisboa à Suécia) e o tempo do telemóvel a decifrar e guardar. Antes, a app
real mediu ~2 100 ms; o esperado agora é algumas centenas de milissegundos ou
menos.

Correção do mesmo dia: durante uma espera o relay não lia a ligação, por isso
o pong a um ping só saía quando a espera acabava (até 25 s depois). A app
Android (OkHttp, ping de 25 em 25 s) podia dar a ligação como morta e religar.
Agora o relay continua a ler durante a espera: o pong sai em menos de 1 ms
(teste `ping_a_meio_de_uma_espera_tem_resposta_logo`).

A linha de estatísticas passa a ter `pedidos_espera` (pedidos `WaitMessages`
recebidos: apps em modo imediato), a mediana e o p95 do tempo de entrega. A
média é muito sensível a mensagens para quem não estava a olhar para a app
(contam até 60 s); a mediana mostra a mensagem típica.

Para repetir (o relay mede `entrega_media_ms` em `RELAY_STATUS_FILE`):

```bash
cargo build --release -p qt_server --bin relay_server --example relaybench
./target/release/examples/relaybench --relay ws://127.0.0.1:9443 --pairs 3 --rate 0.5 --poll-ms 3000 --secs 30
./target/release/examples/relaybench --relay ws://127.0.0.1:9443 --pairs 3 --rate 0.5 --wait-secs 20 --secs 30
```

---

## 15 de outubro de 2026: menos idas ao Redis por mensagem

Três alterações no relay, sem mudar o protocolo nem os dados guardados:
guardar uma mensagem passa de 4 para 2 idas ao Redis (pipeline); confirmar
mensagens deixa de ler a fila inteira e apaga-as num só pedido; e cada pedido
de mensagens lê 16 entradas da fila em vez de 100.

Medido com `scripts/relay-medir.sh` (relaybench: envelopes opacos, 50 pares de
ligações autenticadas, o mais depressa possível, 20 s), relay e Redis em
`--release` na mesma máquina que o gerador de carga (2 vCPU, 7,8 GB):

| | Antes | Depois |
|---|---|---|
| Mensagens de 200 B por segundo | 14 400 a 14 700 | **16 900** |
| Mensagens de 4 KB por segundo | 5 000 a 5 070 | **6 040** |
| Resposta a um envio, 200 B (p50 / p99) | 3,3 / 7,4 ms | **2,8 / 6,0 ms** |
| Ponta a ponta, 200 B (p95 / p99) | 23 / 26 ms | **9,5 / 18 ms** |
| Ponta a ponta, 4 KB (p95 / p99) | 31 / 36 ms | **26 / 32 ms** |
| CPU com fila acumulada (4 000 msg/s): relay / Redis | 55 % / 27 % | **39 % / 15 %** |
| CPU com mensagens de 12 KB em fila: relay / Redis | 46 % / 18 % | **38 % / 13 %** |

Entre duas medições iguais, os resultados variam cerca de 2 %. O gerador de
carga usa os mesmos 2 vCPU, por isso os números absolutos subestimam o relay;
servem para comparar antes e depois. Ligações paradas a pedir mensagens de 3 em
3 s (5 000 ligações) custam o mesmo de antes: ~14 KB por ligação e cerca de
0,06 ms de CPU do relay por pedido.

Para repetir: `./scripts/relay-medir.sh 4k -- --pairs 50 --size 4096 --secs 20`.

---

## 15 de outubro de 2026: imagens e GIFs

Tempo de cada passo de um anexo, num PC, com o relay na mesma máquina (sem rede
real: num telemóvel, enviar e descarregar dependem sobretudo da rede; cifrar,
verificar e ler demoram 3 a 5 vezes mais):

| Tamanho | Cifrar | Enviar ao relay | Descarregar | Verificar | Ler para o ecrã |
|---|---|---|---|---|---|
| 300 KB (foto comprimida) | 3 ms | 7 ms | 8 ms | 4 ms | 0,5 ms |
| 5 MB | 28 ms | 63 ms | 86 ms | 18 ms | 10 ms |
| 25 MB (máximo) | 114 ms | 0,30 s | 0,43 s | 83 ms | 51 ms |

As apps enviam 8 blocos de 40 KB seguidos antes de esperar pelas respostas.
Com o algoritmo de Nagle ativo no relay, cada resposta pequena ficava retida à
espera do ACK do cliente e enviar 25 MB demorava 3,6 s; o relay passou a
desligá-lo (`TCP_NODELAY`) em todas as ligações. Teste: `server/tests/attachments_e2e.rs`
(o mesmo caminho, em `--release`, com um ficheiro de 25 MiB).

---

## 15 de outubro de 2026: a app deixa de abrandar com o histórico

Três consultas à base de dados percorriam o histórico inteiro sempre que eram
chamadas, por isso demoravam mais a cada mensagem guardada. Foram acrescentados
dois índices (`messages_by_msg_id` e o parcial `messages_unread`) e a lista de
conversas passou a ler a última mensagem de cada contacto pelo índice. As bases
existentes ganham os índices sozinhas ao abrir.

Tempo de cada operação no núcleo (chamada pelos bindings, num PC; num telemóvel
médio conta com 3 a 5 vezes mais), com poucas mensagens por ler:

| Operação | 0 mensagens | 12 000 mensagens, antes | 12 000 mensagens, depois |
|---|---|---|---|
| Receber uma mensagem e confirmar o envio | 4,8 ms | 17,5 ms | **5,1 ms** |
| Marcar a conversa como lida | 0,5 ms | 24,9 ms | **0,6 ms** |
| Lista de conversas | 0,1 ms | 16,7 ms | **2,5 ms** |
| Enviar uma mensagem | 2,1 ms | 3,2 ms | 3,1 ms |
| Página de 50 mensagens | 0,2 ms | 0,5 ms | 0,7 ms |

O teste `storage/tests/query_plans.rs` confirma que estas consultas usam os índices.

---

## 15 de outubro de 2026: ligação ao Redis partilhada

Até aqui, o relay abria uma ligação TCP nova ao Redis em cada pedido. Passou a
usar uma só ligação partilhada (`redis::aio::ConnectionManager`), que volta a
ligar sozinha se o Redis reiniciar. Mesmo teste da entrada seguinte (10 000
ligações a pedir mensagens de 3 em 3 s, mesma máquina):

| | Antes | Depois |
|---|---|---|
| Ligações abertas / falhas | 10 000 / 0 | 10 000 / 0 |
| Pedidos respondidos | ~3 300 por segundo | ~3 300 por segundo |
| Memória do relay | 139 MB | 138 MB |
| Memória do Redis | 11 MB | 7 MB |
| CPU do relay | 33 % de um núcleo (~0,10 ms por pedido) | **17 %** (~0,05 ms por pedido) |
| CPU do Redis | 21 % (~0,06 ms por pedido) | **7 %** (~0,02 ms por pedido) |
| **CPU total** | **54 %** de um núcleo | **24 %** (−56 %) |

Reinício do Redis com o relay ligado (200 ligações a pedir mensagens de 0,5 em
0,5 s, Redis desligado durante 5 s): os pedidos ficaram em espera durante a
falha, houve 1 erro interno e, assim que o Redis voltou, tudo continuou sem
erros e sem reiniciar o relay.

---

## 15 de outubro de 2026: 10 000 ligações em simultâneo

### Resultado

| | 10 000 ligações a pedir mensagens de 3 em 3 s (como as apps abertas) | 10 000 ligações paradas |
|---|---|---|
| Ligações abertas ao mesmo tempo | **10 000 de 10 000, 0 falhas** | **10 000 de 10 000, 0 falhas** |
| Memória do relay (RSS) | **139 MB** no total, **~14 KB por ligação** | 137 MB, ~13 KB por ligação |
| Memória do Redis | 11 MB | 7 MB |
| Pedidos respondidos | ~3 300 por segundo, **0 erros** (298 154 no total) | - |
| CPU do relay | 33 % de um núcleo, cerca de **0,10 ms por pedido** | 0 % |
| CPU do Redis | 21 % de um núcleo, cerca de 0,06 ms por pedido | 0 % |

O relay arranca com 4 MB de memória. Cada ligação acrescenta cerca de 14 KB.
Uma ligação parada não gasta CPU: o custo de CPU vem dos pedidos que as apps
fazem enquanto estão abertas.

### Como foi medido

- Relay (`relay_server`, compilado em `--release`) e Redis na mesma máquina:
  2 vCPU Intel Xeon @ 2,10 GHz, 8 GB de RAM, Linux.
- Cliente: `server/examples/conntest.rs`. Cada ligação faz o mesmo caminho que
  as apps: WebSocket → handshake Noise XX → autenticação por assinatura → um
  pedido de mensagens a cada 3 s (o intervalo das apps), cifrado com Noise.
- Memória: `VmRSS` de `/proc/<pid>/status` com todas as ligações abertas.
- CPU: tempo de CPU do processo (`utime + stime` de `/proc/<pid>/stat`) a meio
  do teste, durante 45 s.

Para repetir:

```bash
redis-server --port 6390 --save '' --appendonly no --daemonize yes
head -c 32 /dev/urandom > /tmp/contas-chave   # desde 25/12/2026 (as contas ficam em /tmp/dados)
ulimit -n 20000
RELAY_BIND_ADDR=127.0.0.1:9450 REDIS_URL=redis://127.0.0.1:6390 \
  NOISE_KEY_PATH=/tmp/relay_noise_key.bin RELAY_DB_KEY_FILE=/tmp/contas-chave RELAY_MAX_CONNECTIONS=20000 \
  RELAY_MAX_UNREGISTERED=0 RELAY_NEW_ACCOUNTS_PER_MIN=0 \
  cargo run --release -p qt_server --bin relay_server &
# Sem conta, as ligacoes do conntest ficariam no grupo limitado: RELAY_MAX_UNREGISTERED=0 tira-o.
# Para medir com muitas contas novas ou muitos bytes: RELAY_SEND_PER_MIN_NEW, RELAY_SEND_DAILY_MB,
# RELAY_SEND_DAILY_MB_NEW (0 = sem limite) e RELAY_EGRESS_MB_PER_SEC (0 = sem limite).

# noutro terminal (tambem com ulimit -n 20000):
cargo run --release -p qt_server --example conntest -- \
  --relay ws://127.0.0.1:9450 --conns 10000 --poll-ms 3000 --secs 90
# com --poll-ms 0 as ligacoes ficam abertas mas paradas
```

### O que ficou de fora (e muda os números reais)

- **TLS:** em produção, o proxy de TLS (`wss://`, hoje o HAProxy, antes o Caddy)
  gasta memória e CPU próprios por ligação, que não entram nesta medição (ver
  "Na AWS" abaixo).
- **Rede real:** cliente e relay correram na mesma máquina. Com telemóveis em
  redes móveis, o sistema operativo guarda mais dados em memória por ligação.
- **Máquina:** o CPU usado não é o da instância da AWS. Os valores de CPU são
  uma indicação, não uma garantia para outra máquina.
- **Uma só identidade:** nestas medições todas as ligações usaram a mesma. Desde
  25/12/2026 cada ligação do `conntest` tem a sua conta, como nas apps. Não houve
  envio de mensagens nem de recibos, só os pedidos de mensagens das apps abertas
  (o caso mais frequente). Para envios e latência de ponta a ponta ver
  `server/examples/loadtest.rs`.

### Configuração necessária para tantas ligações

Por omissão, o relay aceita até 4 096 ligações (`RELAY_MAX_CONNECTIONS`). O
serviço `deploy/systemd/qt-relay.service` já sobe o limite de ficheiros abertos
para 65 536 (`LimitNOFILE`); sem isso, o systemd limitava o relay a cerca de
1 024 ligações. Para mais de 4 096 ligações em simultâneo, sobe
`RELAY_MAX_CONNECTIONS` em `/etc/qt/relay.env` (o `setup-ec2.sh` põe 15 000 na primeira instalação e mantém o valor nas
atualizações; o travão decidido a 30/11/2026 é 15 000 por relay, uma ligação por app aberta).

### Na AWS (t3.small, 18/10/2026)

Teste com `conntest` a partir de um PC em Portugal contra o relay em Estocolmo
(`wss://`, com TLS real), cada ligação a pedir mensagens de 3 em 3 s. Memória
medida no servidor com `ps` e `free`.

| Ligações | Resultado |
|---|---|
| 4 000 (180 s) | 4 000 abertas, 0 falhas |
| 6 000 (60 s) | 5 977 no pico, 0 falhas |
| 10 000 (60 s) | 7 988 no pico, 24 falhas (fechos por tempo esgotado na abertura) |

Com 4 000 ligações estáveis: o **Caddy** passou de 67 para ~616 MB
(**~137 KB por ligação**) e o relay quase não mudou. Ou seja, quase toda a
memória ia para o proxy de TLS, e os 2 GB acabavam perto das 8 000 ligações.
O CPU ficou com folga com as ligações abertas; só sobe quando entram milhares
no mesmo segundo (TLS + Noise + autenticação). A firewall da AWS não cortou
nada (`conntrack_allowance_exceeded: 0`).

Por isso o `setup-ec2.sh` passou a usar o **HAProxy** (com certbot) em vez do
Caddy.

Repetido com o HAProxy (mesmo teste, a partir do mesmo PC): **~40 KB por ligação**
no total da máquina (HAProxy, relay e sistema), **8 000 ligações sem falhas** e
cerca de 12 000 a funcionar quando o router de casa deixou de aguentar (o limite
foi o router, não o servidor). O travão `RELAY_MAX_CONNECTIONS` ficou em
**10 000** até haver um teste maior feito a partir da própria AWS. Depois disso,
o `setup-ec2.sh` passou também a desligar serviços que não fazem falta, a afinar
o TCP (buffers mais pequenos, mais portas locais) e a usar buffers de 8 KB no
HAProxy; estes valores ainda não foram medidos.

