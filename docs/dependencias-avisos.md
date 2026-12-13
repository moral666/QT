# Avisos de segurança nas dependências

O workflow "Dependências" corre o `cargo audit` todos os dias sobre o `Cargo.lock` da raiz, do `fuzz`
e do `tools/call-demo`. Esta página regista o estado, as decisões e as razões. Os avisos aceites ficam em `.cargo/audit.toml`.

Última revisão: 13 de dezembro de 2026, sobre o código do commit `0f69224`.

## Aviso aceite

**RUSTSEC-2026-0620** (`curve25519-dalek` 4.1.3): erro de cálculo no backend AVX-512, que só existe em
x86_64 (<https://rustsec.org/advisories/RUSTSEC-2026-0620>).

- Na série 4.x esse código só é compilado com o Rust nightly (`build.rs`, `cfg(nightly)`).
- As apps e os relays compilam com o Rust estável: os workflows usam o 1.100.0 e o script de
  instalação dos relays usa o canal estável.
- As apps correm em telemóveis ARM, e o aviso só afeta x86_64.
- Só o fuzz usa o nightly, e não é distribuído.
- O X25519 não é afetado.
- Correção definitiva: `curve25519-dalek` 5.1, que obriga a subir o `ed25519-dalek` e o
  `x25519-dalek` para a versão 3. É uma subida grande nas bibliotecas de criptografia: tem de ser
  testada com apps antigas contra relays novos.
- Rever em março de 2027, ou antes se essas versões saírem estáveis.

## Já corrigido

- **`snow`** (RUSTSEC-2026-0626): passou à 0.9.7 em 11 de dezembro. A app 1.1.2 e os relays já
  instalados foram compilados com a 0.9.6; a correção chega na próxima atualização. O risco é baixo:
  o código larga a sessão ao primeiro erro do handshake, e o formato na rede é o mesmo.
- **`tokio`, `rustix` e `libsqlite3-sys`** (avisos de 14 de novembro): corrigidos. O SQLCipher
  embutido (4.20, com SQLite 3.54.1) já traz a correção do RUSTSEC-2026-0459.
- **Listas de versões (13 de dezembro):** `pin-project-lite` 0.2.17, retirado do registo, passou à
  0.2.19. Os `Cargo.lock` do `fuzz` e do `tools/call-demo` estavam desatualizados em relação aos
  `Cargo.toml` (o `fuzz` ainda tinha o `rusqlite` 0.31). Foram sincronizados e atualizados (`snow`
  0.9.7, `serde` 1.0.230, que substitui a 1.0.229 retirada do registo, `serde_json`, `url`,
  `rustls-webpki` e `webpki-roots`), e o workflow passa a auditá-los também. O aviso aceite acima
  vale para os três.

## Sem manutenção, sem correção disponível

`bincode`, `paste` e `basic-toml` vêm do UniFFI 0.28 e servem para compilar, não para o código que
corre. O UniFFI 0.33 já não os usa; a subida muda os bindings Kotlin e Swift e pede uma versão nova
das apps. O `fxhash` só aparece na CLI.

## A tratar

- O CI nunca compila com o Rust 1.89, que é o mínimo declarado. Juntar essa compilação.

## O que o `cargo audit` não cobre

- O código C embutido: SQLCipher 4.20 (SQLite 3.54.1), OpenSSL 3.6.3 e libopus. O `opusic-sys` está
  preso em `=0.7.5` por causa do DRED (o motivo está escrito no `Cargo.toml`).
- A cópia modificada do `tungstenite` em `vendor/`: a verificação à mão encontrou só o aviso
  RUSTSEC-2023-0065, que não afeta a versão 0.24.

## Versões atrasadas, sem aviso hoje

`redis` 0.25 (há a 1.8), `tokio-tungstenite` 0.24 (há a 0.30, presa pela cópia modificada), `uniffi`
0.28 (0.33), `jsonwebtoken` 9 (12), `ed25519-dalek` 2 (3) e `snow` 0.9 (0.10).
