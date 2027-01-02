# Relay atrás de TLS (wss://)

O `relay_server` fala WebSocket + Noise em TCP simples e, por omissão, escuta só
em `127.0.0.1:9443`. O TLS é terminado por um proxy inverso; os clientes ligam
por `wss://`. O Noise (com *pinning* da chave estática do relay) continua por
cima do TLS como segunda camada, independente da PKI.

## Na AWS: HAProxy pelo `deploy/aws/setup-ec2.sh`

O script instala e configura tudo numa EC2 com Ubuntu 24.04: Redis, relay, a chave das contas,
relay das chamadas (UDP 443) e o HAProxy com o certificado Let's Encrypt (certbot, renovação
automática):

```bash
sudo bash setup-ec2.sh relay.exemplo.org      # sem nome: <ip-com-hifenes>.sslip.io
```

Depois da primeira vez, guarda uma cópia da chave das contas fora do relay (ver "A chave").

O HAProxy (`/etc/haproxy/haproxy.cfg`, escrito pelo script; não regista nada):

* `:443` com TLS → `127.0.0.1:9443` (relay). `/call` → `127.0.0.1:9445` (relay das chamadas,
  quando o UDP está bloqueado), `/fed` → `127.0.0.1:9446` só para os IPs dos relays de
  `/etc/qt/federacao.json` (os outros recebem 403) e `/estado.json` → `127.0.0.1:9444`.
* `:80` só para o desafio do Let's Encrypt e o salto para `https`, com um teto de 500 ligações.
* Por IP, nas duas portas: no máximo 100 ligações abertas e 100 novas a cada 10 s.
* `timeout tunnel 1h` para as ligações WebSocket abertas.
* **Travões:** `maxconn` = travão do relay + 3000 (no global e no backend do relay) e
  `maxsslrate 300` (handshakes TLS novos por segundo). O travão do relay é
  `RELAY_MAX_CONNECTIONS` em `/etc/qt/relay.env` (15 000 nos relays de produção; cada app aberta
  usa uma ligação). Correr o script de novo mantém os valores; para os mudar:

```bash
sudo RELAY_MAX_CONNECTIONS=15000 bash setup-ec2.sh
sudo HAPROXY_MAXCONN=30000 HAPROXY_MAXSSLRATE=400 bash setup-ec2.sh
```

O que os serviços só têm em memória (quem está ligado, os IPs das ligações, as chaves) não vai para o
disco: o relay, o relay das chamadas, o Redis e o HAProxy correm sem swap (`MemorySwapMax=0`) e sem
ficheiros de core dump. A swap de 2 GB que o script cria serve só para compilar. No fim, o script diz
"Memoria dos servicos: nada na swap".

Com outro proxy (nginx, por exemplo), usar `proxy_http_version 1.1;
proxy_set_header Upgrade $http_upgrade; proxy_set_header Connection "upgrade";` e um
`proxy_read_timeout` ≥ 300 s, igual ao `idle_timeout` do relay.

O relay sozinho:

```bash
(umask 077; head -c 32 /dev/urandom > contas-chave)     # só da primeira vez
REDIS_URL=redis://127.0.0.1:6379 NOISE_KEY_PATH=/var/lib/qt/relay_noise_key.bin \
  RELAY_DB_KEY_FILE=contas-chave ./relay_server
# imprime a chave pública Noise -> usar como "chave do relay" (pinning) na app
```

Na app: URL `wss://relay.exemplo.org` + chave pública de pinning.

## Notas
* O Redis deve escutar só em localhost/rede privada, com um utilizador ACL só
  com os comandos do relay (`deploy/redis/qt-redis.conf`).
* O proxy vê o tráfego já cifrado pelo Noise; o conteúdo continua E2EE.
* `ws://` só é aceite no cliente Rust para loopback (ou com `allow_insecure_ws`
  em testes) e na build *debug* Android.

## Deploy na AWS (EC2): isolamento de rede

