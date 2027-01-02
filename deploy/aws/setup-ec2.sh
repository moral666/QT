#!/usr/bin/env bash
# =============================================================================
# Instala o relay QT numa EC2 nova (Ubuntu 24.04, x86_64 ou ARM), de uma vez:
#   Redis (so localhost, ACL)  ->  relay (systemd, so localhost)  ->  HAProxy (TLS, wss://)
#   Relay das chamadas, so voz (UDP 443 publico; reserva em wss://<nome>/call pelo HAProxy).
#   O video das chamadas vai so pela ligacao direta entre contactos mutuos, nunca por aqui.
#   Certificado: Let's Encrypt pelo certbot (renovacao automatica).
#
# Uso, na EC2:
#   curl -fsSLO https://raw.githubusercontent.com/moral666/QT/main/deploy/aws/setup-ec2.sh
#   sudo bash setup-ec2.sh                 # nome automatico: <ip-com-hifenes>.sslip.io
#   sudo bash setup-ec2.sh relay.exemplo.pt   # ou um dominio teu ja apontado para o IP
#   sudo bash setup-ec2.sh relay.exemplo.pt 1-2-3-4.sslip.io   # varios nomes ao mesmo tempo
#
# Com varios nomes, o primeiro e o principal (o que as apps novas usam) e todos tem
# certificado. Os nomes ficam em /etc/qt/domains: sem argumentos, o script volta a usa-los.
#
# Pode ser corrido de novo (atualiza o codigo e recompila); a password do Redis, a chave Noise
# do relay e a chave das contas (/etc/qt/contas-chave) sao mantidas.
#
# Antes: Security Group com entrada so em 22 (o teu IP), 80 e 443 TCP, e 443 UDP (chamadas).
# Nunca 6379/9443/9445/9446.
# =============================================================================
set -euo pipefail

REPO="https://github.com/moral666/QT.git"
# O ramo security-hardening ja nao existe no GitHub (desde 29/10/2026 so ha o main).
BRANCH="${QT_BRANCH:-main}"
SRC=/opt/qt-src
# A mesma versao do CI (.github/workflows): o que corre no relay e o que foi testado.
RUST=1.100.0
ENV_FILE=/etc/qt/relay.env
# Contas e mensagens a espera, no disco, e a chave delas (docs/deploy-wss.md).
DADOS=/var/lib/qt/dados
CHAVE=/etc/qt/contas-chave
ESTE=$(sha256sum "$0" 2>/dev/null | cut -d' ' -f1 || true)

[ "$(id -u)" -eq 0 ] || { echo "Corre com sudo."; exit 1; }
log() { printf '\n\033[1;34m>>> %s\033[0m\n' "$*"; }

