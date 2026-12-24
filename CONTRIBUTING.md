# Contribuir para o projeto

## Contribuições de código

O QT tem um só mantenedor, que decide e aprova todo o código. Por agora
**não aceito pull requests com código** e quem os abrir fica sem revisão.

A razão é a licença. O projeto está em AGPL-3.0-or-later e também tem uma
licença comercial (ver [`LICENSE-COMMERCIAL.md`](LICENSE-COMMERCIAL.md)).
Aceitar código de outras pessoas complicaria essa combinação. Se um dia isto
mudar, será criado antes um acordo de contribuição, e só depois se aceita
código de outras pessoas.

## O que podes fazer

- **Reportar um problema:** abre uma issue com a versão da app, o que
  esperavas, o que aconteceu e os passos para repetir. Sem dados pessoais.
- **Sugerir uma ideia:** também numa issue.
- **Reportar uma vulnerabilidade:** não uses uma issue pública. Segue o
  [`SECURITY.md`](SECURITY.md).
- **Usar e estudar o código:** podes fazer um fork e correr o teu próprio
  relay, dentro dos termos da AGPL. O guia está em `deploy/`.

## Como o repositório está organizado

Tudo vive neste repositório: o núcleo criptográfico (`core/`), o relay
(`server/`), as apps Android e iPhone, o site (`site/`) e a documentação. Os
clientes usam o mesmo `core/` através da FFI, e tê-los juntos evita que as
plataformas se afastem umas das outras.

Existe um só ramo, o `main`. O CI corre em cada push para ele.

## Regras para o código de criptografia

Valem para o mantenedor e para quem faz um fork.

1. Nenhuma primitiva criptográfica nova sem justificar por que uma
   biblioteca auditada que já está em `Cargo.toml` não serve.
2. Toda a mudança em `ratchet.rs` ou `x3dh.rs` leva um teste em
   `core/tests/` que cobre o caso, e outro que prova que o caso *inválido*
   falha, como em `mensagem_adulterada_deve_falhar`.
3. Nunca escrever em `println!` nem em logs chaves privadas, chaves de
   mensagem ou material derivado, nem em modo debug.
4. Usar `zeroize` em qualquer buffer com material de chave que saia de
   escopo.

## Correr os testes localmente

```bash
sudo apt install redis-server libsqlcipher-dev cmake
redis-server --daemonize yes
cargo test --workspace                          # tudo (precisa do Redis)
cargo test -p qt_core --features pq             # só o núcleo criptográfico
./scripts/clippy.sh                             # o mesmo que o CI corre (--fix corrige sozinho)
```

A verificação de vulnerabilidades em dependências (`cargo audit`) corre à
parte, todos os dias, em `.github/workflows/dependencias.yml`.

## Antes de cada commit

- [ ] `cargo test --workspace` passa
- [ ] `./scripts/clippy.sh` passa
- [ ] Se mexeu em `core/`, os testes foram acrescentados ou atualizados
- [ ] A mensagem do commit explica o *porquê*, não só o *quê*
