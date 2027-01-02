//! Double Ratchet: cifra cada mensagem com uma chave unica e vai "rodando"
//! as chaves a cada troca, garantindo forward secrecy (comprometer uma chave
//! nao expoe mensagens passadas) e post-compromise security (a sessao
//! recupera seguranca apos algumas trocas, mesmo se um estado foi exposto).
//!
//! Limite de seguranca importante: MAX_SKIP define quantas mensagens "puladas"
//! (fora de ordem) ficam guardadas em memoria antes de serem descartadas -
//! isto evita que um atacante force acumulo indefinido de chaves (DoS de memoria).

use crate::primitives::{aead_decrypt, aead_encrypt, kdf_chain_key, kdf_root_key, CryptoError, DhKeyPair};
use zeroize::{Zeroize, Zeroizing};
use x25519_dalek::PublicKey;

/// Maximo de mensagens puladas por UM salto (uma cadeia, ou o fim da cadeia anterior).
const MAX_SKIP: usize = 1000;
/// Limite GLOBAL de chaves puladas guardadas (todas as cadeias). Ao exceder,
/// as mais antigas sao descartadas (memoria e disco limitados).
pub const MAX_SKIPPED_TOTAL: usize = 2000;
/// Tamanho maximo dos dados associados da sessao (no estado guardado ocupam 2 bytes de tamanho).
/// Os das apps tem sempre 72 bytes.
const MAX_AD: usize = u16::MAX as usize;

/// Chave de uma mensagem saltada: ((chave DH publica do par, n), message key).
type SkippedKey = (([u8; 32], u32), [u8; 32]);