# ---------- 0. Nome publico (para o certificado TLS) ----------
DOMAINS_FILE=/etc/qt/domains
if [ $# -ge 1 ]; then
  DOMAINS="$*"
elif [ -s "$DOMAINS_FILE" ]; then
  DOMAINS=$(cat "$DOMAINS_FILE")
else
  TOKEN=$(curl -fsS -X PUT http://169.254.169.254/latest/api/token -H "X-aws-ec2-metadata-token-ttl-seconds: 60")
  PUBIP=$(curl -fsS -H "X-aws-ec2-metadata-token: $TOKEN" http://169.254.169.254/latest/meta-data/public-ipv4 || true)
  [ -n "$PUBIP" ] || { echo "Sem IP publico: associa um IP elastico a instancia e volta a correr."; exit 1; }
  DOMAINS="${PUBIP//./-}.sslip.io"
fi
DOMAIN="${DOMAINS%% *}"
log "Nomes publicos do relay: $DOMAINS (principal: $DOMAIN)"

# ---------- 0b. Disco das contas ----------
# /var/lib/qt pode ter um disco so para ele. Sem esse disco montado a pasta aparecia vazia, e o relay
# arrancava como novo: sem contas e com outra chave Noise. Depois de o script la ver um disco, os dois
# servicos so arrancam com ele montado (docs/deploy-wss.md).
SO_COM_DISCO=/etc/systemd/system/qt-relay.service.d/disco.conf
if mountpoint -q /var/lib/qt; then
  for S in qt-relay qt-call-relay; do
    install -d -m 755 "/etc/systemd/system/$S.service.d"
    printf '[Unit]\nAssertPathIsMountPoint=/var/lib/qt\n' > "/etc/systemd/system/$S.service.d/disco.conf"
  done
elif [ -e "$SO_COM_DISCO" ]; then
  echo "O disco das contas nao esta montado em /var/lib/qt. Monta-o (sudo mount /var/lib/qt) e corre outra vez. Nada mudou no relay." >&2
  exit 1
fi

# ---------- 1. Pacotes ----------
log "A instalar pacotes (Redis, HAProxy, certbot, ferramentas de compilacao)"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
# perl: para compilar o OpenSSL do SQLCipher (as contas no disco).
apt-get install -y -q build-essential perl pkg-config git curl ca-certificates redis-server haproxy certbot python3 socat

# ---------- 1b. Servicos que nao fazem falta num relay (memoria e CPU) ----------
# Desligados a mao a 18/10/2026; aqui ficam para cada EC2 nova vir igual.
# O apport guarda em /var/crash a memoria de um programa do sistema que falhe. Aqui nao: a do HAProxy
# tem os IPs das ligacoes abertas e as chaves TLS.
# O amazon-ssm-agent (Session Manager) fica ligado, a nao ser que QT_DISABLE_SSM=1:
# sem ele so se entra por SSH.
log "A desligar servicos desnecessarios"
for UNIT in multipathd.service multipathd.socket snapd.service snapd.socket snapd.seeded.service \
            fwupd.service fwupd-refresh.timer networkd-dispatcher.service \
            apport.service apport-autoreport.path; do
  systemctl disable --now "$UNIT" >/dev/null 2>&1 || true
done
if [ "${QT_DISABLE_SSM:-0}" = 1 ]; then
  systemctl disable --now snap.amazon-ssm-agent.amazon-ssm-agent.service amazon-ssm-agent.service >/dev/null 2>&1 || true
fi

# ---------- 1c. Registos do sistema ----------
# Sem limite vao ate 10 % do disco. Saem os mais antigos.
REGISTOS=/etc/systemd/journald.conf.d/90-qt-relay.conf
if ! grep -qs '^SystemMaxUse=500M$' "$REGISTOS"; then
  log "A limitar os registos do sistema a 500 MB"
  install -d -m 755 "${REGISTOS%/*}"
  printf '[Journal]\nSystemMaxUse=500M\n' > "$REGISTOS"
  systemctl restart systemd-journald
  journalctl --vacuum-size=500M 2>&1 | grep 'freed [1-9]' || true
fi

# ---------- 1d. Kernel/TCP para dezenas de milhares de ligacoes paradas ----------
# Cada app tem ligacoes WebSocket quase sempre paradas: buffers pequenos por omissao
# (crescem sozinhos quando ha trafego), mais portas locais (cada ligacao do HAProxy ao
# relay em 127.0.0.1 gasta uma porta; o intervalo normal so tem ~28 000) e filas de
# aceitacao maiores para picos de reconexao.
log "A afinar o kernel (TCP)"
cat > /etc/sysctl.d/90-qt-relay.conf <<'EOF'
net.core.somaxconn = 8192
net.ipv4.tcp_max_syn_backlog = 8192
net.core.netdev_max_backlog = 8192
net.ipv4.ip_local_port_range = 10240 65535
net.ipv4.tcp_rmem = 4096 8192 4194304
net.ipv4.tcp_wmem = 4096 8192 4194304
net.ipv4.tcp_fin_timeout = 15
net.ipv4.tcp_tw_reuse = 1
net.ipv4.tcp_keepalive_time = 300
net.ipv4.tcp_keepalive_intvl = 30
net.ipv4.tcp_keepalive_probes = 5
fs.file-max = 1048576
# Redis: deixa o fork das reescritas do AOF funcionar com pouca memoria livre (o proprio
# Redis avisa no arranque se isto estiver desligado). O fork so copia as paginas que mudam.
vm.overcommit_memory = 1
# Swap (secao 2) so para a compilacao: com o valor por omissao (60) o kernel mandava para o
# disco a memoria das ligacoes paradas do relay e do Redis, e a primeira mensagem depois de
# horas sem trafego esperava pelo disco. 10: so com pouca memoria a serio.
vm.swappiness = 10
# Ligacoes WebSocket longas e quase sempre paradas: sem isto, depois de cada pausa o TCP
# recomeca devagar (janela pequena) e a entrega de uma fila ou de um anexo arranca lenta.
net.ipv4.tcp_slow_start_after_idle = 0
# BBR + fq: melhor nas redes moveis com perdas (o cubic trava a cada pacote perdido).
# So muda o envio do servidor; as apps nao mudam. O fq so entra no proximo arranque da maquina
# (o BBR funciona ja sem ele).
net.core.default_qdisc = fq
net.ipv4.tcp_congestion_control = bbr
EOF
# O BBR e um modulo: carregado ja e em cada arranque (antes do sysctl).
echo tcp_bbr > /etc/modules-load.d/qt-bbr.conf
modprobe tcp_bbr 2>/dev/null || true
sysctl -q --system || echo "Aviso: algum valor do sysctl nao foi aceite (ver: sysctl --system)" >&2

# ---------- 2. Swap (instancias de 1-2 GB ficam sem memoria a compilar com LTO) ----------
if ! swapon --show | grep -q /swapfile; then
  log "A criar 2 GB de swap para a compilacao"
  fallocate -l 2G /swapfile && chmod 600 /swapfile && mkswap /swapfile >/dev/null && swapon /swapfile
  grep -q '^/swapfile' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
fi

# ---------- 2b. O que e so em memoria nao vai para o disco ----------
# A swap e para a compilacao. O HAProxy (IPs das ligacoes abertas, chaves TLS) e o Redis ficam sempre
# na memoria e nao deixam ficheiros de core dump; os dois relays tem o mesmo nos servicos deles.
for S in haproxy redis-server; do
  install -d -m 755 "/etc/systemd/system/$S.service.d"
  printf '[Service]\nMemorySwapMax=0\nLimitCORE=0\n' > "/etc/systemd/system/$S.service.d/memoria.conf"
done

# ---------- 3. Rust + codigo ----------
if [ ! -x /root/.cargo/bin/cargo ]; then
  log "A instalar Rust (rustup, perfil minimo)"
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain "$RUST"
fi
# shellcheck disable=SC1091
source /root/.cargo/env
rustup toolchain install "$RUST" --profile minimal --no-self-update
# So fica a versao em uso: cada uma das antigas ocupa uns 600 MB.
rustup default "$RUST"
rustup toolchain list | awk '{print $1}' | while read -r T; do
  case "$T" in "$RUST"|"$RUST"-*) ;; *) rustup toolchain uninstall "$T" </dev/null ;; esac
done

log "A obter o codigo ($BRANCH)"
if [ -d "$SRC/.git" ]; then
  git -C "$SRC" fetch --depth 1 origin "$BRANCH"
  git -C "$SRC" reset --hard FETCH_HEAD
else
  git clone --depth 1 --branch "$BRANCH" "$REPO" "$SRC"
fi
# O codigo novo pode trazer este script mudado: continua-se com o dele, para instalar tudo da
# mesma versao.
if [ "$(sha256sum "$SRC/deploy/aws/setup-ec2.sh" | cut -d' ' -f1)" != "$ESTE" ]; then
  log "O script mudou com o codigo novo: a continuar com o novo"
  exec bash "$SRC/deploy/aws/setup-ec2.sh" "$@"
fi

# Os restos de compilacoes antigas nunca saem sozinhos. Uma compilacao limpa ocupa uns 600 MB: acima
# de 1 GB, comeca do zero.
if [ -d "$SRC/target" ] && [ "$(du -sm "$SRC/target" | cut -f1)" -gt 1000 ]; then
  log "A apagar os restos de compilacoes antigas"
  cargo "+$RUST" clean --manifest-path "$SRC/Cargo.toml"
fi

log "A compilar o relay (release; pode demorar 5-25 min numa instancia pequena, mais da primeira vez)"
# --locked: exatamente as versoes do Cargo.lock, as que o CI testou.
cargo "+$RUST" build --release --locked --manifest-path "$SRC/Cargo.toml" -p qt_server --bin relay_server --bin call_relay

# ---------- 4. Utilizador, chave das contas e binario ----------
id qt >/dev/null 2>&1 || useradd --system --home /var/lib/qt --shell /usr/sbin/nologin qt
install -d -o qt -g qt -m 700 /var/lib/qt
# Contas e mensagens a espera (SQLCipher).
install -d -o qt -g qt -m 700 "$DADOS"
# Copias de recuperacao (cifradas pelas apps).
install -d -o qt -g qt -m 700 /var/lib/qt/copias
# Estado publico (tempo medio de entrega), servido em /estado.json: so este ficheiro, nada mais.
install -d -o qt -g qt -m 755 /var/lib/qt-estado
install -d -o root -g qt -m 750 /etc/qt
# A chave das contas cria-se uma so vez, antes de haver contas no disco. So o root a le; o systemd
# entrega-a ao relay (qt-relay.service). Se faltar com contas ja gravadas, outra nao as abria.
if [ ! -e "$CHAVE" ]; then
  for F in contas.db filas.db base-criada; do
    [ ! -e "$DADOS/$F" ] || { echo "Ha contas em $DADOS mas falta a chave delas, $CHAVE. Repoe a copia da chave que guardaste fora do relay (docs/deploy-wss.md). Nada mudou no relay."; exit 1; }
  done
  log "A criar a chave das contas ($CHAVE)"
  ( umask 377; head -c 32 /dev/urandom > "$CHAVE.novo" )
  sync "$CHAVE.novo"
  mv "$CHAVE.novo" "$CHAVE"
  sync /etc/qt
fi
chown root:root "$CHAVE"
chmod 400 "$CHAVE"
[ "$(stat -c %s "$CHAVE")" = 32 ] || { echo "$CHAVE devia ter 32 bytes. Repoe a copia da chave que guardaste fora do relay (docs/deploy-wss.md). Nada mudou no relay."; exit 1; }

# O relay para aqui e volta a arrancar no fim da seccao 6: so com o programa, o servico, o Redis e o
# relay.env da mesma versao. Se o script falhar pelo meio, arranca na mesma, com o que houver.
arrancar_relay() {
  systemctl reset-failed qt-relay 2>/dev/null || true
  systemctl start qt-relay
}
cp "$SRC/deploy/systemd/qt-relay.service" /etc/systemd/system/qt-relay.service
systemctl daemon-reload
trap arrancar_relay EXIT
systemctl stop qt-relay
# O ultimo programa que tinha as contas no Redis fica em qt-relay.redis, para o
# `base.sh voltar-ao-redis`.
if [ -f /usr/local/bin/qt-relay ] && ! grep -qa voltar-ao-redis /usr/local/bin/qt-relay; then
  cp -p /usr/local/bin/qt-relay /usr/local/bin/qt-relay.redis
fi
# O programa que estava a correr fica em *.anterior, para voltar atras sem compilar (ver
# docs/deploy-wss.md). Correr o script outra vez com o mesmo codigo nao o substitui.
instalar() {
  local novo="$1" destino="$2"
  if [ -f "$destino" ] && ! cmp -s "$novo" "$destino"; then
    cp -p "$destino" "$destino.anterior"
  fi
  install -o root -g root -m 755 "$novo" "$destino"
}
instalar "$SRC/target/release/relay_server" /usr/local/bin/qt-relay
instalar "$SRC/target/release/call_relay" /usr/local/bin/qt-call-relay
# Um programa que tem as contas no Redis nunca fica em qt-relay.anterior: posto a correr sem o
# `base.sh voltar-ao-redis`, arrancava sem conta nenhuma.
if [ -f /usr/local/bin/qt-relay.anterior ] && ! grep -qa voltar-ao-redis /usr/local/bin/qt-relay.anterior; then
  rm -f /usr/local/bin/qt-relay.anterior
fi

# ---------- 5. Redis: so localhost + ACL ----------
log "A configurar o Redis (so 127.0.0.1, utilizador com ACL minima)"
if [ -f "$ENV_FILE" ] && grep -q '^REDIS_URL=redis://qt-relay:' "$ENV_FILE"; then
  REDIS_PASS=$(sed -n 's|^REDIS_URL=redis://qt-relay:\([0-9a-f]*\)@.*|\1|p' "$ENV_FILE")
fi
REDIS_PASS="${REDIS_PASS:-$(openssl rand -hex 32)}"
# Password so para reescrever o historico (ver qt-redis-historico.service): nova em cada corrida.
HIST_PASS=$(openssl rand -hex 32)
( umask 077; echo "REDISCLI_AUTH=$HIST_PASS" > /etc/qt/redis-historico.env )
sed -e "s/SUBSTITUI_POR_PASSWORD_FORTE/$REDIS_PASS/" -e "s/SUBSTITUI_POR_OUTRA_PASSWORD/$HIST_PASS/" \
  "$SRC/deploy/redis/qt-redis.conf" > /etc/redis/qt-redis.conf
chown redis:redis /etc/redis/qt-redis.conf
chmod 640 /etc/redis/qt-redis.conf
grep -q '^include /etc/redis/qt-redis.conf' /etc/redis/redis.conf || echo 'include /etc/redis/qt-redis.conf' >> /etc/redis/redis.conf
systemctl enable redis-server >/dev/null 2>&1
systemctl restart redis-server
# Uma vez por dia o historico do Redis em disco e reescrito: o que foi apagado sai de la.
install -m 644 "$SRC/deploy/systemd/qt-redis-historico.service" "$SRC/deploy/systemd/qt-redis-historico.timer" /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now qt-redis-historico.timer >/dev/null 2>&1

# ---------- 6. Relay (systemd) ----------
log "A configurar o servico do relay"
# Federacao (fase 3): contas novas neste relay (1) ou fechado a contas novas (0, relay cheio: as
# apps novas vao para o relay seguinte da lista). Fica o que estava; para mudar:
#   sudo RELAY_NOVAS_CONTAS=0 bash setup-ec2.sh
PREV_NOVAS=""
[ -f "$ENV_FILE" ] && PREV_NOVAS=$(sed -n 's/^RELAY_NOVAS_CONTAS=//p' "$ENV_FILE" | tail -n 1)
case "$PREV_NOVAS" in 0|1) ;; *) PREV_NOVAS=1 ;; esac
V_NOVAS="${RELAY_NOVAS_CONTAS:-$PREV_NOVAS}"
case "$V_NOVAS" in 0|1) ;; *) echo "Aviso: RELAY_NOVAS_CONTAS='$V_NOVAS' nao e 0 nem 1; fica $PREV_NOVAS" >&2; V_NOVAS="$PREV_NOVAS" ;; esac
# Os limites que ja estavam no relay.env ficam ao voltar a correr o script (como o
# RELAY_NOVAS_CONTAS); so mudam se forem passados ao script. Antes voltavam sempre a omissao:
# atualizar o codigo repunha, sem aviso, o teto de ligacoes.
env_val() {
  local name="$1" def="$2" v prev=""
  [ -f "$ENV_FILE" ] && prev=$(sed -n "s/^$name=//p" "$ENV_FILE" | tail -n 1)
  case "$prev" in ''|*[!0-9]*) prev="$def" ;; esac
  v="${!name:-}"
  case "$v" in
    '') v="$prev" ;;
    *[!0-9]*) echo "Aviso: $name='$v' nao e um numero; fica $prev" >&2; v="$prev" ;;
  esac
  printf '%s' "$v"
}
V_MAX_CONNECTIONS=$(env_val RELAY_MAX_CONNECTIONS 15000)
V_BLOB_TOTAL=$(env_val RELAY_BLOB_MAX_TOTAL_MB 2048)
V_BLOB_DAILY=$(env_val RELAY_BLOB_USER_DAILY_MB 1024)
V_BLOB_FREE=$(env_val RELAY_BLOB_MIN_FREE_MB 1024)
V_BLOB_FREE_DAILY=$(env_val RELAY_BLOB_FREE_DAILY_MB 20)
V_BACKUP_FREE=$(env_val RELAY_BACKUP_MIN_FREE_MB 2048)
V_QUEUE_TOTAL=$(env_val RELAY_QUEUE_MAX_TOTAL_MB 1024)
V_DB_FREE=$(env_val RELAY_DB_MIN_FREE_MB 2048)
V_NEW_ACCOUNTS=$(env_val RELAY_NEW_ACCOUNTS_PER_MIN 30)
V_UNREGISTERED=$(env_val RELAY_MAX_UNREGISTERED 2000)
umask 027
cat > "$ENV_FILE" <<EOF
RELAY_BIND_ADDR=127.0.0.1:9443
REDIS_URL=redis://qt-relay:${REDIS_PASS}@127.0.0.1:6379
NOISE_KEY_PATH=/var/lib/qt/relay_noise_key.bin
# Tempo medio de entrega (anonimo), publicado em /estado.json para o site.
RELAY_STATUS_FILE=/var/lib/qt-estado/estado.json
# Imagens/GIFs (ja cifrados pelas apps) em /var/lib/qt/anexos, apagados ao fim de 24 h.
RELAY_BLOB_MAX_TOTAL_MB=$V_BLOB_TOTAL
RELAY_BLOB_USER_DAILY_MB=$V_BLOB_DAILY
RELAY_BLOB_MIN_FREE_MB=$V_BLOB_FREE
# Quota diaria de anexos de quem nao tem premium.
RELAY_BLOB_FREE_DAILY_MB=$V_BLOB_FREE_DAILY
# Copias de recuperacao em /var/lib/qt/copias: abaixo deste espaco livre nao se gravam copias novas.
RELAY_BACKUP_MIN_FREE_MB=$V_BACKUP_FREE
# Contas e mensagens a espera em /var/lib/qt/dados: todas as filas juntas, e o espaco livre abaixo
# do qual nao se aceitam contas novas (quem ja tem conta continua).
RELAY_QUEUE_MAX_TOTAL_MB=$V_QUEUE_TOTAL
RELAY_DB_MIN_FREE_MB=$V_DB_FREE
# Contas novas por minuto neste relay (rajada de 300). Acima disto as apps passam ao relay seguinte.
RELAY_NEW_ACCOUNTS_PER_MIN=$V_NEW_ACCOUNTS
# Ligacoes autenticadas de quem ainda nao tem conta aqui.
RELAY_MAX_UNREGISTERED=$V_UNREGISTERED
# Ligacoes em simultaneo (uma por app aberta desde a 0.9.45). No teste de carga de 29/10/2026,
# ~42 KB por pessoa ligada (relay, HAProxy e Redis). Travao decidido a 30/11/2026: 15 000 por
# relay. Nas atualizacoes fica o que estava. Para mudar:
#   sudo RELAY_MAX_CONNECTIONS=15000 bash setup-ec2.sh
RELAY_MAX_CONNECTIONS=$V_MAX_CONNECTIONS
RELAY_NOVAS_CONTAS=$V_NOVAS
EOF
umask 022
# Notificacoes com a app fechada: Android (FCM) so se existir /etc/qt/fcm.json (a chave da
# conta de servico do Firebase) e iPhone (Apple, sem Firebase) so se existir /etc/qt/apns.json
# (team_id, key_id, topic e a chave .p8, ver server/src/apns.rs). Postos a mao, nunca no git.
# O relay passa entao a poder abrir ligacoes HTTPS para fora (Google e Apple), que o servico
# normalmente proibe (IPAddressDeny).
DROPIN=/etc/systemd/system/qt-relay.service.d
PUSH_OUT=0
if [ -f /etc/qt/fcm.json ]; then
  chown root:qt /etc/qt/fcm.json
  chmod 640 /etc/qt/fcm.json
  echo "QT_FCM_CREDENTIALS=/etc/qt/fcm.json" >> "$ENV_FILE"
  PUSH_OUT=1
  log "Notificacoes Android (FCM): ativas"
