//! Lista de medalhas retiradas (`qt_core::badge_revoked`), partilhada pelas ferramentas `badge` e
//! `comunidade`. Sai do registo das medalhas (`<db>.registo`) e fica ao lado dele, ja assinada,
//! em `<db>.retiradas`. So muda quando ha mais um certificado que deixou de valer.

use qt_core::badge_revoked::RevokedList;
use serde::Deserialize;
use std::path::Path;

/// Uma linha do registo.
#[derive(Deserialize)]
struct Linha {
    membro: String,
    badge: u8,
    emitido_em_ms: i64,
}

fn unhex32(h: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    if h.len() != 64 || !h.is_ascii() {
        return None;
    }
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// Atualiza a lista a partir do registo e de outros certificados conhecidos (membro em hex,
/// medalha e data). Devolve a lista, e os bytes assinados a publicar.
pub fn atualizar(
    issuer_seed: &[u8; 32],
    registo: &Path,
    outros: &[(String, u8, i64)],
) -> Result<(RevokedList, Vec<u8>), String> {
    let texto = std::fs::read_to_string(registo).map_err(|e| format!("{}: {e}", registo.display()))?;
    let mut emitidos: Vec<([u8; 32], u8, i64)> = Vec::new();
    for (i, linha) in texto.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        // Uma linha por ler podia deixar passar por boa uma medalha retirada.
        let lida = serde_json::from_str::<Linha>(linha).ok().and_then(|l| Some((unhex32(&l.membro)?, l.badge, l.emitido_em_ms)));
        emitidos.push(lida.ok_or_else(|| format!("{}: linha {} estragada", registo.display(), i + 1))?);
    }
    emitidos.extend(outros.iter().filter_map(|(m, b, em)| Some((unhex32(m)?, *b, *em))));

    let ficheiro = registo.with_extension("retiradas");
    let emissor = qt_core::badge::issuer_public(issuer_seed);
    let anterior = match std::fs::read(&ficheiro) {
        Ok(b) => Some((RevokedList::open(&emissor, &b).ok_or_else(|| format!("{}: ficheiro estragado", ficheiro.display()))?, b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", ficheiro.display())),
    };
    let agora = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let lista = RevokedList::from_registry(issuer_seed, &emitidos, anterior.as_ref().map(|(l, _)| l), agora);
    if let Some((l, bytes)) = anterior {
        if l == lista {
            return Ok((l, bytes));
        }
    }
    let bytes = lista.sign(issuer_seed).ok_or("demasiadas medalhas retiradas para uma lista")?;
    // Primeiro ao lado e depois por cima: nunca fica um ficheiro a meio.
    let novo = registo.with_extension("retiradas.novo");
    std::fs::write(&novo, &bytes)
        .and_then(|()| std::fs::rename(&novo, &ficheiro))
        .map_err(|e| format!("{}: {e}", ficheiro.display()))?;
    Ok((lista, bytes))
}