#[derive(Clone)]
pub struct RatchetState {
    root_key: [u8; 32],
    dh_send: DhKeyPair,
    dh_recv: Option<PublicKey>,
    sending_chain_key: Option<[u8; 32]>,
    receiving_chain_key: Option<[u8; 32]>,
    send_n: u32,
    recv_n: u32,
    /// Chaves puladas por ordem de insercao (a mais antiga primeiro).
    skipped_keys: Vec<SkippedKey>,
    /// PN: tamanho da cadeia de envio ANTERIOR (enviado no cabecalho).
    prev_send_n: u32,
    /// Dados associados da sessao (identidades), no AAD de cada mensagem.
    ad: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct EncryptedMessage {
    pub dh_public: PublicKey,
    /// PN: numero de mensagens da cadeia de envio anterior do remetente.
    pub pn: u32,
    pub n: u32,
    pub ciphertext: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum RatchetError {
    #[error("erro criptografico: {0}")]
    Crypto(#[from] CryptoError),
    #[error("numero de mensagens puladas excede o limite de seguranca ({0})")]
    TooManySkipped(usize),
    #[error("mensagem repetida ou demasiado antiga")]
    MessageTooOld,
    #[error("ratchet nao inicializado corretamente (falta chain key)")]
    Uninitialized,
    #[error("numeros desta cadeia esgotados")]
    ChainExhausted,
    #[error("dados associados da sessao demasiado grandes")]
    AssociatedDataTooLong,
}

impl RatchetState {
    /// Serializa o estado completo da sessao para bytes, para persistencia
    /// local (ver storage/). O chamador e responsavel por cifrar estes
    /// bytes em repouso (ex.: SQLCipher) - esta funcao so faz a
    /// serializacao estrutural, nao adiciona cifra nenhuma por si so.
    ///
    /// Formato (tudo big-endian onde aplicavel):
    /// [32 root_key]
    /// [32 dh_send_private][32 dh_send_public]
    /// [1 has_dh_recv][32 dh_recv_public se has_dh_recv=1]
    /// [1 has_sending_chain][32 sending_chain_key se =1]
    /// [1 has_receiving_chain][32 receiving_chain_key se =1]
    /// [4 send_n][4 recv_n]
    /// [4 skipped_count][entradas: 32 pub + 4 n + 32 key, repetido skipped_count vezes]
    ///
    /// Os bytes levam as chaves todas: sao limpos da memoria quando o chamador os larga.
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        // Tamanho certo desde o inicio: crescer a meio deixava copias parciais por limpar.
        let mut out = Zeroizing::new(Vec::with_capacity(180 + self.skipped_keys.len() * 68 + self.ad.len()));
        out.extend_from_slice(&self.root_key);
        out.extend_from_slice(&*Zeroizing::new(self.dh_send.private.to_bytes()));
        out.extend_from_slice(self.dh_send.public.as_bytes());

        match &self.dh_recv {
            Some(pk) => {
                out.push(1);
                out.extend_from_slice(pk.as_bytes());
            }
            None => out.push(0),
        }
        match &self.sending_chain_key {
            Some(k) => {
                out.push(1);
                out.extend_from_slice(k);
            }
            None => out.push(0),
        }
        match &self.receiving_chain_key {
            Some(k) => {
                out.push(1);
                out.extend_from_slice(k);
            }
            None => out.push(0),
        }

        out.extend_from_slice(&self.send_n.to_be_bytes());
        out.extend_from_slice(&self.recv_n.to_be_bytes());

        out.extend_from_slice(&(self.skipped_keys.len() as u32).to_be_bytes());
        for ((pub_bytes, n), key) in &self.skipped_keys {
            out.extend_from_slice(pub_bytes);
            out.extend_from_slice(&n.to_be_bytes());
            out.extend_from_slice(key);
        }
        // Trailer (estados antigos nao o tem): [4 PN][2 len AD][AD]. O tamanho cabe sempre:
        // `with_associated_data` recusa mais do que `MAX_AD`.
        out.extend_from_slice(&self.prev_send_n.to_be_bytes());
        out.extend_from_slice(&(self.ad.len() as u16).to_be_bytes());
        out.extend_from_slice(&self.ad);

        out
    }

    /// Reconstroi um `RatchetState` a partir dos bytes produzidos por `to_bytes`. Devolve `None`
    /// se o formato nao for exatamente esse: marcas que nao sejam 0 nem 1, bytes a mais ou a menos,
    /// ou uma chave publica que nao e a da privada.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let mut cursor = 0usize;
        let take = |cursor: &mut usize, n: usize| -> Option<&[u8]> {
            let slice = bytes.get(*cursor..*cursor + n)?;
            *cursor += n;
            Some(slice)
        };

        // Escreve logo no estado final: se os bytes estiverem estragados, o `Drop` limpa o que
        // ja la estava.
        let key32 = |cursor: &mut usize| -> Option<Zeroizing<[u8; 32]>> {
            let mut k = Zeroizing::new([0u8; 32]);
            k.copy_from_slice(take(cursor, 32)?);
            Some(k)
        };
        let root_key = key32(&mut cursor)?;
        let dh_send_private_bytes = key32(&mut cursor)?;
        let dh_send_public_bytes: [u8; 32] = take(&mut cursor, 32)?.try_into().ok()?;

        let private = x25519_dalek::StaticSecret::from(*dh_send_private_bytes);
        let public = PublicKey::from(&private);
        if public.as_bytes() != &dh_send_public_bytes {
            return None;
        }
        let mut state = Self::blank(&root_key, DhKeyPair { private, public });

        let present = |cursor: &mut usize| match take(cursor, 1)? {
            [0] => Some(false),
            [1] => Some(true),
            _ => None,
        };
        if present(&mut cursor)? {
            let b: [u8; 32] = take(&mut cursor, 32)?.try_into().ok()?;
            state.dh_recv = Some(PublicKey::from(b));
        }
        if present(&mut cursor)? {
            state.sending_chain_key = Some(*key32(&mut cursor)?);
        }
        if present(&mut cursor)? {
            state.receiving_chain_key = Some(*key32(&mut cursor)?);
        }

        state.send_n = u32::from_be_bytes(take(&mut cursor, 4)?.try_into().ok()?);
        state.recv_n = u32::from_be_bytes(take(&mut cursor, 4)?.try_into().ok()?);

        let skipped_count = u32::from_be_bytes(take(&mut cursor, 4)?.try_into().ok()?);
        if skipped_count as usize > MAX_SKIPPED_TOTAL {
            return None;
        }
        state.reserve_skipped(skipped_count as usize);
        for _ in 0..skipped_count {
            let pub_bytes: [u8; 32] = take(&mut cursor, 32)?.try_into().ok()?;
            let n = u32::from_be_bytes(take(&mut cursor, 4)?.try_into().ok()?);
            state.skipped_keys.push(((pub_bytes, n), *key32(&mut cursor)?));
        }

        if cursor != bytes.len() {
            state.prev_send_n = u32::from_be_bytes(take(&mut cursor, 4)?.try_into().ok()?);
            let l = u16::from_be_bytes(take(&mut cursor, 2)?.try_into().ok()?) as usize;
            state.ad = take(&mut cursor, l)?.to_vec();
            if cursor != bytes.len() {
                return None;
            }
        }
        Some(state)
    }

    fn blank(root_key: &[u8; 32], dh_send: DhKeyPair) -> Self {
        Self {
            root_key: *root_key,
            dh_send,
            dh_recv: None,
            sending_chain_key: None,
            receiving_chain_key: None,
            send_n: 0,
            recv_n: 0,
            skipped_keys: Vec::new(),
            prev_send_n: 0,
            ad: Vec::new(),
        }
    }

    /// Garante lugar para mais `extra` chaves puladas. Se for preciso mudar para um bloco maior, o
    /// antigo e limpo antes de ser devolvido (o `Vec` sozinho nao o faz).
    fn reserve_skipped(&mut self, extra: usize) {
        let need = self.skipped_keys.len() + extra;
        if need <= self.skipped_keys.capacity() {
            return;
        }
        let mut bigger = Vec::with_capacity(need);
        bigger.extend_from_slice(&self.skipped_keys);
        wipe_skipped(&mut self.skipped_keys);
        self.skipped_keys = bigger;
    }

    /// Tira a chave `i`. As seguintes descem um lugar; o que sobra no fim e limpo.
    fn take_skipped(&mut self, i: usize) -> Zeroizing<[u8; 32]> {
        let key = Zeroizing::new(self.skipped_keys[i].1);
        self.drop_skipped(i, 1);
        key
    }

    fn drop_skipped(&mut self, from: usize, count: usize) {
        let keep = self.skipped_keys.len() - count;
        self.skipped_keys.copy_within(from + count.., from);
        wipe_skipped(&mut self.skipped_keys[keep..]);
        self.skipped_keys.truncate(keep);
    }

    /// Inicializacao pelo lado que INICIOU o X3DH (Alice), ja conhecendo
    /// a signed pre-key publica de Bob como primeira chave DH remota.
    pub fn init_as_initiator(shared_secret: [u8; 32], their_dh_public: PublicKey) -> Result<Self, RatchetError> {
        let shared_secret = Zeroizing::new(shared_secret);
        let dh_send = DhKeyPair::generate();
        let dh_out = Zeroizing::new(crate::primitives::dh(&dh_send.private, &their_dh_public)?);
        let (mut new_root, mut sending_chain) = kdf_root_key(&shared_secret, &dh_out);
        let mut state = Self::blank(&new_root, dh_send);
        state.dh_recv = Some(their_dh_public);
        state.sending_chain_key = Some(sending_chain);
        new_root.zeroize();
        sending_chain.zeroize();
        Ok(state)
    }

    /// Inicializacao pelo lado que RESPONDEU ao X3DH (Bob). O par de chaves
    /// DH inicial de Bob e a propria signed pre-key ja publicada.
    pub fn init_as_responder(shared_secret: [u8; 32], my_signed_pre_key: DhKeyPair) -> Self {
        Self::blank(&Zeroizing::new(shared_secret), my_signed_pre_key)
    }

    /// Numero de chaves puladas atualmente guardadas (sempre <= MAX_SKIPPED_TOTAL).
    pub fn skipped_key_count(&self) -> usize {
        self.skipped_keys.len()
    }

    /// Associa os dados da sessao (ver `identity::session_associated_data`).
    /// Tem de ser igual nos dois lados, ou nenhuma mensagem autentica.
    pub fn with_associated_data(mut self, ad: Vec<u8>) -> Result<Self, RatchetError> {
        if ad.len() > MAX_AD {
            return Err(RatchetError::AssociatedDataTooLong);
        }
        self.ad = ad;
        Ok(self)
    }

    fn dh_ratchet_step(&mut self, their_new_dh_public: PublicKey) -> Result<(), RatchetError> {
        self.prev_send_n = self.send_n;
        // As saidas DH e as copias locais das chaves derivadas sao zeradas logo a seguir
        // (o estado guarda a sua propria copia).
        let mut dh_out = crate::primitives::dh(&self.dh_send.private, &their_new_dh_public)?;
        let (mut new_root, mut recv_chain) = kdf_root_key(&self.root_key, &dh_out);
        dh_out.zeroize();
        self.root_key = new_root;
        self.receiving_chain_key = Some(recv_chain);
        new_root.zeroize();
        recv_chain.zeroize();
        self.dh_recv = Some(their_new_dh_public);
        self.recv_n = 0;

        self.dh_send = DhKeyPair::generate();
        let mut dh_out2 = crate::primitives::dh(&self.dh_send.private, &their_new_dh_public)?;
        let (mut new_root2, mut send_chain) = kdf_root_key(&self.root_key, &dh_out2);
        dh_out2.zeroize();
        self.root_key = new_root2;
        self.sending_chain_key = Some(send_chain);
        new_root2.zeroize();
        send_chain.zeroize();
        self.send_n = 0;
        Ok(())
    }

    /// Cifra uma mensagem. TRANSACIONAL, como `decrypt`: a cadeia e o numero so avancam depois de
    /// a cifra sair bem. Qualquer falha deixa `self` exatamente como estava.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<EncryptedMessage, RatchetError> {
        let chain = Zeroizing::new(self.sending_chain_key.ok_or(RatchetError::Uninitialized)?);
        let n = self.send_n;
        let next_n = n.checked_add(1).ok_or(RatchetError::ChainExhausted)?;
        // As duas chaves derivadas sao limpas ao sair, tambem se a cifra falhar.
        let keys = Zeroizing::new(kdf_chain_key(&chain));
        let (message_key, next_chain) = &*keys;

        let dh_public = self.dh_send.public;
        let pn = self.prev_send_n;
        let aad = build_aad(&self.ad, &dh_public, pn, n);
        let ciphertext = aead_encrypt(message_key, plaintext, &aad)?;
        self.sending_chain_key = Some(*next_chain);
        self.send_n = next_n;

        Ok(EncryptedMessage { dh_public, pn, n, ciphertext })
    }