else
  log "Notificacoes Android (FCM): desligadas (falta /etc/qt/fcm.json)"
fi
if [ -f /etc/qt/apns.json ]; then
  chown root:qt /etc/qt/apns.json
  chmod 640 /etc/qt/apns.json
  echo "QT_APNS_CREDENTIALS=/etc/qt/apns.json" >> "$ENV_FILE"
  PUSH_OUT=1
  log "Notificacoes iPhone (APNs): ativas"
else
  log "Notificacoes iPhone (APNs): desligadas (falta /etc/qt/apns.json)"
fi
# Denuncias: a chave PUBLICA do operador (hex, 64 caracteres), gerada no computador do operador com
# `cargo run --release -p qt_server --example denuncias -- chave`. Sem ela, as denuncias
# das apps sao guardadas na mesma, mas ninguem as consegue listar nem banir contas.
if [ -f /etc/qt/operator.pub ]; then
  chown root:qt /etc/qt/operator.pub
  chmod 640 /etc/qt/operator.pub
  echo "RELAY_OPERATOR_FILE=/etc/qt/operator.pub" >> "$ENV_FILE"
  log "Denuncias: operador configurado"
else
  log "Denuncias: falta /etc/qt/operator.pub (operador desligado)"
fi
# Federacao de relays (fase 1, server/src/federation.rs): so com /etc/qt/federacao.json, escrito a
# mao pelo operador (lista FECHADA: nome deste relay e, de cada par, nome, url wss://.../fed, chave
# Noise e ip). Sem ficheiro, o relay fica sozinho como antes.
FED_IPS=""
rm -f "$DROPIN/federacao.conf"
if [ -f /etc/qt/federacao.json ]; then
  chown root:qt /etc/qt/federacao.json
  chmod 640 /etc/qt/federacao.json
  FED_IPS=$(python3 - <<'PY'
import ipaddress, json, sys
pares = json.load(open("/etc/qt/federacao.json")).get("pares", [])
ips = [str(ipaddress.ip_address(p["ip"])) for p in pares if p.get("ip")]
if len(ips) != len(pares):
    sys.exit("federacao.json: cada par precisa do \"ip\" (o HAProxy so deixa entrar esses)")
print(" ".join(ips))
PY
) || exit 1
  echo "RELAY_FED_FILE=/etc/qt/federacao.json" >> "$ENV_FILE"
  if [ -n "$FED_IPS" ]; then
    mkdir -p "$DROPIN"
    # O relay so falava com localhost: passa a poder ligar-se aos pares (so a esses IPs).
    printf '[Service]\nIPAddressAllow=%s\n' "$FED_IPS" > "$DROPIN/federacao.conf"
  fi
  log "Federacao: ligada (pares: ${FED_IPS:-nenhum})"
