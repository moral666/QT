# Vetores de teste

Entradas e resultados conhecidos, para confirmar que o núcleo faz as contas certas. Cada linha é um caso, com
os campos em hexadecimal separados por espaços; a primeira linha de cada ficheiro diz quais são. `-` é um campo
vazio.

| Ficheiro | Origem | Quem o lê |
|---|---|---|
| `mlkem768.txt` | NIST, [ACVP-Server](https://github.com/usnistgov/ACVP-Server), `ML-KEM-encapDecap-FIPS203` (commit `3adf083`) | `core/src/pqxdh.rs` |
| `x25519.txt`, `ed25519.txt`, `chacha20poly1305.txt` | [Wycheproof](https://github.com/C2SP/wycheproof), `testvectors_v1` (commit `cb2308f`), licença Apache 2.0 | `core/tests/vetores_oficiais.rs` |
| `hkdf_sha256.txt` | Wycheproof, o mesmo commit | `core/src/primitives.rs` |
| `primeira_mensagem.txt` | `primeira_mensagem.py`, a partir de [`docs/protocol-spec.md`](../../../docs/protocol-spec.md) | `core/tests/especificacao.rs` |

Os do NIST estão quase todos. Dos do Wycheproof vão os casos difíceis (chaves de ordem pequena, pontos fora da
curva, etiquetas e assinaturas alteradas, limites do Poly1305) e alguns normais.

O `primeira_mensagem.py` não usa o código do núcleo. Para o correr: `pip install cryptography kyber-py`.
