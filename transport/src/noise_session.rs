//! Wrapper sobre o Noise Protocol Framework (crate `snow`).
//!
//! Este canal Noise protege o TRANSPORTE (cliente<->servidor/relay) - e uma
//! camada de seguranca separada e adicional ao E2EE de aplicacao que ja
//! existe em `core/` (X3DH + Double Ratchet). Mesmo que este canal seja
//! comprometido, o conteudo das mensagens continua protegido pelo Double
//! Ratchet; esta camada existe para autenticar a ligacao e ofuscar
//! metadados de transporte (evita que um observador de rede identifique
//! trivialmente o protocolo de aplicacao por cima).
//!
//! Padrao escolhido: Noise_XX_25519_ChaChaPoly_SHA256 - permite autenticacao
//! mutua sem que as partes precisem de conhecer antecipadamente a chave
//! estatica uma da outra (adequado para a primeira ligacao cliente-servidor;
//! ligacoes servidor-servidor de federacao podem usar Noise_IK, que exige
//! menos round-trips quando a chave do destino ja e conhecida - TODO futuro).

use snow::{Builder, HandshakeState, TransportState};
use thiserror::Error;
use zeroize::Zeroizing;

const NOISE_PATTERN: &str = "Noise_XX_25519_ChaChaPoly_SHA256";

/// Tamanho maximo de uma mensagem individual do Noise (limite do protocolo).
const MAX_MESSAGE_LEN: usize = 65535;

#[derive(Debug, Error)]
pub enum NoiseError {
    #[error("erro no protocolo Noise: {0}")]
    Protocol(#[from] snow::Error),
    #[error("handshake ainda nao terminou - chame handshake_step ate is_finished() devolver true")]
    HandshakeNotFinished,
    #[error("handshake ja terminou - use encrypt/decrypt em vez de handshake_step")]
    HandshakeAlreadyFinished,
    #[error("chave privada com tamanho invalido (esperado 32 bytes)")]
    InvalidKeyLength,
    #[error("mensagem excede o limite do Noise (65535 bytes)")]
    MessageTooLarge,
    #[error("chave do relay diferente da esperada")]
    RemoteKeyMismatch,
}

/// Par de chaves estaticas Noise, geradas uma vez por instalacao (nao por
/// sessao). Persistido localmente pelo cliente/servidor entre reinicios,
/// para que o par remoto possa reconhecer a mesma identidade de transporte
/// em ligacoes futuras (pinning implicito, similar a um "known_hosts").
pub struct NoiseStaticKeyPair {
    pub private: Vec<u8>,
    pub public: Vec<u8>,
}

pub fn generate_static_keypair() -> Result<NoiseStaticKeyPair, NoiseError> {
    let builder = Builder::new(NOISE_PATTERN.parse()?);
    let keypair = builder.generate_keypair()?;
    Ok(NoiseStaticKeyPair { private: keypair.private, public: keypair.public })
}

/// Reconstroi o par de chaves a partir de bytes privados guardados
/// anteriormente (ex.: lidos de um ficheiro) - permite persistir a
/// identidade de transporte de um servidor/cliente entre reinicios, para
/// que o pinning (`remote_static_public_key`) continue a fazer sentido.
pub fn static_keypair_from_private_bytes(private: &[u8]) -> Result<NoiseStaticKeyPair, NoiseError> {
    if private.len() != 32 {
        return Err(NoiseError::InvalidKeyLength);
    }
    let mut arr = Zeroizing::new([0u8; 32]);
    arr.copy_from_slice(private);
    let secret = x25519_dalek::StaticSecret::from(*arr);
    let public = x25519_dalek::PublicKey::from(&secret);
    Ok(NoiseStaticKeyPair { private: private.to_vec(), public: public.as_bytes().to_vec() })
}

/// Estado de uma sessao Noise em curso de handshake. Depois de
/// `is_finished()` devolver true, converte-se em `NoiseTransport` via
/// `into_transport()`.
pub struct NoiseHandshake {
    state: HandshakeState,
    /// Chave estatica que o par tem de ter. Comparada assim que se sabe a dele: no XX, ao ler a
    /// segunda mensagem, antes de sair a terceira (que leva a minha identidade).
    expected_remote: Option<Vec<u8>>,
    /// A chave do par nao era a esperada: daqui nao sai mais nada.
    refused: bool,
}

impl NoiseHandshake {
    pub fn new_initiator(local_static_private: &[u8]) -> Result<Self, NoiseError> {
        let builder = Builder::new(NOISE_PATTERN.parse()?);
        let state = builder
            .local_private_key(local_static_private)
            .build_initiator()?;
        Ok(Self { state, expected_remote: None, refused: false })
    }

    /// Como `new_initiator`, para um par cuja chave estatica ja se conhece. Se ele mostrar outra,
    /// `read_step` devolve `RemoteKeyMismatch` e o handshake acaba ali.
    pub fn new_initiator_to(local_static_private: &[u8], expected_remote: &[u8]) -> Result<Self, NoiseError> {
        if expected_remote.len() != 32 {
            return Err(NoiseError::InvalidKeyLength);
        }
        Ok(Self { expected_remote: Some(expected_remote.to_vec()), ..Self::new_initiator(local_static_private)? })
    }

    pub fn new_responder(local_static_private: &[u8]) -> Result<Self, NoiseError> {
        let builder = Builder::new(NOISE_PATTERN.parse()?);
        let state = builder
            .local_private_key(local_static_private)
            .build_responder()?;
        Ok(Self { state, expected_remote: None, refused: false })
    }

    pub fn is_finished(&self) -> bool {
        self.state.is_handshake_finished()
    }