else
  log "Federacao: desligada (sem /etc/qt/federacao.json)"
fi
rm -f "$DROPIN/fcm.conf"
if [ "$PUSH_OUT" = 1 ]; then
  mkdir -p "$DROPIN"
  cat > "$DROPIN/notificacoes.conf" <<'EOF2'
# Notificacoes: o relay precisa de falar com fcm.googleapis.com, oauth2.googleapis.com
# e api.push.apple.com (IPs que mudam). Sem isto so falava com localhost.
[Service]
IPAddressDeny=
IPAddressAllow=
EOF2
else
  rm -f "$DROPIN/notificacoes.conf"
fi
chown root:qt "$ENV_FILE"
chmod 640 "$ENV_FILE"
systemctl daemon-reload
systemctl enable qt-relay >/dev/null 2>&1
arrancar_relay
trap - EXIT

# Relay das chamadas: processo a parte (UDP publico, sem acesso as contas nem ao Redis). Usa a
# chave Noise que o qt-relay criou no primeiro arranque; espera por ela.
for _ in $(seq 1 15); do [ -s /var/lib/qt/relay_noise_key.bin ] && break; sleep 1; done
cp "$SRC/deploy/systemd/qt-call-relay.service" /etc/systemd/system/qt-call-relay.service
# Limites das chamadas. NAO vao para o $ENV_FILE: o qt-call-relay nao le /etc/qt (tem a
# password do Redis). Ficam no drop-in limites.conf. Para mudar um valor, passa-o ao script
# UMA vez (ex.: sudo CALL_MAX_ROOMS=4000 bash setup-ec2.sh): as atualizacoes seguintes mantem
# o que ja esta no ficheiro. A omissao so vale quando ainda nao ha valor.
#   CALL_MAX_ROOMS (2000), CALL_ROOMS_PER_IP (20), CALL_PACKETS_PER_SEC (60)
# Desde a 0.9.53 o relay das chamadas so leva voz: as variaveis antigas do video e das fichas
# (CALL_VIDEO_BYTES_PER_SEC, CALL_MONTHLY_EGRESS_GB, CALL_RELAY_VIDEO, CALL_FICHAS,
# CALL_STATE_FILE) saem do limites.conf ao reescreve-lo.
CALL_DROPIN=/etc/systemd/system/qt-call-relay.service.d
CALL_CONF="$CALL_DROPIN/limites.conf"
# Valor de NOME: o passado ao script; senao o que ja esta no limites.conf; senao a omissao.
# So numeros (um valor estranho e ignorado, com aviso).
call_val() {
  local name="$1" def="$2" v prev=""
  if [ -f "$CALL_CONF" ]; then
    prev=$(sed -n "s/^Environment=$name=//p" "$CALL_CONF" | tail -n 1)
  fi
  case "$prev" in ''|*[!0-9]*) prev="$def" ;; esac
  v="${!name:-}"
  case "$v" in
    '') v="$prev" ;;
    *[!0-9]*) echo "Aviso: $name='$v' nao e um numero; fica $prev" >&2; v="$prev" ;;
  esac
  printf '%s' "$v"
}
V_MAX_ROOMS=$(call_val CALL_MAX_ROOMS 2000)
V_ROOMS_PER_IP=$(call_val CALL_ROOMS_PER_IP 20)
V_PACKETS_PER_SEC=$(call_val CALL_PACKETS_PER_SEC 60)
mkdir -p "$CALL_DROPIN"
cat > "$CALL_CONF.novo" <<EOF_CALL
# Gerado pelo setup-ec2.sh. Para mudar, passa o valor ao script uma vez (ex.:
# sudo CALL_MAX_ROOMS=4000 bash setup-ec2.sh); as atualizacoes seguintes mantem-no.
[Service]
Environment=CALL_MAX_ROOMS=$V_MAX_ROOMS
Environment=CALL_ROOMS_PER_IP=$V_ROOMS_PER_IP
Environment=CALL_PACKETS_PER_SEC=$V_PACKETS_PER_SEC
EOF_CALL
mv "$CALL_CONF.novo" "$CALL_CONF"
log "Chamadas: so voz pelo relay (${V_MAX_ROOMS} salas, ${V_ROOMS_PER_IP} por IP); o video vai so pela ligacao direta"
systemctl daemon-reload
systemctl enable qt-call-relay >/dev/null 2>&1
systemctl restart qt-call-relay