    /// Decifra uma mensagem. TRANSACIONAL: trabalha numa COPIA do estado e so
    /// a confirma se o AEAD autenticar. Qualquer falha (forjada, corrompida,
    /// repetida, demasiadas puladas...) deixa `self` exatamente como estava.
    pub fn decrypt(&mut self, msg: &EncryptedMessage) -> Result<Vec<u8>, RatchetError> {
        let mut work = self.clone();
        let plaintext = work.decrypt_unchecked(msg)?;
        *self = work; // so aqui o estado avanca
        Ok(plaintext)
    }

    /// Guarda as chaves das mensagens `recv_n..until` da cadeia atual.
    fn skip_message_keys(&mut self, dh_public: &[u8; 32], until: u32) -> Result<(), RatchetError> {
        if until <= self.recv_n {
            return Ok(());
        }
        if (until - self.recv_n) as usize > MAX_SKIP {
            return Err(RatchetError::TooManySkipped(MAX_SKIP));
        }
        let mut chain = self.receiving_chain_key.ok_or(RatchetError::Uninitialized)?;
        self.reserve_skipped((until - self.recv_n) as usize);
        while self.recv_n < until {
            let (mut mk, mut next) = kdf_chain_key(&chain);
            self.skipped_keys.push(((*dh_public, self.recv_n), mk));
            mk.zeroize();
            chain = next;
            next.zeroize();
            self.recv_n += 1;
        }
        self.receiving_chain_key = Some(chain);
        chain.zeroize();
        let excess = self.skipped_keys.len().saturating_sub(MAX_SKIPPED_TOTAL);
        self.drop_skipped(0, excess);
        Ok(())
    }

