#!/usr/bin/env bash
# O clippy do projeto. O CI corre exatamente este ficheiro: se passa aqui, passa la.
#
#   ./scripts/clippy.sh          verifica
#   ./scripts/clippy.sh --fix    corrige sozinho o que souber corrigir
#
# So falha com erros a serio: codigo errado (correctness), codigo suspeito (suspicious) e
# resultados ignorados (unused_must_use). Os avisos de estilo aparecem, mas nao param nada: mudam
# de versao para versao do Rust e punham o CI vermelho sem haver problema nenhum.
set -euo pipefail
cd "$(dirname "$0")/.."

FIX=()
case "${1:-}" in
    --fix) FIX=(--fix --allow-dirty --allow-staged) ;;
    "") ;;
    *) echo "uso: $0 [--fix]" >&2; exit 2 ;;
esac

ERROS=(-D clippy::correctness -D clippy::suspicious -D unused_must_use)

echo ">>> clippy: todo o workspace"
cargo clippy --workspace --all-targets --features qt_storage/bundled-sqlcipher ${FIX[@]+"${FIX[@]}"} -- "${ERROS[@]}"

# A API antiga so existe para os testes em Python: ninguem a compila no dia a dia.
echo ">>> clippy: ffi com a API antiga"
cargo clippy -p qt_ffi -p qt_storage --features legacy-api,qt_storage/bundled-sqlcipher ${FIX[@]+"${FIX[@]}"} -- "${ERROS[@]}"

echo ">>> clippy: OK"