# ---------- 7. HAProxy (TLS, wss://) + certificado Let's Encrypt ----------
# Antes era o Caddy: medido a 18/10/2026, gastava ~137 KB de RAM por ligacao (o relay
# ~14 KB) e a memoria de um t3.small acabava perto das 8000 ligacoes. O HAProxy so
# ocupa buffers enquanto ha dados a passar. Sem registos de acesso (nem IPs nem horas).
if systemctl list-unit-files caddy.service >/dev/null 2>&1; then
  log "A desligar o Caddy (substituido pelo HAProxy)"
  systemctl disable --now caddy >/dev/null 2>&1 || true
  apt-get purge -y -q caddy >/dev/null 2>&1 || true
fi

# /estado.json: servidor minimo so em localhost, so de leitura, sem registos.
cat > /etc/systemd/system/qt-estado.service <<'UNIT'
[Unit]
Description=QT: /estado.json para o site (so localhost, so leitura)
After=network.target

[Service]
ExecStart=/usr/bin/python3 -m http.server 9444 --bind 127.0.0.1 --directory /var/lib/qt-estado
DynamicUser=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
NoNewPrivileges=yes
ReadOnlyPaths=/var/lib/qt-estado
StandardOutput=null
StandardError=null
Restart=always

[Install]
WantedBy=multi-user.target
UNIT
systemctl daemon-reload
systemctl enable qt-estado >/dev/null 2>&1
systemctl restart qt-estado