Topologia: Internet → `443/tcp` → HAProxy (TLS) → `127.0.0.1:9443` relay → `/var/lib/qt/dados`
(contas e filas, SQLCipher) e `127.0.0.1:6379` (Redis).
Ficam expostas a 443 TCP, a 80 TCP (desafio do Let's Encrypt) e a 443 UDP (relay das chamadas).

1. **Security Group da EC2**: inbound apenas `443/tcp`, `80/tcp` e `443/udp` de `0.0.0.0/0`;
   SSH só a partir do teu IP (ou nenhum, usando SSM Session Manager). **Nunca** abrir `6379`, `9443`,
   `9445` nem `9446`.
2. **Redis**: `deploy/redis/qt-redis.conf` com `bind 127.0.0.1 -::1`, `protected-mode yes`,
   utilizador `default` desligado e utilizador `qt-relay` com ACL mínima (só os comandos e o
   prefixo de chaves do relay). Confirmar com `sudo ss -tlnp | grep 6379`.
   O Redis guarda em disco um histórico de tudo o que gravou. O `qt-redis-historico.timer`
   reescreve-o uma vez por dia, para o que foi apagado sair também do disco. Ver a última vez:
   `systemctl list-timers qt-redis-historico.timer`.
3. **Relay**: `deploy/systemd/qt-relay.service` + `/etc/qt/relay.env`. O próprio binário recusa
   arrancar se `RELAY_BIND_ADDR` não for loopback ou se `REDIS_URL` apontar para fora da máquina
   (exceções só com `QT_ALLOW_PUBLIC_BIND=1` / `QT_ALLOW_REMOTE_REDIS=1` + `rediss://`).
4. **Clientes**: o transporte Rust só aceita `wss://` em builds de release (até `ws://localhost`
   é recusado); `ws://` em loopback só existe em builds de debug para os testes locais.
   A app Android release já só aceita `wss://` (network_security_config + verificação no código).

## Contas e mensagens à espera

Desde 25/12/2026 ficam no disco, em duas bases SQLCipher na pasta `/var/lib/qt/dados`:

* `contas.db`: chaves públicas e one-time prekeys, token das notificações, idade da conta, índice das
  cópias de recuperação, banimentos, acesso por conta e o que a federação sabe de cada uma.
* `filas.db`: mensagens à espera e as marcas de conta apagada, banida e desbanida.

No Redis fica o que é de todos ou dura pouco: denúncias, Comunidade, contagem dos anexos, ordens do
operador já vistas, medalhas retiradas e o interruptor do acesso.

O relay só responde "aceite" depois de a escrita estar no disco (fsync) ou, com muito movimento, depois
de o destinatário ligado confirmar que a recebeu (`RELAY_DIRECT_MS`). As escritas que chegam juntas vão
no mesmo grupo.

| Variável | Omissão | Para quê |
|---|---|---|
| `RELAY_DB_DIR` | `dados/` ao lado da chave Noise (`/var/lib/qt/dados`) | Pasta das duas bases |
| `RELAY_DB_KEY_FILE` | a que o systemd entrega | Ficheiro da chave, para correr sem systemd |
| `RELAY_QUEUE_MAX_TOTAL_MB` | 1024 | Todas as filas juntas; acima disto, "fila do destinatário cheia" |
| `RELAY_DB_MIN_FREE_MB` | 2048 | Com menos espaço livre do que isto, o relay não aceita contas novas; quem já tem conta continua |
| `RELAY_DB_GROUP_MS` | 15 | Com mais de 100 escritas por segundo, quanto se espera para juntar mais no mesmo grupo (até 100). Poupa processador; é o que uma mensagem pode demorar a mais. Com pouco movimento espera-se 2 ms |
| `RELAY_DIRECT_MS` | 400 | Com mais de 100 mensagens por segundo, quem está ligado recebe-as sem passarem pelo disco; é quanto se espera pela confirmação antes de gravar (até 1000). 0 grava sempre |

### A chave

São 32 bytes em `/etc/qt/contas-chave` (do root, 0400). O `setup-ec2.sh` cria-a uma vez, antes de haver
contas no disco, e nunca a muda. O systemd entrega-a ao relay (`LoadCredential`): não passa por
variáveis de ambiente nem pelos registos. Cada relay tem a sua.

**Guarda uma cópia fora do relay.** Sem ela as contas não se conseguem ler, nem as da cópia diária. No
teu computador:

```bash
(umask 077; ssh -i <chave.pem> ubuntu@<ip> 'sudo cat /etc/qt/contas-chave' > contas-chave-<relay>)
stat -c %s contas-chave-<relay>      # tem de dar 32
```

Para a repor:

```bash
ssh -i <chave.pem> ubuntu@<ip> 'sudo sh -c "umask 377; cat > /etc/qt/contas-chave" && sudo systemctl reset-failed qt-relay; sudo systemctl restart qt-relay' < contas-chave-<relay>
```

O que isto protege: um dos ficheiros que saia sozinho do relay (uma cópia da pasta, um envio por
engano). O que não protege: a chave e as bases estão na mesma máquina e no mesmo disco, por isso quem
tenha root no relay, ou uma cópia do disco inteiro (um *snapshot*), tem as duas coisas. O conteúdo das
mensagens continua cifrado de ponta a ponta em qualquer caso.

### Se o relay não arrancar

O relay nunca cria uma base vazia por cima de uma que falta ou que não abre: não arranca e diz porquê.

```bash
sudo journalctl -u qt-relay -n 50 -o cat | grep 'erro fatal' | tail -n 1
```

| O que diz | O que fazer |
|---|---|
| `chave das contas (...): o ficheiro nao existe` ou `tem de ter 32 bytes` | Repor a chave guardada fora do relay |
| `a chave das contas nao e a desta base` | A chave é de outro relay ou foi trocada: repor a certa |
| `ja houve uma base em ... e agora falta contas.db` | Repor a cópia diária |
| `contas.db esta estragado` | Repor a cópia diária |
| `filas.db esta estragado` ou `falta filas.db` | Ver o fim de "Cópia diária" |
| `O disco esta cheio` | Libertar espaço (`df -h /`). O relay volta a tentar de 2 em 2 s e arranca sozinho |

### Cópia diária

Todos os dias às 03:00 (UTC) o relay faz uma cópia do `contas.db` em `/var/lib/qt/dados/contas-copia.db`,
com a mesma chave, e confere-a antes de a trocar pela anterior. Fica só a última. Se não houver espaço
para ela mais a reserva (`RELAY_DB_MIN_FREE_MB`), não se faz e fica um `AVISO` no registo. Cinco minutos
depois de arrancar, o relay lê as duas bases todas e, se alguma estiver estragada, avisa também.

Para trocar o `contas.db` pela cópia:

```bash
sudo bash /opt/qt-src/deploy/aws/base.sh repor-copia
```

O relay pára, repõe a cópia e volta a arrancar. As one-time prekeys da cópia podem já ter sido entregues:
saem todas, e as apps mandam outras. As contas apagadas e banidas depois da cópia continuam apagadas e
banidas. O resto do que mudou desde a cópia perde-se: uma conta criada nesse dia volta a registar-se
sozinha quando a app abrir. O ficheiro que lá estava fica na pasta com o nome a acabar em
`.antes-de-repor-<data>`; apaga-o quando já não precisares dele.

A cópia está no mesmo disco: serve para um ficheiro estragado, não para um disco perdido. As filas não
têm cópia. Se for o `filas.db` a estragar-se, perdem-se as mensagens à espera: muda-lhe o nome e corre
o `repor-copia`, que cria um vazio e deixa as contas como estão.

```bash
sudo systemctl stop qt-relay && sudo mv -n /var/lib/qt/dados/filas.db /var/lib/qt/dados/filas.db.estragado-$(date +%s) && sudo bash /opt/qt-src/deploy/aws/base.sh repor-copia
```

### Passar do Redis para o disco, e voltar atrás

No primeiro arranque da versão com as contas no disco, o relay lê tudo do Redis, grava as duas bases,
confere as contagens e só depois apaga do Redis o que passou. A porta só abre no fim. Se parar a meio,
o arranque seguinte recomeça, sem perder nada nem entregar a mesma prekey duas vezes.

Para voltar à versão com as contas no Redis:

```bash
sudo bash /opt/qt-src/deploy/aws/base.sh voltar-ao-redis
```

Pára o relay, devolve ao Redis as contas, as filas e o resto (menos as one-time prekeys, que as apps
voltam a mandar) e põe a correr o último programa que tinha as contas lá, guardado pelo `setup-ec2.sh`
em `/usr/local/bin/qt-relay.redis`. As bases ficam na pasta com o nome a acabar em `.devolvida-<data>`.
Só funciona enquanto tudo couber na memória do Redis (512 MB): se não couber, diz que não deu e o relay
volta a arrancar com o disco.

**Nunca voltes a uma versão dessas sem este comando** (nem a compilar código antigo com o
`setup-ec2.sh`): o programa antigo arrancava sem conta nenhuma. Correr depois o `setup-ec2.sh` com a
versão nova volta a passar tudo para o disco.

### Mudar de máquina

Vão juntos, com o relay parado: `/var/lib/qt` (as duas bases, as cópias de recuperação e a chave
Noise), `/etc/qt` (com a chave das contas) e o Redis.

## Imagens e GIFs (anexos)

O relay guarda os anexos, já cifrados pelas apps, em ficheiros no disco e
apaga-os quando o destinatário os descarrega ou ao fim de 24 horas (um varrimento
de 10 em 10 minutos apanha os que ficaram para trás). Um envio tem 2 horas para acabar. Configuração em
`/etc/qt/relay.env` (exemplo em `deploy/systemd/qt-relay.env.example`):

| Variável | Omissão | Para quê |
|---|---|---|
| `RELAY_BLOB_DIR` | `anexos/` ao lado da chave Noise (`/var/lib/qt/anexos`) | Pasta dos ficheiros (o serviço só pode escrever em `/var/lib/qt`) |
| `RELAY_BLOB_MAX_TOTAL_MB` | 2048 | Total em disco; acima disto, anexos novos são recusados |
| `RELAY_BLOB_USER_DAILY_MB` | 1024 | Quota diária por utilizador (100 nos relays da SEALER, desde 29/12/2026); 20 MB nos primeiros 7 dias da conta |
| `RELAY_BLOB_MIN_FREE_MB` | 1024 | Espaço que fica sempre livre no disco |
| `RELAY_BLOBS=0` | | Desliga os anexos |

O utilizador `qt-relay` do Redis precisa dos comandos de hash, `DEL` e
`DECRBY` para os anexos; sem eles o envio de imagens falha com "erro interno"
(o teste `server/tests/redis_acl.rs` usa a lista de produção para o apanhar).

## Cópias de recuperação

As cópias (cifradas pela app, com chave das 12 palavras) ficam num ficheiro cada em
`/var/lib/qt/copias`; em `contas.db` fica só o índice. As que uma versão antiga ainda guardasse no
Redis passam para `contas.db`, e daí para um ficheiro quando a app abre. Ao mudar de máquina ou ao
fazer cópias de segurança, esta pasta e `/var/lib/qt/dados` vão juntas: uma sem a outra não chega.

| Variável | Omissão | Para quê |
|---|---|---|
| `RELAY_BACKUP_DIR` | `copias/` ao lado da chave Noise (`/var/lib/qt/copias`) | Pasta das cópias |
| `RELAY_BACKUP_MIN_FREE_MB` | 2048 | Espaço que fica sempre livre no disco; abaixo disto, não se gravam cópias novas |

Depois de um relay passar a guardar as cópias no disco, não voltes a uma versão anterior: essa não
lê os ficheiros.

Com federação, cada relay guarda as cópias das contas dos outros também: conta com o disco para as de
todos. Ao atualizar, um relay de cada vez; as cópias que já existem passam para o outro um minuto
depois de os dois estarem atualizados (ou na revisão do dia seguinte).

## Atualizar o relay

Um relay de cada vez, à espera de que o primeiro fique a funcionar:

```bash
sudo bash -c 'git -C /opt/qt-src fetch --depth 1 origin main && git -C /opt/qt-src reset --hard FETCH_HEAD && bash /opt/qt-src/deploy/aws/setup-ec2.sh'
```

O `setup-ec2.sh` recompila e reinicia o serviço, mantendo a chave Noise (o pin das apps não muda), a
chave das contas e a password do Redis. O relay só pára no fim, já com tudo compilado, durante uns
segundos. Se o código novo trouxer o próprio script mudado, continua com o novo. A compilação é feita na
instância: deixa espaço em disco (com 8 GB ficou quase cheio). Compila sempre com a versão do Rust do CI
(`RUST` no script) e com as versões exatas do `Cargo.lock`.

O programa que estava a correr fica em `/usr/local/bin/qt-relay.anterior` e
`qt-call-relay.anterior` (só se já tiver as contas no disco; o último com elas no Redis fica em
`qt-relay.redis`, ver acima). Para voltar atrás sem compilar:

```bash
for p in qt-relay qt-call-relay; do sudo cp -p /usr/local/bin/$p.anterior /usr/local/bin/$p.volta && sudo mv /usr/local/bin/$p.volta /usr/local/bin/$p; done
sudo systemctl restart qt-relay qt-call-relay
```

## Espaço no disco

O `setup-ec2.sh` trata do que cresce sozinho: os registos do sistema ficam com 500 MB no máximo, só fica
instalada a versão do Rust em uso e, quando os restos de compilações passam de 1 GB, a compilação começa
do zero.

Conta com 375 mil contas por relay com um disco de 30 GB (`docs/performance.md`), o tamanho dos relays
de produção desde 25/12/2026.

Para ter mais espaço, aumenta o volume na consola da AWS (depois não dá para o diminuir) e estende a
partição e o sistema de ficheiros. O relay continua a trabalhar:

```bash
lsblk                              # confirma o nome do disco e da partição
sudo growpart /dev/nvme0n1 1
sudo resize2fs /dev/nvme0n1p1
```

`/var/lib/qt` também pode ter um disco só para ele. Depois de o montares lá, com a linha no `/etc/fstab`,
e de correres o script, o relay e o relay das chamadas só arrancam com esse disco montado. Sem isso, um
disco em falta dava uma pasta vazia e o relay começava como novo, sem contas e com outra chave. Para
voltares a ter tudo no mesmo disco, apaga o `disco.conf` de `/etc/systemd/system/qt-relay.service.d/` e
de `/etc/systemd/system/qt-call-relay.service.d/`.

## ElastiCache

Se mais tarde usares ElastiCache em vez de Redis local: VPC privada, Security Group que só aceita
o SG da EC2 na 6379, *in-transit encryption* ligada e `REDIS_URL=rediss://...` com
`QT_ALLOW_REMOTE_REDIS=1`.
