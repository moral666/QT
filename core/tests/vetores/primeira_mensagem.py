#!/usr/bin/env python3
"""A primeira mensagem de uma conversa, feita so a partir de docs/protocol-spec.md (secções 2, 8 e 10).

Não usa nada do núcleo em Rust: as contas são do OpenSSL (pip install cryptography) e do kyber-py
(pip install kyber-py). O teste core/tests/especificacao.rs abre o que sai daqui. Se a especificação e o
núcleo deixarem de dizer o mesmo, falha.

    python3 core/tests/vetores/primeira_mensagem.py > core/tests/vetores/primeira_mensagem.txt
"""
import hashlib

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305
from cryptography.hazmat.primitives.kdf.hkdf import HKDF
from kyber_py.ml_kem import ML_KEM_768


def publica(privada):
    return X25519PrivateKey.from_private_bytes(privada).public_key().public_bytes_raw()


def dh(privada, outra):
    return X25519PrivateKey.from_private_bytes(privada).exchange(X25519PublicKey.from_public_bytes(outra))


def hkdf(ikm, salt, info, tamanho):
    return HKDF(hashes.SHA256(), tamanho, salt, info).derive(ikm)


def be32(n):
    return n.to_bytes(4, "big")


# Chaves fixas, só para este teste. A de quem envia é A, a de quem recebe é B.
IK_A, EK_A, RATCHET_A, EFEMERA = (bytes([n]) * 32 for n in (1, 2, 3, 4))
IK_B, SPK_B, OPK_B = (bytes([n]) * 32 for n in (5, 6, 7))
PQ_PUBLICA_B, PQ_PRIVADA_B = ML_KEM_768._keygen_internal(bytes([8]) * 32, bytes([9]) * 32)
OPK_ID, PQ_ID, SPK_ID = 77, 5, 4
TEXTO = "Olá! Está tudo fechado.".encode()

# Secção 8: PQXDH v2.
segredo_pq, ct = ML_KEM_768._encaps_internal(PQ_PUBLICA_B, bytes([10]) * 32)
t = hashlib.sha256(
    b"QT-PQXDH-v2-transcript" + publica(IK_A) + publica(IK_B) + publica(SPK_B) + publica(EK_A) + publica(OPK_B) + PQ_PUBLICA_B + ct
).digest()
dhs = dh(IK_A, publica(SPK_B)) + dh(EK_A, publica(IK_B)) + dh(EK_A, publica(SPK_B)) + dh(EK_A, publica(OPK_B))
sk = hkdf(b"\xff" * 32 + dhs + segredo_pq, bytes(32), b"QT-PQXDH-v2" + t, 32)

# Secção 2: a primeira mensagem do Double Ratchet.
cadeia = hkdf(dh(RATCHET_A, publica(SPK_B)), sk, b"DoubleRatchet_RootKDF_v1", 64)[32:]
chave = hkdf(cadeia, b"", b"DoubleRatchet_MsgKey_v1", 32)

# Secções 12 e 10: o texto, o enchimento até 256 bytes e o envelope v3.
conteudo = b"\x01\x01" + bytes(range(16)) + (1_798_761_600_000).to_bytes(8, "big") + TEXTO
conteudo = (conteudo + b"\x80").ljust(256, b"\x00")
cabecalho = publica(RATCHET_A) + be32(0) + be32(0)
aad = b"QT-AD-v1" + publica(IK_A) + publica(IK_B) + cabecalho
nonce = bytes([11]) * 12
mensagem = cabecalho + nonce + ChaCha20Poly1305(chave).encrypt(nonce, conteudo, aad)
envelope = b"\x03\x02" + publica(EK_A) + be32(OPK_ID) + be32(PQ_ID) + be32(SPK_ID) + ct + mensagem

# Secção 10: o envelope selado v3.
duas = publica(EFEMERA) + publica(IK_B)
chave = hkdf(dh(EFEMERA, publica(IK_B)), duas, b"QT-SEALED-ENVELOPE-v3", 32)
nonce = bytes([12]) * 12
selado = b"\x03" + publica(EFEMERA) + nonce + ChaCha20Poly1305(chave).encrypt(nonce, publica(IK_A) + envelope, duas)

print("# Feito por primeira_mensagem.py. Não editar à mão.")
for nome, valor in (
    ("identidade_b", IK_B), ("signed_prekey_b", SPK_B), ("one_time_prekey_b", OPK_B), ("ml_kem_b", PQ_PRIVADA_B),
    ("identidade_publica_a", publica(IK_A)), ("segredo", sk), ("conteudo", conteudo), ("selado", selado),
):
    print(nome, valor.hex())