install -d -m 700 /etc/haproxy/certs

# Travoes do HAProxy (afinados depois do teste de carga de 29/10/2026, 32 500 pessoas):
# - maxconn: ligacoes em simultaneo, no global e no backend do relay. Era 40 000, muito acima
#   do travao do relay, e no teste o HAProxy chegou aos 619 MB (~19 KB por ligacao) e ajudou a
#   esgotar a memoria. Fica o travao do relay mais uma margem de 3000 (chamadas por /call,
#   /estado.json e porta 80), para o relay ainda conseguir responder "ocupado". Quem vier a
#   mais espera na fila do sistema e entra quando houver lugar.
# - maxsslrate: handshakes TLS novos por segundo. Nas entradas em massa o CPU acabava nos
#   handshakes; acima do limite as ligacoes novas esperam (nao sao recusadas). Depois de uma
#   queda, 15 000 pessoas voltam em ~50 s em vez de todas ao mesmo tempo.
# Seguem o travao do relay a cada corrida. Para mudar (so nesta corrida):
#   sudo HAPROXY_MAXCONN=30000 HAPROXY_MAXSSLRATE=400 bash setup-ec2.sh
V_HA_MAXCONN="${HAPROXY_MAXCONN:-$((V_MAX_CONNECTIONS + 3000))}"
case "$V_HA_MAXCONN" in ''|*[!0-9]*) echo "Aviso: HAPROXY_MAXCONN='$V_HA_MAXCONN' nao e um numero; fica $((V_MAX_CONNECTIONS + 3000))" >&2; V_HA_MAXCONN=$((V_MAX_CONNECTIONS + 3000)) ;; esac
V_HA_SSLRATE="${HAPROXY_MAXSSLRATE:-300}"
case "$V_HA_SSLRATE" in ''|*[!0-9]*) echo "Aviso: HAPROXY_MAXSSLRATE='$V_HA_SSLRATE' nao e um numero; fica 300" >&2; V_HA_SSLRATE=300 ;; esac

