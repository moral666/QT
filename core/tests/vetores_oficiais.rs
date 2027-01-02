//! Os algoritmos do nucleo contra vetores publicados por outros: NIST (ACVP) e Wycheproof. Vem de
//! core/tests/vetores/, com a origem no README de la. O ML-KEM-768 e o HKDF estao em core/src, junto
//! das funcoes privadas que usam.

use ed25519_dalek::{Signature, VerifyingKey};
use qt_core::primitives::{aead_decrypt, dh, verify_signature};
use x25519_dalek::{PublicKey, StaticSecret};

/// As linhas de um ficheiro, separadas em campos.
fn linhas(texto: &str) -> impl Iterator<Item = Vec<&str>> {
    texto.lines().filter(|l| !l.starts_with('#')).map(|l| l.split(' ').collect())
}

/// Um campo em hexadecimal; "-" e um campo vazio.
fn bytes(campo: &str) -> Vec<u8> {
    hex::decode(campo.trim_matches('-')).unwrap()
}

fn chave(campo: &str) -> [u8; 32] {
    bytes(campo).try_into().unwrap()
}

/// O segredo certo, ou recusado quando a chave publica e de ordem pequena e o resultado seria zero.
#[test]
fn x25519() {
    let mut recusadas = 0;
    for l in linhas(include_str!("vetores/x25519.txt")) {
        match dh(&StaticSecret::from(chave(l[0])), &PublicKey::from(chave(l[1]))) {
            Ok(segredo) => assert_eq!(hex::encode(segredo), l[2], "{l:?}"),
            Err(_) => {
                assert_eq!(l[2], "recusar", "{l:?}");
                recusadas += 1;
            }
        }
    }
    assert!(recusadas > 0);
}

#[test]
fn ed25519() {
    let (mut sim, mut nao) = (0, 0);
    for l in linhas(include_str!("vetores/ed25519.txt")) {
        let aceite = VerifyingKey::from_bytes(&chave(l[1])).is_ok_and(|k| {
            Signature::from_slice(&bytes(l[2])).is_ok_and(|s| verify_signature(&k, &bytes(l[3]), &s).is_ok())
        });
        // "acceptable": chaves de ordem pequena ou mista, que cada biblioteca trata a sua maneira.
        match l[0] {
            "valid" => {
                assert!(aceite, "{l:?}");
                sim += 1;
            }
            "invalid" => {
                assert!(!aceite, "{l:?}");
                nao += 1;
            }
            _ => {}
        }
    }
    assert!(sim > 0 && nao > 0);
}

#[test]
fn chacha20_poly1305() {
    let (mut sim, mut nao) = (0, 0);
    for l in linhas(include_str!("vetores/chacha20poly1305.txt")) {
        let blob = [bytes(l[2]), bytes(l[4]), bytes(l[5])].concat();
        match aead_decrypt(&chave(l[1]), &blob, &bytes(l[3])) {
            Ok(texto) => {
                assert_eq!((l[0], texto), ("valid", bytes(l[6])), "{l:?}");
                sim += 1;
            }
            Err(_) => {
                assert_eq!(l[0], "invalid", "{l:?}");
                nao += 1;
            }
        }
    }
    assert!(sim > 0 && nao > 0);
}