    /// Produz a proxima mensagem de handshake a enviar ao par remoto.
    /// Chamar alternadamente entre os dois lados ate `is_finished()`.
    pub fn write_step(&mut self) -> Result<Vec<u8>, NoiseError> {
        self.check_remote()?;
        let mut buf = vec![0u8; MAX_MESSAGE_LEN];
        let len = self.state.write_message(&[], &mut buf)?;
        buf.truncate(len);
        Ok(buf)
    }

    /// Processa uma mensagem de handshake recebida do par remoto.
    pub fn read_step(&mut self, message: &[u8]) -> Result<(), NoiseError> {
        let mut buf = vec![0u8; MAX_MESSAGE_LEN];
        self.state.read_message(message, &mut buf)?;
        self.check_remote()
    }

    /// A chave do par, se ja se sabe, e a esperada?
    fn check_remote(&mut self) -> Result<(), NoiseError> {
        if let (Some(expected), Some(remote)) = (&self.expected_remote, self.state.get_remote_static()) {
            self.refused |= remote != expected.as_slice();
        }
        if self.refused {
            return Err(NoiseError::RemoteKeyMismatch);
        }
        Ok(())
    }

    /// Chave publica estatica do par remoto, disponivel apos o handshake
    /// avancar o suficiente para a ter recebido (padrao XX: apos o 2o passo).
    /// Util para "pinning": comparar com uma chave conhecida anteriormente.
    pub fn remote_static_public_key(&self) -> Option<Vec<u8>> {
        self.state.get_remote_static().map(|k| k.to_vec())
    }

    /// Converte o handshake terminado no estado de transporte (cifra/decifra
    /// de mensagens de aplicacao a partir daqui).
    pub fn into_transport(mut self) -> Result<NoiseTransport, NoiseError> {
        self.check_remote()?;
        if !self.state.is_handshake_finished() {
            return Err(NoiseError::HandshakeNotFinished);
        }
        // Capturar ANTES de consumir o estado: hash do handshake (para
        // channel binding da autenticacao) e chave estatica do par.
        let handshake_hash = self.state.get_handshake_hash().to_vec();
        let remote_static = self.state.get_remote_static().map(|k| k.to_vec());
        let transport = self.state.into_transport_mode()?;
        Ok(NoiseTransport { transport, handshake_hash, remote_static })
    }
}

/// Canal Noise apos o handshake, pronto para cifrar/decifrar mensagens de
/// aplicacao (que, nesta arquitetura, ja vem cifradas pelo Double Ratchet -
/// isto e uma segunda camada, "defesa em profundidade" do transporte).
pub struct NoiseTransport {
    transport: TransportState,
    handshake_hash: Vec<u8>,
    remote_static: Option<Vec<u8>>,
}

impl NoiseTransport {
    /// Hash do handshake: identico nos dois lados desta sessao e unico por
    /// sessao. Usado para ligar (channel binding) a autenticacao de
    /// aplicacao a ESTA sessao Noise, impedindo que uma assinatura seja
    /// reutilizada noutra ligacao.
    pub fn handshake_hash(&self) -> &[u8] {
        &self.handshake_hash
    }

    pub fn remote_static_public_key(&self) -> Option<&[u8]> {
        self.remote_static.as_deref()
    }

    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if plaintext.len() + 16 > MAX_MESSAGE_LEN {
            return Err(NoiseError::MessageTooLarge);
        }
        let mut buf = vec![0u8; plaintext.len() + 16]; // +16 = tag do AEAD
        let len = self.transport.write_message(plaintext, &mut buf)?;
        buf.truncate(len);
        Ok(buf)
    }

    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if ciphertext.len() > MAX_MESSAGE_LEN {
            return Err(NoiseError::MessageTooLarge);
        }
        let mut buf = vec![0u8; ciphertext.len()];
        let len = self.transport.read_message(ciphertext, &mut buf)?;
        buf.truncate(len);
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Handshake ate ao iniciador ler a segunda mensagem.
    fn second_message(expected: impl FnOnce(&NoiseStaticKeyPair) -> Vec<u8>) -> (NoiseHandshake, NoiseHandshake, Result<(), NoiseError>) {
        let (me, relay) = (generate_static_keypair().unwrap(), generate_static_keypair().unwrap());
        let mut a = NoiseHandshake::new_initiator_to(&me.private, &expected(&relay)).unwrap();
        let mut b = NoiseHandshake::new_responder(&relay.private).unwrap();
        b.read_step(&a.write_step().unwrap()).unwrap();
        let second = b.write_step().unwrap();
        let read = a.read_step(&second);
        (a, b, read)
    }

    #[test]
    fn chave_esperada_o_handshake_acaba_como_sempre() {
        let (mut a, mut b, read) = second_message(|relay| relay.public.clone());
        read.unwrap();
        b.read_step(&a.write_step().unwrap()).unwrap();
        let (mut a, mut b) = (a.into_transport().unwrap(), b.into_transport().unwrap());
        assert_eq!(b.decrypt(&a.encrypt(b"ola").unwrap()).unwrap(), b"ola");
    }

    #[test]
    fn outra_chave_para_antes_da_terceira_mensagem() {
        let (mut a, _, read) = second_message(|_| generate_static_keypair().unwrap().public);
        assert!(matches!(read, Err(NoiseError::RemoteKeyMismatch)));
        assert!(matches!(a.write_step(), Err(NoiseError::RemoteKeyMismatch)), "a terceira mensagem nunca sai");
        assert!(matches!(a.into_transport(), Err(NoiseError::RemoteKeyMismatch)));
    }

    #[test]
    fn chave_esperada_com_tamanho_errado() {
        let me = generate_static_keypair().unwrap();
        assert!(matches!(NoiseHandshake::new_initiator_to(&me.private, &[1; 31]), Err(NoiseError::InvalidKeyLength)));
    }
}