# Parte comum: porta 80 (desafio do Let's Encrypt para o certbot em 127.0.0.1:8888; o
# resto vai para https). Sem "log" em lado nenhum: o HAProxy nao regista nada.
haproxy_base() {
cat <<CFG
global
    maxconn $V_HA_MAXCONN
    maxsslrate $V_HA_SSLRATE
    user haproxy
    group haproxy
    ssl-default-bind-options ssl-min-ver TLSv1.2 no-tls-tickets
    # Buffers de 8 KB em vez de 16 KB: as mensagens WebSocket passam em fluxo (nao
    # precisam de caber no buffer) e os cabecalhos das apps sao pequenos.
    tune.bufsize 8192
    tune.maxrewrite 1024
    # Retoma de sessao TLS (do lado do servidor, sem tickets): ao voltar a ligar (Wi-Fi <-> dados
    # moveis, app reaberta) o telemovel salta a verificacao do certificado e o HAProxy a
    # assinatura. Por omissao: 20 000 sessoes durante 5 min; o travao do relay e 15 000 e as
    # religacoes passam muitas vezes dos 5 min. ~200 bytes por sessao (~10 MB), so em memoria.
    tune.ssl.cachesize 50000
    tune.ssl.lifetime 3600
    # So para consultar contadores (ligacoes recusadas por IP), apenas localmente:
    #   echo "show stat" | sudo socat stdio /var/lib/haproxy/stats.sock
    stats socket /var/lib/haproxy/stats.sock mode 600 level user

defaults
    mode http
    timeout connect 5s
    timeout client 60s
    timeout server 60s
    # WebSocket aberto e parado (a app espera ate 25 s por mensagens).
    timeout tunnel 1h
    # Quem abre a ligacao e nao manda o pedido em 5 s e cortado (antes 10 s).
    timeout http-request 5s
    timeout client-fin 10s

frontend http
    bind :80
    # Os mesmos limites por IP da 443, e um teto para a porta inteira: aqui so passam o desafio
    # do Let's Encrypt e o salto para https, e nunca gastam as ligacoes das apps.
    maxconn 500
    stick-table type ipv6 size 20k expire 60s store conn_cur,conn_rate(10s)
    tcp-request connection track-sc0 src
    tcp-request connection reject if { sc0_conn_cur gt 100 } || { sc0_conn_rate gt 100 }
    acl acme path_beg /.well-known/acme-challenge/
    use_backend acme if acme
    http-request redirect scheme https code 301 unless acme

backend acme
    server certbot 127.0.0.1:8888
CFG
}

