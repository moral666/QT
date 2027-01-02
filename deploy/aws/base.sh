#!/usr/bin/env bash
# As contas e as mensagens a espera de um relay (/var/lib/qt/dados; ver docs/deploy-wss.md):
#
#   sudo bash /opt/qt-src/deploy/aws/base.sh repor-copia
#       o contas.db estragou-se: troca-o pela copia diaria. Se for o filas.db que falta, recomeca-o
#       vazio e deixa as contas como estao
#   sudo bash /opt/qt-src/deploy/aws/base.sh voltar-ao-redis
#       devolve tudo ao Redis e poe a correr o ultimo programa que tinha as contas la
#   sudo bash /opt/qt-src/deploy/aws/base.sh esperar
#       espera que o relay aceite ligacoes, ou diz porque nao arranca (para o setup-ec2.sh)
#
# Os dois primeiros param o relay e voltam a arranca-lo. Se falharem, volta o que estava.
set -euo pipefail

PROGRAMA=/usr/local/bin/qt-relay
DADOS=/var/lib/qt/dados

[ "$(id -u)" -eq 0 ] || { echo "Corre com sudo."; exit 1; }

arrancar() {
  systemctl reset-failed qt-relay 2>/dev/null || true
  systemctl start qt-relay
}

# O relay so abre a porta com as contas prontas. Da primeira vez passa-as do Redis para o disco, e
# com muitas pode demorar uns minutos. Se nao arrancar, o systemd volta a tentar de 2 em 2 s.
esperar() {
  for _ in $(seq 1 300); do
    if ss -tlnH 'sport = :9443' | grep -q .; then return 0; fi
    [ "$(systemctl show qt-relay -p NRestarts --value)" -lt 3 ] || break
    sleep 1
  done
  echo "O relay nao arranca. O que ele diz (journalctl -u qt-relay):"
  journalctl -u qt-relay -n 50 --no-pager -o cat | grep 'erro fatal' | tail -n 1 || true
  return 1
}

# Um comando do relay, com o utilizador, o relay.env e a chave dele.
comando() {
  systemd-run --quiet --pipe --wait --collect -p User=qt -p Group=qt -p UMask=0077 -p LimitCORE=0 -p MemorySwapMax=0 \
    -p EnvironmentFile=/etc/qt/relay.env -p LoadCredential=contas-chave:/etc/qt/contas-chave "$PROGRAMA" "$1"
}

case "${1:-}" in
  esperar)
    esperar
    ;;
  repor-copia)
    [ -f "$DADOS/contas-copia.db" ] || [ ! -e "$DADOS/filas.db" ] || { echo "Nao ha copia em $DADOS. Nada mudou."; exit 1; }
    trap arrancar EXIT
    systemctl stop qt-relay
    comando repor-copia
    trap - EXIT
    arrancar
    esperar
    echo "O relay esta a correr."
    ;;
  voltar-ao-redis)
    [ -x "$PROGRAMA.redis" ] || { echo "Falta $PROGRAMA.redis, o programa que tinha as contas no Redis. Nada mudou."; exit 1; }
    trap arrancar EXIT
    systemctl stop qt-relay
    if [ -e "$DADOS/contas.db" ] || [ -e "$DADOS/base-criada" ]; then
      comando voltar-ao-redis
    else
      echo "As contas ainda estao no Redis: so muda o programa."
    fi
    cp -p "$PROGRAMA.redis" "$PROGRAMA.volta"
    mv "$PROGRAMA.volta" "$PROGRAMA"
    trap - EXIT
    arrancar
    esperar
    echo "O relay esta a correr com o programa que tem as contas no Redis."
    ;;
  *)
    echo "Uso: sudo bash $0 repor-copia | voltar-ao-redis | esperar"
    exit 1
    ;;
esac