    fn decrypt_unchecked(&mut self, msg: &EncryptedMessage) -> Result<Vec<u8>, RatchetError> {
        let dh_bytes = msg.dh_public.to_bytes();

        // 1. Mensagem fora de ordem de uma cadeia ja conhecida?
        let aad = build_aad(&self.ad, &msg.dh_public, msg.pn, msg.n);
        if let Some(i) = self.skipped_keys.iter().position(|(k, _)| k.0 == dh_bytes && k.1 == msg.n) {
            let mk = self.take_skipped(i);
            return Ok(aead_decrypt(&mk, &msg.ciphertext, &aad)?);
        }

        // 2. Nova chave DH do par: guarda o resto da cadeia ANTERIOR (ate PN)
        //    e roda o DH ratchet.
        let needs_dh_step = match &self.dh_recv {
            Some(current) => current.as_bytes() != &dh_bytes,
            None => true,
        };
        if needs_dh_step {
            if let Some(old) = self.dh_recv {
                if self.receiving_chain_key.is_some() {
                    self.skip_message_keys(&old.to_bytes(), msg.pn)?;
                }
            }
            self.dh_ratchet_step(msg.dh_public)?;
        }

        // 3. Cadeia atual: mensagem ja consumida (e nao guardada) = repetida.
        if msg.n < self.recv_n {
            return Err(RatchetError::MessageTooOld);
        }
        self.skip_message_keys(&dh_bytes, msg.n)?;
        let mut chain = self.receiving_chain_key.ok_or(RatchetError::Uninitialized)?;
        let (mut mk, mut next) = kdf_chain_key(&chain);
        chain.zeroize();
        self.receiving_chain_key = Some(next);
        next.zeroize();
        self.recv_n = self.recv_n.checked_add(1).ok_or(RatchetError::ChainExhausted)?;
        let r = aead_decrypt(&mk, &msg.ciphertext, &aad);
        mk.zeroize();
        Ok(r?)
    }
}

impl Drop for RatchetState {
    fn drop(&mut self) {
        self.root_key.zeroize();
        if let Some(k) = self.sending_chain_key.as_mut() { k.zeroize(); }
        if let Some(k) = self.receiving_chain_key.as_mut() { k.zeroize(); }
        wipe_skipped(&mut self.skipped_keys);
    }
}

fn wipe_skipped(keys: &mut [SkippedKey]) {
    for (_, k) in keys {
        k.zeroize();
    }
}

/// Vincula o header (chave DH + numero da mensagem) criptograficamente ao
/// conteudo via AAD do AEAD - impede que um atacante na rede troque o
/// numero da mensagem ou a chave DH anunciada sem invalidar a autenticacao.
fn build_aad(ad: &[u8], dh_public: &PublicKey, pn: u32, n: u32) -> Vec<u8> {
    let mut aad = Vec::with_capacity(ad.len() + 40);
    aad.extend_from_slice(ad);
    aad.extend_from_slice(dh_public.as_bytes());
    aad.extend_from_slice(&pn.to_be_bytes());
    aad.extend_from_slice(&n.to_be_bytes());
    aad
}
