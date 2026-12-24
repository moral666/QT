//! Texto que entra e sai do terminal: o que vem de fora (mensagens, nomes, motivos do relay)
//! mostra-se sem caracteres de controlo, e o texto a enviar pode vir de um ficheiro ou do stdin
//! em vez da linha de comandos, que os outros utilizadores da maquina podem ver.

use std::io::Read;

/// Maior texto lido de um ficheiro ou do stdin (o nucleo tem o seu proprio limite, menor).
const MAX_BYTES: u64 = 1024 * 1024;

/// Caracteres que mudam o terminal ou a ordem das letras no ecra.
fn escondido(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// Uma linha so (nomes, motivos): os caracteres de controlo aparecem como `\u{fffd}`.
pub fn linha(s: &str) -> String {
    s.chars().map(|c| if escondido(c) { '\u{fffd}' } else { c }).collect()
}

/// O texto de uma mensagem. As linhas seguintes ficam marcadas com `|`, para nenhuma se
/// confundir com outra mensagem.
pub fn mensagem(s: &str) -> String {
    let linhas: Vec<String> = s.replace("\r\n", "\n").split('\n').map(|l| linha(&l.replace('\t', " "))).collect();
    linhas.join("\n        | ")
}

/// Le o texto a enviar: `-` e o stdin (o que faltar ler), outro valor e um ficheiro.
pub fn ler(origem: &str) -> Result<String, String> {
    if origem == "-" {
        ler_de(std::io::stdin().lock())
    } else {
        ler_de(std::fs::File::open(origem).map_err(|e| format!("{origem}: {e}"))?)
    }
}

fn ler_de(r: impl Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    r.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("falha ao ler a mensagem: {e}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("mensagem demasiado grande".into());
    }
    String::from_utf8(bytes).map_err(|_| "a mensagem nao e texto UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mostra_sem_caracteres_de_controlo() {
        assert_eq!(linha("Ana Maria çã 👋"), "Ana Maria çã 👋");
        assert_eq!(linha("a\u{1b}[2Kb\rc\nd\u{202e}e\u{7f}"), "a\u{fffd}[2Kb\u{fffd}c\u{fffd}d\u{fffd}e\u{fffd}");
        assert_eq!(mensagem("ola\tmundo"), "ola mundo");
        assert_eq!(mensagem("uma\r\nduas\ntres"), "uma\n        | duas\n        | tres");
        assert!(!mensagem("\u{9b}31m\u{8}\u{8}x\ry").chars().any(|c| c.is_control()));
    }

    #[test]
    fn le_ate_ao_limite() {
        assert_eq!(ler_de("olá\n".as_bytes()).unwrap(), "olá\n");
        assert!(ler_de([0xffu8].as_slice()).is_err());
        assert!(ler_de(std::io::repeat(b'a')).is_err());
        assert!(ler("/nao/existe").is_err());
    }
}