# Um certificado por nome. Na primeira instalacao (ainda sem certificado nenhum) o HAProxy
# arranca so com a porta 80; depois, a configuracao completa ja encaminha o desafio do
# Let's Encrypt, por isso acrescentar um nome nao corta as ligacoes abertas.
for D in $DOMAINS; do
  [ -s "/etc/letsencrypt/live/$D/fullchain.pem" ] && continue
  if ! ls /etc/haproxy/certs/*.pem >/dev/null 2>&1; then
    haproxy_base > /etc/haproxy/haproxy.cfg
    systemctl enable haproxy >/dev/null 2>&1
    systemctl restart haproxy
  fi
  log "A obter o certificado TLS para $D (Let's Encrypt)"
  certbot certonly --standalone --http-01-port 8888 --http-01-address 127.0.0.1 \
    -d "$D" --non-interactive --agree-tos --register-unsafely-without-email --keep-until-expiring \
    || { echo "Falhou o certificado para $D: confirma que o nome aponta para este servidor (DNS) e que a porta 80 esta aberta no Security Group."; exit 1; }
done
echo "$DOMAINS" > "$DOMAINS_FILE"
chmod 644 "$DOMAINS_FILE"

# Depois de cada renovacao (o certbot.timer corre 2x por dia): junta certificado e chave
# no ficheiro que o HAProxy le e recarrega sem cortar as ligacoes abertas.
install -d /etc/letsencrypt/renewal-hooks/deploy
cat > /etc/letsencrypt/renewal-hooks/deploy/haproxy.sh <<'HOOK'
#!/bin/sh
umask 077
D=$(basename "$RENEWED_LINEAGE")
[ -s "/etc/haproxy/certs/$D.pem" ] || exit 0
cat "$RENEWED_LINEAGE/fullchain.pem" "$RENEWED_LINEAGE/privkey.pem" > "/etc/haproxy/certs/$D.pem"
systemctl reload haproxy
HOOK
chmod 755 /etc/letsencrypt/renewal-hooks/deploy/haproxy.sh
# O HAProxy le todos os ficheiros da pasta: so os nomes da lista atual ficam la.
for F in /etc/haproxy/certs/*.pem; do
  [ -e "$F" ] || continue
  case " $DOMAINS " in *" $(basename "$F" .pem) "*) ;; *) rm -f "$F" ;; esac
done
for D in $DOMAINS; do
  ( umask 077; cat "/etc/letsencrypt/live/$D/fullchain.pem" "/etc/letsencrypt/live/$D/privkey.pem" > "/etc/haproxy/certs/$D.pem" )
done

log "A configurar o HAProxy para $DOMAINS (maxconn $V_HA_MAXCONN, maxsslrate $V_HA_SSLRATE/s)"
{
haproxy_base
cat <<CFG

frontend https
    bind :443 ssl crt /etc/haproxy/certs/ alpn http/1.1
    # Limites por IP (decididos a 19/10/2026): no maximo 100 ligacoes abertas ao mesmo
    # tempo e 100 ligacoes novas a cada 10 s. Cada app aberta usa 1 ligacao (desde a 0.9.45), e nas redes
    # moveis muitos clientes saem pelo mesmo IP da operadora (CGNAT). Rever se o contador
    # de recusadas (dcon, ver "stats socket" acima) subir com clientes legitimos.
    stick-table type ipv6 size 100k expire 60s store conn_cur,conn_rate(10s)
    tcp-request connection track-sc0 src
    tcp-request connection reject if { sc0_conn_cur gt 100 } || { sc0_conn_rate gt 100 }
    # Federacao: /fed so para os IPs dos relays de /etc/qt/federacao.json (os outros: 403).
    acl fed path /fed
$(if [ -n "$FED_IPS" ]; then printf '    acl fed_pares src %s\n    http-request deny if fed !fed_pares\n    use_backend fed if fed\n' "$FED_IPS"; else printf '    http-request deny if fed\n'; fi)
    acl estado path /estado.json
    use_backend estado if estado
    # Chamadas de voz quando o UDP esta bloqueado: WebSocket sem conta (qt-call-relay).
    acl chamada path /call
    use_backend chamada if chamada
    default_backend relay

backend relay
    server relay 127.0.0.1:9443 maxconn $V_HA_MAXCONN

backend estado
    http-response set-header Cache-Control no-store
    server estado 127.0.0.1:9444

backend chamada
    # O IP real so serve para os limites por IP (nunca e registado). "set-header"
    # substitui o que o cliente mandar: ninguem consegue fingir outro IP.
    http-request set-header X-Forwarded-For %[src]
    server chamada 127.0.0.1:9445 maxconn 4000

backend fed
    server fed 127.0.0.1:9446 maxconn 16
CFG
} > /etc/haproxy/haproxy.cfg
haproxy -c -q -f /etc/haproxy/haproxy.cfg || { echo "Configuracao do HAProxy invalida"; exit 1; }
systemctl enable haproxy >/dev/null 2>&1
systemctl restart haproxy

# ---------- 7b. Limpar a swap ----------
# Uma vez por maquina, com os servicos ja nas regras da seccao 2b: o que la estiver volta para a memoria
# e o ficheiro e reescrito com zeros. Dai em diante so la fica o que for da compilacao.
SWAP_LIMPA=/etc/qt/swap-limpa
if [ ! -e "$SWAP_LIMPA" ] && swapon --show=NAME --noheadings | grep -qx /swapfile; then
  log "A limpar a swap (uma vez, menos de um minuto)"
  if swapoff /swapfile; then
    dd if=/dev/zero of=/swapfile bs=1M count=$(($(stat -c %s /swapfile) / 1048576)) conv=notrunc,fsync status=none
    mkswap /swapfile >/dev/null
    swapon /swapfile
    touch "$SWAP_LIMPA"
  else
    echo "Aviso: nao ha memoria livre para esvaziar a swap. Corre o script outra vez com menos gente ligada." >&2
  fi
fi

# ---------- 8. Verificacao ----------
log "Verificacao"
sleep 3
systemctl is-active --quiet redis-server && echo "  Redis: ativo"   || { echo "  Redis: FALHOU (journalctl -u redis-server)"; exit 1; }
bash "$SRC/deploy/aws/base.sh" esperar && echo "  Relay: ativo" || { echo "  Relay: FALHOU"; exit 1; }
systemctl is-active --quiet haproxy      && echo "  HAProxy: ativo" || { echo "  HAProxy: FALHOU (journalctl -u haproxy)"; exit 1; }
systemctl is-active --quiet qt-estado    && echo "  Estado: ativo"  || echo "  Estado: FALHOU (journalctl -u qt-estado); o resto funciona"
systemctl is-active --quiet qt-call-relay && echo "  Chamadas: ativo" || echo "  Chamadas: FALHOU (journalctl -u qt-call-relay); as mensagens funcionam"
if systemctl start qt-redis-historico.service; then
  echo "  Historico do Redis: reescrito (e uma vez por dia)"
else
  echo "  Historico do Redis: FALHOU (journalctl -u qt-redis-historico); o resto funciona"
fi
NA_SWAP=$(for P in qt-relay redis-server haproxy qt-call-relay; do
  for PID in $(pgrep -x "$P"); do cat "/proc/$PID/status" 2>/dev/null || true; done
done | awk '/^VmSwap/{s+=$2} END{print s+0}')
if [ "$NA_SWAP" = 0 ]; then
  echo "  Memoria dos servicos: nada na swap"
else
  echo "  Memoria dos servicos: $NA_SWAP kB na swap (devia ser 0: systemctl show qt-relay haproxy redis-server -p MemorySwapMax)"
fi
echo "  Portas abertas para fora (so devem aparecer 22, 80 e 443):"
ss -tlnH | awk '{print $4}' | grep -v -E '^(127\.0\.0\.1|\[::1\]):' | sed 's/^/    /'
echo "  UDP aberto para fora (so deve aparecer 443, chamadas; abrir 443 UDP no Security Group):"
ss -ulnH | awk '{print $4}' | grep -v -E '^(127\.0\.0\.|\[::1\]|\*:|0\.0\.0\.0:68|.*%.*:)' | sed 's/^/    /'

PIN=""
for _ in $(seq 1 10); do
  PIN=$(journalctl -u qt-relay -n 50 --no-pager -o cat | sed -n 's/.*pinning): \([0-9a-f]\{64\}\).*/\1/p' | tail -1)
  [ -n "$PIN" ] && break
  sleep 1
done

echo "  A verificar o TLS..."
CERT_OK=yes
for D in $DOMAINS; do
  OK=no
  for _ in $(seq 1 30); do
    # Qualquer resposta HTTP (mesmo 400, porque nao e um pedido WebSocket) prova que o TLS funciona.
    if [ "$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 "https://$D/" || true)" != "000" ]; then
      OK=yes; break
    fi
    sleep 2
  done
  echo "    $D: $OK"
  [ "$OK" = yes ] || CERT_OK=no
done

cat <<EOF

=====================================================================
 Relay QT instalado.

 Na app (URL do relay):   wss://$DOMAIN
 Chave publica (pinning): ${PIN:-<ver: sudo journalctl -u qt-relay | grep pinning>}

 Chave das contas: $CHAVE. Guarda uma copia fora do relay: sem ela, as contas
 nao se conseguem ler (docs/deploy-wss.md).

 Certificado TLS: $( [ "$CERT_OK" = yes ] && echo "OK" || echo "ainda nao - confirma que as portas 80 e 443 estao abertas no Security Group e ve: sudo journalctl -u haproxy" )

 Para a build release, em android/gradle.properties:
   qtRelayUrl=wss://$DOMAIN
   qtRelayPin=${PIN:-<chave acima>}
=====================================================================
EOF
