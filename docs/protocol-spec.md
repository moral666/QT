# Especificação do Protocolo (v0.1: congelado para testes)

> **Formatos atuais.** As secções 8–14 no fim deste ficheiro descrevem os
> formatos e fluxos **atuais** usados pela API `QtClient`, pelas apps e pelo
> relay autenticado; onde divergem das secções 3, 4 e 6 (escritas para a v0.1),
> **prevalecem as secções 8–14**. Mudanças de formato desde a v0.1, cada uma
> motivada por um problema real: (1) o bundle PQXDH passou a ser assinado
> *incluindo a chave ML-KEM* (bundle v2) e depois também a identidade X25519
> (bundle v3); (2) o relay exige autenticação e entrega *at-least-once* com
> `AckMessages`; (3) `DeliveredMessage` ganhou `id`; (4) `RatchetState::decrypt`
> é transacional (sem mudança de formato); (5) envelope v2, com `PN` no
> cabeçalho do ratchet e a caixa selada ligada ao envelope; (6) anexos (secção 14).

## Estado deste documento

Rascunho inicial. Cobre o que já está implementado, **compilado e testado**
em `core/`, e o que falta antes de qualquer uso real. Não é ainda uma
especificação formal revisada por pares.

## Nota sobre estabilidade do formato

Os formatos de fio descritos aqui (X3DH/PQXDH, mensagens do Double
Ratchet, envelope do sealed sender, bundle serializado em
`cli/src/wire_format.rs`) estão **congelados nesta versão (v0.1)**
enquanto decorre a bateria de testes de robustez e fuzzing. Qualquer mudança ao formato de bytes trocados entre
cliente e servidor, ou entre dois clientes, deve:

1. Ser justificada por um problema real encontrado (bug de segurança,
   limitação genuína), não por preferência estética
2. Incluir um número de versão explícito no formato afetado, para que
   clientes antigos e novos consigam, no mínimo, detetar a incompatibilidade
   em vez de falhar de forma confusa
3. Ser registada aqui e no `CHANGELOG.md`

Isto existe para que o trabalho de testes (`docs/threat-model.md`,
`core/fuzz/`) tenha um alvo estável, em vez de estar sempre a testar um
formato que já mudou outra vez.

## Índice

1. [Handshake inicial](#1-handshake-inicial-implementado-e-testado): X3DH e PQXDH
2. [Double Ratchet](#2-double-ratchet-implementado): cifra contínua, forward secrecy
3. [Camada de transporte](#3-camada-de-transporte-implementada-e-testada): Noise sobre WebSocket
4. [Servidor/relay](#4-servidorrelay-implementado-e-testado): fila de mensagens e contas no disco
5. [Armazenamento local](#5-armazenamento-local-no-cliente-implementado-e-testado): SQLCipher
6. [Bindings FFI](#6-bindings-ffi-androidiospython-implementado-e-testado): Kotlin/Swift/Python
7. [Sealed sender](#7-sealed-sender-implementado-e-testado): esconder o remetente do servidor
8. a 27. Formatos atuais (no fim do ficheiro): qual fluxo estabelece a sessão, bundle v4,
   envelope v3, protocolo do relay, mensagem dentro do ratchet, sessões cruzadas e
   eliminação, anexos (imagens, GIFs, voz e ficheiros), grupos, presença, notificações,
   chamadas de voz e vídeo, foto de perfil, badges, denúncias, recuperação, acesso por conta,
   federação de relays, Comunidade e chamadas de grupo

*(Se preferires uma explicação sem jargão técnico, começa antes por
o [`README.md`](../README.md). Este
documento aqui é a referência técnica detalhada, não a porta de entrada.)*

## 1. Handshake inicial: implementado e testado

Duas variantes, ambas em `core/`, ambas com testes de integração a passar:

**X3DH clássico** (`core/src/x3dh.rs`): 3-4x Diffie-Hellman (X25519) via
HKDF-SHA256, com:
- Assinatura Ed25519 da signed pre-key, verificada pelo iniciador antes de
  confiar nela (protege contra um servidor malicioso substituir a chave).
- One-time pre-key opcional (DH4), com degradação graciosa quando o
  servidor não tem nenhuma disponível.
- Testado em `core/tests/full_flow.rs` (4 testes, incluindo casos que
  devem falhar: assinatura adulterada, mensagem adulterada).

**PQXDH** (`core/src/pqxdh.rs`, atrás da feature `pq`): a mesma estrutura,
com um encapsulamento ML-KEM-768 (Kyber, FIPS 203) combinado no HKDF final,
para resistência a "colher agora, decifrar depois" por um adversário com
computador quântico futuro. Exige Rust 1.81+ (dependência `hybrid-array`).
Testado em `core/tests/pqxdh_flow.rs`.

**Pendente**: nenhum dos dois expõe ainda uma API para o servidor consumir
one-time pre-keys de um pool (isso é lógica de servidor, fora do escopo de
`core/`; ver secção 4 do roadmap geral do projeto).

## 2. Double Ratchet: implementado

Implementado em `core/src/ratchet.rs`, seguindo a especificação de Perrin/
Marlinspike (Signal, 2016): symmetric-key ratchet (uma chave nova por
mensagem, via `kdf_chain_key`) + DH ratchet (nova geração de chaves a cada
"turno" da conversa, via `kdf_root_key`).

Garantias já cobertas por teste (`core/tests/full_flow.rs`):
- Mensagens em sequência decifram corretamente
- DH ratchet step ocorre corretamente quando o outro lado responde
- Mensagens fora de ordem (chegada atrasada) decifram via `skipped_keys`
- Ciphertext adulterado é rejeitado (autenticação do AEAD)

**Limite de segurança já implementado**: `MAX_SKIP = 1000` em `ratchet.rs`
evita que um atacante force acumulação indefinida de chaves puladas em
memória (mitigação de DoS).

**Pendente**: persistência do `RatchetState` em disco (via SQLCipher, ver
seção 4). Atualmente o estado só existe em memória durante o processo.

## 3. Camada de transporte: implementada e testada

Noise Protocol Framework (`Noise_XX_25519_ChaChaPoly_SHA256`) sobre
WebSocket, implementado em `transport/` (crate `qt_transport`),
usando `snow` (Noise) + `tokio-tungstenite` (WebSocket) + `tokio` (runtime
async). Mantém-se agnóstica de conteúdo: só vê bytes já cifrados pelo
Double Ratchet, nunca decifra a camada de aplicação.

Testado de ponta a ponta em `demo/tests/e2e_over_real_websocket.rs`: um
servidor WebSocket real sobe em `localhost`, um cliente liga-se, os dois
fazem o handshake Noise, e uma mensagem já cifrada pelo Double Ratchet
viaja através da ligação, e a decifragem em ambas as camadas (Noise e
depois Double Ratchet) é verificada no final.

**Pendente antes de produção:**

- **TLS (`wss://`)**: o transporte atual usa `ws://` puro (sem TLS),
  adequado apenas para testes locais. Em produção, `wss://` deve ser a
  primeira camada de defesa de rede, com o Noise por cima como segunda
  camada de autenticação mútua independente da CA/PKI do TLS.
- **Padrão Noise_IK**: a federação (secção 25) usa o mesmo `Noise_XX` das apps,
  com a chave do par fixada. Como a chave estática do destino já é conhecida,
  `Noise_IK` pouparia um round-trip em cada ligação entre relays.
- **Pinning da chave estática Noise (lado cliente)**: feito. O cliente diz à
  partida que chave espera (`NoiseHandshake::new_initiator_to`; na FFI,
  `relay_noise_session(relay_public_key)`, 32 bytes) e o núcleo compara-a logo
  que lê a 2.ª mensagem do handshake. Se for outra, para aí: a 3.ª mensagem,
  que leva a chave estática do cliente, nunca é escrita. Não depende do código
  Kotlin nem Swift. Testes: `transport/src/noise_session.rs`.
- **Servidor/relay real**: o teste atual simula ambos os lados (cliente e
  "servidor") no mesmo processo de teste. Falta um binário de servidor
  real, com fila de mensagens e lógica de entrega assíncrona (ver secção
  seguinte do roadmap geral do projeto).

## 4. Servidor/relay: implementado e testado

Implementado em `server/` (crate `qt_server`): fila de
mensagens + diretório de pre-keys públicas **persistidos no disco**, em
SQLCipher (desde 25/12/2026; antes, em Redis), comunicando através do
canal Noise/WebSocket já validado na secção anterior. O relay só responde
`Ack` depois de a escrita estar no disco (fsync) ou de o destinatário a confirmar
(entrega direta, §11), e uma one-time prekey é
tirada e apagada na mesma transação, antes de sair. No Redis fica o que é
de todos ou dura pouco: denúncias, Comunidade, contagem dos anexos, ordens
do operador já vistas, medalhas retiradas e provas de trabalho já usadas. As filas têm TTL automático de 30 dias sem
serem levantadas, renovado a cada nova mensagem.

Protocolo de aplicação (`server/src/protocol.rs`, serializado em JSON por
simplicidade nesta fase):
- `RegisterPreKeyBundle` / `FetchPreKeyBundle`: diretório de pre-keys
- `SendMessage { to, sealed_from, ciphertext }` / `FetchMessages`: fila de
  entrega assíncrona. O servidor sabe `to` (precisa disso para rotear),
  mas **já não sabe quem enviou**: `sealed_from` é um envelope selado
  (ver secção 7) que só o destinatário consegue abrir.

Testado em `server/tests/relay_flow.rs` contra uma base de dados e um Redis reais (não mockados),
incluindo o caso mais importante de um relay: **entrega assíncrona real**.
Alice liga-se, envia, desliga-se; só depois Bob se liga (ligação TCP
separada) e recebe da fila, decifrando corretamente com o Double Ratchet
do lado dele.

**Persistência**: `server/tests/contas_no_disco.rs` mata o relay (SIGKILL) a meio
de envios e confirma que tudo o que teve `Ack` está lá quando ele volta. A
primeira confirmação, ainda com o Redis, foi feita à mão: registado o bundle de Bob → processo do servidor morto com `kill -9` →
confirmado no Redis (`redis-cli KEYS`) que os dados continuavam lá →
subido um servidor completamente novo (chave estática Noise diferente,
novo processo) → Alice conseguiu enviar uma mensagem a Bob sem ninguém se
ter registado outra vez, e Bob recebeu-a corretamente.

**Pendente antes de produção:**

- **Federação**: feita (29/10/2026), federação fechada entre os relays da mesma
  lista, fases 1 a 4 (ver secção 25).
- **Rate limiting / autenticação de registo**: neste momento qualquer
  ligação pode registar um bundle para qualquer `user_id`; falta lógica
  de autenticação (ex.: provar posse da identity key correspondente antes
  de aceitar um `RegisterPreKeyBundle`).

**Chave estática Noise do servidor (implementada e testada)**: já não é
gerada de novo a cada arranque. `server/src/bin/relay_server.rs` carrega-a
de um ficheiro local (`NOISE_KEY_PATH`, por omissão `relay_noise_key.bin`,
permissões `0600`), gerando-a apenas no primeiro arranque. Testado matando
o processo com `kill -9` e arrancando um novo: a chave pública impressa
foi exatamente a mesma nos dois arranques. A função de reconstrução
(`static_keypair_from_private_bytes`, em `transport/src/noise_session.rs`)
deriva a chave pública X25519 a partir dos bytes privados guardados.

Nota de segurança documentada no próprio binário: a chave fica em texto
simples no disco (só protegida por permissões do sistema de ficheiros),
aceitável para um servidor com acesso físico controlado, mas não é o
nível de proteção usado para chaves de utilizador final (essas usam
SQLCipher, ver secção 5).

## 5. Armazenamento local (no cliente): implementado e testado

Implementado em `storage/` (crate `qt_storage`): SQLCipher
(ligado à biblioteca do sistema `libsqlcipher`, não uma reimplementação
própria de cifra), guardando:
- A identidade do utilizador (`core::primitives::DhKeyPair` de identidade,
  `SigningKeyPair`, signed pre-key, one-time pre-key)
- Sessões de Double Ratchet por contacto, usando `RatchetState::to_bytes()`/
  `from_bytes()` (adicionado a `core/` especificamente para permitir esta
  persistência sem acoplar `core/` a nenhuma biblioteca de serialização)

Testado em `storage/tests/persistence.rs`: identidade e sessão sobrevivem a
fechar e reabrir a ligação à base de dados; uma passphrase errada não
consegue ler os dados; confirmado manualmente (fora do teste automatizado)
que o ficheiro em disco não contém a assinatura padrão do SQLite nem
nenhum conteúdo legível.

**Integração completa testada**: `cli/src/bin/messenger.rs` liga tudo isto
- `identity`, `register`, `send`, `receive` como comandos completamente
separados (processos reais distintos, não simulados). Testado manualmente:
Bob cria identidade → publica bundle → Alice cria identidade → envia
mensagem (X3DH automático, primeira sessão) → Bob recebe e decifra num
processo separado → segunda mensagem confirma que a sessão persistida
continua corretamente. O wire format da primeira mensagem de uma sessão
inclui um pequeno cabeçalho extra (identity key + ephemeral key do X3DH,
ver `cli/src/bin/messenger.rs` para o formato exato) para o destinatário
conseguir completar o handshake de forma completamente assíncrona.

**Pendente antes de produção:**

- **Origem da passphrase**: atualmente é um argumento de linha de
  comandos. Numa app real, tem de vir do Android Keystore / iOS Secure
  Enclave, nunca um literal no código nem passada por argumento (fica no
  histórico do shell).
- **One-time pre-key reutilizada**: o CLI atual usa sempre a mesma
  one-time pre-key para todos os handshakes recebidos (simplificação
  documentada). Em produção, cada uma deve ser consumida uma única vez e
  substituída por uma nova.
- **`PRAGMA secure_delete = ON`** já está ativo (relevante para mensagens
  que desaparecem não deixarem resíduos recuperáveis), mas ainda não há
  lógica de TTL/expiração de mensagens implementada.

## 6. Bindings FFI (Android/iOS/Python): implementado e testado

Implementado em `ffi/` (crate `qt_ffi`), usando
[uniffi](https://mozilla.github.io/uniffi-rs/) (a mesma ferramenta usada
pelo Signal e por vários projetos Mozilla). Desenho **maioritariamente
funcional**: a generalidade das funções expostas recebem e devolvem
bytes/records simples, sem estado partilhado entre a fronteira FFI: o
cliente móvel guarda os bytes de estado (identidade, sessão) exatamente
como o `storage/` já faz no lado desktop, só que no armazenamento seguro
nativo do SO (Keystore no Android, Secure Enclave no iOS).

**API do núcleo** (funcional, bytes dentro/fora): geração de chaves
DH/assinatura, `sign_signed_pre_key`, `x3dh_initiate`/`x3dh_respond`,
`ratchet_init_as_initiator`/`init_as_responder`/`encrypt`/`decrypt`,
`seal_sender`/`unseal_sender`.

**API de transporte** (`NoiseSession`, objeto com estado): ao contrário do
resto, o handshake Noise é interativo (várias trocas de mensagens), por
isso é exposto como um objeto com estado (`uniffi::Object`) em vez de
funções puras: `new_initiator`/`new_responder`, `write_step`/`read_step`
(o handshake propriamente dito), `is_finished`, e depois de terminado,
`encrypt`/`decrypt` para as mensagens de aplicação. O envio/receção real
dos bytes pela rede continua do lado Kotlin/Swift (usando uma biblioteca
de WebSocket normal, ex.: OkHttp); o `NoiseSession` só trata da parte
criptográfica.

Gerados e testados bindings para **Kotlin**, **Swift**, e **Python**
(`ffi/generate_bindings.sh`). Testado com 7 testes reais a partir do
Python (`ffi/tests/test_ffi_bindings.py`) cobrindo X3DH, Double Ratchet e
sealed sender através da fronteira FFI, e mais um teste dedicado ao
`NoiseSession` (`ffi/tests/test_noise_session.py`): handshake completo
entre duas sessões + troca de mensagens cifradas nos dois sentidos.

**Testado também num Android real** (emulador): uma app mínima em Kotlin,
consumindo os bindings gerados, correu o fluxo completo (geração de
identidade, X3DH, Double Ratchet, sealed sender), tudo dentro do
telemóvel, com resultado visível no ecrã.

**Pendente antes de produção:**

- **App Android/iOS completa**: o que existe é uma demo de um ecrã (prova
  que o FFI funciona no dispositivo), não ainda uma app com ecrã de
  conversa, lista de contactos, ou ligação de rede real a um servidor.
- **Empacotamento para Android**: as bibliotecas nativas (`.so`) já são
  geradas via `cargo-ndk` para arm64-v8a/armeabi-v7a/x86_64, mas ainda não
  empacotadas num `.aar` publicável.
- **Empacotamento para iOS**: falta gerar um `XCFramework` a partir da
  biblioteca estática, para consumo direto no Xcode (ainda não testado em
  iOS, só Android).
- **`storage/` (SQLCipher) não é exposto via FFI**, de propósito: uma
  app móvel real deve usar o armazenamento seguro nativo do próprio SO
  (Keystore/EncryptedSharedPreferences no Android, Secure Enclave no iOS),
  não SQLCipher cross-compilado, que traria complexidade extra sem
  necessidade.

## 7. Sealed sender: implementado e testado

Implementado em `core/src/sealed_sender.rs`: cifra anónima (estilo ECIES)
contra a chave pública de identidade do destinatário. O remetente gera um
par de chaves efémero por mensagem, faz DH com a chave pública do
destinatário, deriva uma chave via HKDF, e cifra a sua própria chave de
identidade pública com ChaCha20-Poly1305. Só quem tem a chave privada
correspondente ao destinatário consegue reproduzir o DH e abrir o envelope.

O servidor continua a saber `to` (necessário para rotear a mensagem para a
fila certa). Isto não é anonimato de rede completo (não esconde IP nem
timing), apenas remove a identidade do remetente do protocolo de
aplicação. Anonimato de rede mais forte (ex.: mixnet, Tor) fica fora do
escopo atual.

Testado a três níveis:
- `core/tests/sealed_sender_flow.rs`: destinatário certo abre o envelope;
  qualquer outra chave privada não consegue reconstruir a identidade
  correta; envelope adulterado falha a decifrar (deteção do AEAD).
- `server/tests/relay_flow.rs`: confirma que o campo guardado/entregue
  pela fila não é a string em bruto do remetente, e que só a chave privada
  do destinatário consegue abrir o envelope recebido através do servidor real.
- `cli/src/bin/messenger_demo.rs`: a demo de terminal mostra explicitamente
  "remetente ainda selado" no momento da entrega, e só depois de Bob abrir
  o envelope é que a identidade de Alice é confirmada.

**Pendente antes de produção:**

- **Metadados de timing/tamanho**: sealed sender esconde a identidade do
  remetente, mas não esconde quando uma mensagem foi enviada nem o seu
  tamanho aproximado: um adversário observando o servidor ainda pode
  correlacionar padrões de tráfego. Padding de tamanho fixo e jitter no
  envio são melhorias futuras (ver conversa de arquitetura original).
- **Autenticação de registo**: ver nota na secção 4; falta impedir que
  alguém publique um bundle a fingir ser outra identidade.

## 8. Qual fluxo estabelece a sessão? X3DH vs PQXDH vs Double Ratchet (v0.2)

Três peças, em camadas:

1. **X3DH** (`core/src/x3dh.rs`): acordo de chave clássico (X25519). Mantido
   no core, usado pela API legacy e pela CLI de demonstração. **Não** é usado
   pela API `QtClient`.
2. **PQXDH** (`core/src/pqxdh.rs`, feature `pq`): **é o mecanismo de
   estabelecimento de sessão da API `QtClient`/Android.** Igual ao X3DH mais
   um encapsulamento ML-KEM-768:
   ```
   DH1 = X25519(IK_A_priv, SPK_B)      DH2 = X25519(EK_A, IK_B)
   DH3 = X25519(EK_A,       SPK_B)     DH4 = X25519(EK_A, OPK_B)   (opcional)
   (ct, ss_pq) = ML-KEM-768.Encaps(PQPK_B)
   T  = SHA-256("QT-PQXDH-v2-transcript" ‖ IK_A ‖ IK_B ‖ SPK_B ‖ EK_A ‖ (OPK_B ou 32 zeros) ‖ PQPK_B ‖ ct)
   SK = HKDF-SHA256(ikm = 0xFF×32 ‖ DH1‖DH2‖DH3[‖DH4]‖ss_pq, salt = 0x00×32, info = "QT-PQXDH-v2" ‖ T, 32 bytes)
   ```
   Bob calcula o mesmo `SK` com as chaves privadas e `Decaps(ct)`. O iniciador
   só prossegue se a assinatura Ed25519 do bundle for válida e o bundle tiver
   menos de 90 dias (ver §9). **PQXDH v2, desde a app 0.9.3:** a derivação segue a
   especificação PQXDH do Signal e liga o segredo a todas as chaves públicas e ao
   ciphertext ML-KEM usados (transcrição `T`). O v1 (`ikm` sem o prefixo 0xFF, salt
   vazio, info `PQXDH_v1`, sem transcrição) só é usado para receber primeiras
   mensagens de apps antigas ou de sessões iniciadas antes da 0.9.3.
3. **Double Ratchet** (`core/src/ratchet.rs`): `SK` é a root key inicial
   (Alice: `init_as_initiator(SK, SPK_B)`; Bob: `init_as_responder(SK, SPK_B_keypair)`).
   Daí em diante cada mensagem usa uma chave de mensagem de uso único
   (ChaCha20-Poly1305, AAD = chave DH ‖ n).

Fluxo ponta a ponta da app:
```
Bob:   createIdentity → publishableBundle → relay.register
Alice: (QT Public ID de Bob) → relay.fetchBundle → startSession   # verifica + PQXDH + ratchet
Alice: encryptSealed → relay.send            # 1.as mensagens levam o cabeçalho PQXDH
Bob:   relay.fetch → decryptSealed → (sessão criada) → relay.ack
```
Propriedades PQ exatas: ver `threat-model.md` §3.1 (híbrido para
confidencialidade do segredo inicial; autenticação, cura e transporte são clássicos).

## 9. Bundle de chaves públicas (v4, desde a app 0.9.3)

Binário (1361 bytes):
`[4][IK 32][IK_sign 32][spk_id u32 BE][SPK 32][criado_em u64 BE][sig 64][pq_prekey_id u32 BE][ML-KEM-768 pub 1184]`,
com `sig = Ed25519(IK_sign, "QT-PQXDH-v4-bundle" ‖ IK ‖ spk_id ‖ SPK ‖ criado_em ‖ pq_prekey_id ‖ ML-KEM pub)`.
`criado_em` é a hora (segundos unix) em que a signed pre-key foi criada.

* **Rotação:** ao publicar (sempre que a app abre), se a signed pre-key tiver mais de
  7 dias, o telemóvel cria uma nova (`spk_id` seguinte) e uma prekey ML-KEM nova. As 5
  anteriores de cada ficam guardadas (cerca de 35 dias) para primeiras mensagens ainda
  a caminho; o cabeçalho PQXDH v2 diz qual foi usada (§10).
* **Validade:** quem inicia recusa um bundle com mais de 90 dias ou com data mais de
  um dia no futuro. Um relay não consegue servir uma signed pre-key velha como
  recente (a data está assinada).
* **One-time prekeys:** não estão no bundle. Uma vez por dia o telemóvel envia um
  lote de 100 no `RegisterPreKeyBundle` (§11); o relay entrega uma, e apaga-a, a cada
  `FetchPreKeyBundle`. As privadas ficam no telemóvel até serem usadas ou até 35 dias
  depois do lote. Não são assinadas (como no Signal): um relay que as troque só
  consegue que a sessão comece sem essa proteção extra.

O relay ainda aceita o **bundle v3** (1349 bytes, apps até à 0.9.2), descrito a seguir;
as apps 0.9.3 já não iniciam sessões com ele (o contacto tem de atualizar).

Binário v3 (1349 bytes):
`[3][IK 32][IK_sign 32][SPK 32][sig 64][pq_prekey_id u32 BE][ML-KEM-768 pub 1184]`.
`sig = Ed25519(IK_sign, "QT-PQXDH-v2-bundle" ‖ IK ‖ SPK ‖ ML-KEM pub)`. A
assinatura cobre a identidade X25519 (`IK`), por isso a chave Ed25519 **atesta**
a X25519 e nenhuma das duas pode ser trocada isoladamente.

* **Relay:** só aceita `RegisterPreKeyBundle` se `user_id` = utilizador
  autenticado, `IK_sign` do bundle = a chave Ed25519 autenticada na ligação e a
  assinatura validar. Ninguém escreve no slot de outro, nem regista um bundle
  que reclame a identidade de outro.
* **Cliente:** verifica `IK`/`IK_sign` iguais aos do QT Public ID, assinatura
  válida, chave ML-KEM canónica.
* **Safety number:** 60 dígitos (12×5) derivados de `IK ‖ IK_sign` de ambos
  (SHA-512 iterado 5200×, ordenados para serem simétricos). Mostrado na app
  para comparação fora de banda. Não inclui one-time prekeys.

**QT Public ID:** `"qt1:" + hex(IK ‖ IK_sign)` (64 bytes → 128 hex).
**contactId:** `hex(IK)`. **Caixa no relay (`user_id`):** `hex(IK_sign)`.

## 10. Envelope v3 (o que o relay transporta, desde a app 0.9.3)

```
Envelope v3   = [1: versão=3][1: tipo][se tipo=2: Cabeçalho v2][Mensagem de ratchet]
tipo          = 0 mensagem normal | 2 mensagem com cabeçalho PQXDH v2
Cabeçalho v2  = [32: EK_A pública][4: opk_id BE (0 = nenhuma)][4: pq_prekey_id BE][4: spk_id BE][1088: ct ML-KEM]
```
* **Enchimento:** antes de cifrar, o plaintext leva um byte `0x80` e zeros até ao
  primeiro destes tamanhos que caiba: 256, 1024, 4096 ou 10 240 bytes. Quem vê o
  tamanho dos envelopes (o relay) só distingue esses 4 tamanhos: um recibo, uma
  presença e uma mensagem curta ficam iguais. Quem recebe retira o enchimento
  depois de decifrar; um formato errado conta como envelope inválido.
* O resto (mensagem de ratchet, AD, deduplicação, envelope selado) é igual ao v2
  abaixo. A caixa selada continua com versão 2.
* As apps 0.9.3 ainda **recebem** o v2 (tipos 0 e 1, sem enchimento), e enviam-no só
  para a primeira mensagem de uma sessão iniciada antes da atualização.

### Envelope v2 (apps até à 0.9.2)

```
Envelope      = [1: versão=2][1: tipo][se tipo=1: Cabeçalho][Mensagem de ratchet]
tipo          = 0 mensagem normal | 1 mensagem com cabeçalho PQXDH
Cabeçalho     = [32: EK_A pública][4: opk_id BE (0 = nenhuma)][4: pq_prekey_id BE][1088: ct ML-KEM]
Mensagem      = [32: chave DH do ratchet][4: PN BE][4: n BE][N: nonce(12) ‖ AEAD ct ‖ tag(16)]
Selado        = [1: versão=2][2: len BE][caixa selada (identidade do remetente)][Envelope]
Caixa selada  = [32: efémera pública][nonce ‖ AEAD(IK_remetente, AAD = efémera ‖ SHA-256("QT-SEALED-BIND-v1" ‖ Envelope))]  (chave = HKDF(X25519(efémera, IK_destinatário)))
```
* O cabeçalho **não** contém a identidade do remetente (vai na caixa selada,
  ou é indicada pelo relay no modo não selado).
* Enquanto o iniciador não receber nada do contacto, **todas** as mensagens
  levam o cabeçalho (a 1.ª pode chegar fora de ordem ou perder-se).
* **Remetente autenticado pela sessão:** a identidade na caixa selada é só uma
  *pista* para escolher a sessão. O AAD de cada mensagem do ratchet inclui
  `"QT-AD-v1" ‖ IK_iniciador ‖ IK_respondedor ‖ chave DH ‖ PN ‖ n`; só quem
  tem as chaves da sessão (e as duas identidades certas) autentica. A caixa
  está ligada ao envelope (hash no AAD) e não pode ser reutilizada com outro.
* **Ratchet:** `PN` (tamanho da cadeia de envio anterior) permite decifrar
  mensagens atrasadas da cadeia anterior após um DH ratchet. Salto máximo por
  cadeia: 1000; limite global de chaves puladas guardadas: 2000 (as mais
  antigas são descartadas). `decrypt` trabalha numa cópia do estado e só a
  confirma se o AEAD autenticar.
* ID do envelope para deduplicação = `(chave DH ‖ n)`; registado **depois** de
  decifrar com sucesso (para um forjador não poder “envenenar” a lista).
* O destinatário só consome a one-time prekey **depois** de a 1.ª mensagem
  autenticar. Falhas nunca alteram o estado persistido.
* Limite de plaintext: 10 000 bytes.

## 11. Protocolo do relay (v0.2)

Transporte: WebSocket (`wss://` em produção) → Noise `XX_25519_ChaChaPoly_SHA256`
→ mensagens JSON (`serde`, enum externamente etiquetado) cifradas pelo Noise.
Um pedido ↔ uma resposta, sequenciais.

1. **Autenticação obrigatória (1.ª mensagem):**
   `Authenticate{signing_public, signature}` com
   `signature = Ed25519(IK_sign, "QT-RELAY-AUTH-v1" ‖ hash_do_handshake_Noise)`.
   O `user_id` passa a ser `hex(signing_public)`. Sem autenticação válida → erro
   e fecho. A assinatura liga-se à sessão (channel binding): não é reutilizável.
2. `RegisterPreKeyBundle{user_id, bundle_bytes, pow?, pow_light?, pow_max?, one_time_pre_keys?}`: só para o próprio
   `user_id`; ≤ 24 000 bytes. **Conta nova** (o relay ainda não tem bundle dela): exige `pow`,
   um `nonce` tal que `Argon2id(m = 8 MiB, t = 1, p = 1, "QT-POW-v1" ‖ signing_public ‖ nonce)`
   comece por 7 bits a zero (`core/src/pow.rs`; uns segundos num telemóvel, uma vez por conta).
   `pow_light` é a **prova leve** desse mesmo `nonce`: um número tal que
   `SHA-256("QTPOWL1" ‖ signing_public ‖ nonce BE ‖ pow_light BE)` comece por 20 bits a zero. O relay
   verifica-a primeiro e só depois calcula o Argon2id. Um pedido sem ela (apps até à 1.1.x)
   continua a ser aceite, com uma quota e uma vaga só suas, mais pequenas do que as das apps novas
   (tabela abaixo). Um relay antigo ignora o campo. `pow_max` diz quantos bits a app aceita fazer
   se o relay lhe pedir uma prova maior (secção 11.1).
   `one_time_pre_keys` (até 200, `[4 número BE][32 pública]` cada) substitui as guardadas. Sem
   elas, um bundle de outra instalação (signed pre-key diferente, com número igual ou menor) apaga
   as guardadas, que já ninguém consegue usar (desde 26/11/2026). A app manda um lote por dia e,
   desde a 1.1.0, também depois de mudar de relay (`relay_moved`).
   O bundle expira ao fim de 90 dias; as apps voltam a publicá-lo sempre que abrem
   (arranque, desbloqueio ou ID novo), por isso só expira para quem não abre a app há 90 dias.
   Desde a 1.3.0, a app guarda que a conta falta registar e só o esquece com o `Ack`: até lá volta a
   publicar sozinha. Se um pedido voltar com `NOT_REGISTERED`, pede primeiro o próprio bundle
   (`FetchPreKeyBundle`) e só o publica se o relay continuar sem ele; se a conta estiver noutro relay,
   não a publica por cima.
3. `FetchPreKeyBundle{user_id}`: só contas registadas. A resposta
   `PreKeyBundle{bundle_bytes, one_time_pre_key?}` leva uma one-time prekey do dono (já
   apagada do relay), se ainda houver (no máximo 20 por hora de cada conta; acima disso vai o
   bundle sem prekey). Limite: 60 pedidos seguidos e 60 por minuto por conta.
4. `SendMessage{to, sealed_from, ciphertext, silent, wake}`: `to` = 64 hex minúsculos;
   `ciphertext` 1…14 000 bytes; `sealed_from` ≤ 1024 (vazio no modo `QtClient`,
   que envia o blob selado inteiro em `ciphertext`); fila ≤ 1000 mensagens e 2 MB (menos nas
   contas com menos de 7 dias, ver os limites de uso).
   `silent` (opcional, `false` se faltar): entregue igual, mas sem campainha (secção 17).
   `wake` (opcional, desde a app 0.9.6): `"Call"` ou `"CallEnd"`, campainha marcada de uma
   chamada de voz (secção 17).
   Limite: 300 envelopes seguidos e 300 por minuto por conta (`Error{"demasiados pedidos…"}`;
   as apps deixam o envelope na outbox e voltam a tentar).
   **Só entre contas registadas** (desde 22/10/2026): quem envia e quem recebe têm de ter
   bundle no relay. Sem bundle de quem envia: `Error{"conta sem registo no relay"}`; sem
   bundle de `to` (ID que nunca existiu ou que não abre a app há 90 dias):
   `Error{"destinatario desconhecido"}`. Quem apagou a conta continua a dar
   `Error{"o destinatario apagou a conta"}`. Nos três casos nada fica guardado e as apps
   deixam o envelope na outbox. Também `RegisterPushToken` (com token) e `BlobCreate`
   exigem bundle de quem pede.
5. `FetchMessages{user_id}`: só a própria fila; **não apaga**; devolve uma
   página (≈ 40 kB de JSON) de `{id, sealed_from, ciphertext}`.
   `WaitMessages{user_id, timeout_secs}`: igual a `FetchMessages`, mas, com a
   fila vazia, a resposta fica pendente até chegar uma mensagem para este
   utilizador ou até `timeout_secs` (no máximo 25 s); depois devolve `Messages`
   (vazia se o tempo acabou). É a **entrega imediata**: as apps usam uma ligação
   só para isto (fica ocupada durante a espera) e voltam logo a pedir. Um relay
   anterior a este pedido responde `Error{"mensagem invalida"}`; as apps passam
   então a `FetchMessages` de 3 em 3 s.
   **Entrega direta** (relay, desde 25/12/2026; as apps não mudam): com mais de 100 mensagens por segundo,
   um destinatário ligado e com a fila vazia recebe a mensagem da memória do relay. O `Ack` a quem enviou
   só sai com o `AckMessages` do destinatário ou, passados 400 ms (`RELAY_DIRECT_MS`), com a mensagem
   gravada na fila. Um `AckMessages` atrasado com o primeiro `id` ainda a tira da fila. Os envios seguidos
   da mesma ligação (menos de 1 s) e os que levam `wake` gravam-se logo.
6. `AckMessages{user_id, ids}`: só a própria fila; ≤ 200 ids; apaga as confirmadas.
   `DeleteAccount{user_id}`: só a própria conta. Apaga o bundle, a fila e a contagem
   diária de anexos (os anexos não estão ligados a quem os enviou e apagam-se em 24 h).
   Durante 30 dias o relay lembra-se só de que este `user_id` foi apagado: um
   `SendMessage` para ele recebe `Error{"o destinatario apagou a conta"}`. Publicar
   um bundle de novo desfaz isto. Relays antigos respondem `Error{"mensagem invalida"}`.
   Desde 24/12/2026 leva também `at_ms` e `sig`: a assinatura Ed25519 da própria conta sobre
   `SEALER-ACCOUNT-REMOVAL-v1` ‖ `[1 tipo][32 conta][8 at_ms BE]` (tipo 1 = conta, 2 = só a cópia de
   recuperação; `core/src/removal.rs`). Com ela, o pedido vale também no relay onde a conta esteja
   registada (secção 25.1). Sem ela (apps até à 1.1.x), ou com a hora do telemóvel errada em mais de
   10 minutos, vale como antes.

7. **Anexos** (ver secção 14), com o ficheiro JÁ cifrado pelo cliente:
   `BlobCreate{size}` (≤ 27 MiB) → `BlobCreated{blob_id, token}`;
   `BlobPut{blob_id, token, offset, data}` (blocos de 40 KiB em base64, por ordem;
   repetir um bloco já recebido é aceite) → `BlobStatus{size, received, complete}`;
   `BlobInfo{blob_id}` → `BlobStatus` (para retomar); `BlobGet{blob_id, offset}` →
   `BlobData{offset, size, data}` (só ficheiros completos); `BlobDelete{blob_id}` → `Ack`.
   Ficheiro inexistente ou expirado → `BlobNotFound`.
8. **Fichas do vídeo pelo relay** (0006 a 0.9.52, secção 24): só para as apps antigas,
   `IssueFichas{..}` → `Error{"fichas desligadas neste relay"}`.

Respostas: `Ack`, `PreKeyBundle`, `PreKeyBundleNotFound`, `Messages`, `Error{reason}`
(`reason` genérico, nunca detalhes internos), e as dos anexos acima.
O cliente pode enviar vários pedidos seguidos antes de ler as respostas: o relay
responde pela mesma ordem (as apps usam isto para os blocos dos anexos).
Timeouts do servidor (omissão): handshake 5 s, autenticação 5 s, inatividade 300 s.
Limites (omissão): no máximo 2 000 ligações por autenticar no relay inteiro (as seguintes são
fechadas logo) e 8 ligações autenticadas por conta: uma 9.ª fecha a mais antiga dessa conta.
À frente do relay, o HAProxy limita cada IP a 100 ligações abertas e 100 novas a cada 10 s.

Limites de uso (`server/src/limits.rs`, omissão; só contagens em memória, sem IPs nem destinatários):

| Limite | Valor |
|---|---|
| Ligações autenticadas sem conta neste relay | 2 000, 30 s de inatividade, 120 s no máximo, 200 pedidos; são as primeiras a fechar com o relay cheio |
| Pedidos sem conta | registo, fila, confirmações, token vazio, estado do acesso, `BackupGet`, `BackupDelete`, `DeleteAccount`; os outros respondem `NOT_REGISTERED` |
| Registo | 20 seguidos e 10 por minuto por conta; a prova leve é vista primeiro; o Argon2id corre fora das threads do relay, 2 de cada vez (as outras esperam a vez até 2 s), até 10/s; 3 provas erradas fecham a ligação |
| Registo sem prova leve (apps antigas) | quota à parte: 150 provas por minuto (rajada de 30), uma de cada vez; não gasta a das apps novas |
| Contas novas | 30 por minuto por relay (rajada de 300), resposta `NO_NEW_ACCOUNTS`: a app passa ao relay seguinte |
| Contas novas com prova maior (secção 11.1) | à parte das outras: 10 por minuto por relay (rajada de 60) e 600 provas por minuto (rajada de 120), uma de cada vez |
| Primeiras 24 h da conta | 60 envelopes por minuto, 5 MB/dia em filas, 400 KB/dia de cópias, 200 MB/dia de saída, 20 one-time prekeys, bundle com 7 dias (90 quando a app volta depois das 24 h ou confirma mensagens) |
| Por conta, por dia | 20 MB em filas, 3 MB de cópias, 2 GB de saída (acabando, ficam só as mensagens) |
| Saída | 2 MB/s por ligação; páginas de mensagens acima de 240 por minuto demoram mais 1 s |
| Filas | 1000 mensagens e 2 MB por conta; a parte final (200 mensagens, 20 % dos bytes) fica para contas com mais de 7 dias; conta que nunca confirmou nada: 7 dias em vez de 30 |
| Filas de contas com menos de 7 dias | com todas as filas juntas acima de 25 % do total, cada uma aceita até 200 KB (160 KB de quem envia com menos de 7 dias, também do outro relay); o que já lá está fica. Abaixo dos 25 %, ou sem limite total, como as outras |
| Cópias | uma por acabar por conta: a seguinte apaga a anterior |
| Anexos sem acesso alargado, ou nas primeiras 24 h da conta | 20 MB/dia, 60 por hora, 25 % do espaço |
| Anexos entre as 24 h e os 7 dias da conta | 20 MB/dia, 60 por hora; com os das primeiras 24 h, até 75 % do espaço |
| Anexos das outras contas | `RELAY_BLOB_USER_DAILY_MB` por dia, 300 por hora, todo o espaço |
| Anexos | envio parado 15 min, ou por acabar 2 h depois de criado, perde o lugar; cada um serve até 15 vezes o seu tamanho |
| Notificações | 1 a cada 10 s; depois de 500 num dia, 1 por minuto; `RegisterPushToken` com token: 20 seguidos e 10 por minuto por conta |
| Redis acima de 80 % da memória | contas novas fechadas; contas com menos de 24 h não escrevem |
| Filas de todas as contas juntas | 1 GB (`RELAY_QUEUE_MAX_TOTAL_MB`); acima disso a resposta é a de fila cheia |
| Espaço livre no disco | abaixo de 2 GB (`RELAY_DB_MIN_FREE_MB`) contas novas fechadas; quem já tem conta continua |

Com o bloqueio de acesso desligado, os limites dos anexos dependem só da idade da conta.
Qualquer frame Noise inválido/repetido/fora de ordem encerra a sessão.
Entrega *at-least-once*: o cliente tem de deduplicar (o `QtClient` faz-o).

### 11.1 Contas novas com uma prova maior (desde 29/12/2026)

Com a quota normal de contas novas cheia, o relay ainda aceita algumas, por uma segunda faixa com quotas
próprias (`server/src/faixa.rs`), a quem fizer uma prova de trabalho maior. A mesma prova de sempre, com
mais bits a zero.

1. A app regista-se como até aqui e junta `pow_max`: os bits que aceita fazer.
2. Há lugar: `Ack`, sem mais trabalho. A quota normal está cheia: `Error{"prova de trabalho maior: <bits>"}`.
   A resposta é `NO_NEW_ACCOUNTS` se `pow_max` não chegar aos bits pedidos, se faltar (apps até à
   1.2.0) ou se o relay não puder ter mais contas nenhumas (fechado pelo operador, pouco disco ou
   Redis quase cheio). Um relay antigo ignora `pow_max` e responde sempre `NO_NEW_ACCOUNTS`.
3. A app procura outro `nonce` com esses bits, uma `pow_light` para ele com **24 bits** a zero em vez de 20,
   e repete o pedido, outra vez com `pow_max`.

Pedem-se 9 bits com a faixa folgada e mais um por cada quarto dela já gasto, até 12; descem sozinhos.
Uma prova com os bits pedidos nos últimos 10 minutos serve, mesmo que agora se peçam mais. Uma prova com
bits a menos recebe outra vez o pedido; uma errada, `POW_REQUIRED`. O relay só guarda contagens da faixa
inteira, em memória.

Tempo para fazer cada prova, em `--release`, num só núcleo de um servidor (Xeon a 2,6 GHz, 4,6 ms por
tentativa). Falta medir num telemóvel:

| Bits | Média | 95 % das vezes, até |
|---|---|---|
| 7 (a normal) | 0,6 s | 1,8 s |
| 9 | 2,3 s | 7 s |
| 10 | 4,7 s | 14 s |
| 11 | 9,4 s | 28 s |
| 12 | 19 s | 56 s |

A `pow_light` de 24 bits junta 1 a 2 s. O relay gasta o mesmo a verificar qualquer uma: uma tentativa.

**Como a app usa isto** (Android e iPhone, desde a 1.3.0; `ffi/src/registration.rs`):

* Mandar `pow_max` só enquanto a conta falta registar (criar ou recuperar); a renovação vai sem ele. Pôr 14 e não 12, para o relay poder vir a pedir mais sem uma
  versão nova da app, e confirmar o valor com medidas num telemóvel lento. Se o relay responder
  `NO_NEW_ACCOUNTS`, passar ao seguinte da lista, como hoje.
* Com mais do que um relay na lista, perguntar primeiro a todos com a prova normal. Só quando nenhum
  tiver lugar é que vale a pena fazer a prova maior, no que pedir menos bits
  (`relay_next_to_register`).
* Fazer a prova em segundo plano, com todos os núcleos menos um, e dizer à pessoa que há muita gente a
  criar conta e que pode demorar. Deixar cancelar.
* Guardar o `nonce` e a `pow_light` assim que existirem e, se a ligação cair, repetir o pedido com eles.
  A prova não está ligada ao relay: serve em qualquer um, também nos antigos, e continua a servir
  para renovar o registo.
* Se o pedido voltar com mais bits (passaram os 10 minutos), continuar a procurar a partir do `nonce`
  onde ia, e não do princípio.

### 11.2 O que fica no disco com data

Desde 29/12/2026, o que o relay guarda por conta em `contas.db` diz só o dia (UTC). A hora do último registo
e os prazos do bundle, das one-time prekeys, do token das notificações, da cópia de recuperação e das marcas da
federação são sempre o fim de um dia, e por isso podem durar até um dia a mais do que o indicado neste
documento. O mesmo vale para a data dos ficheiros das cópias. O que uma versão anterior tenha gravado
com horas é acertado quando o relay arranca. O esquema da base não muda.

Para o pedido de apagar vindo de outro relay (25.1), que compara a hora assinada com a do último registo,
a hora exata fica em memória 48 h. Sem ela (o relay reiniciou), vale a hora da última escrita na base antes
de parar, com 2 minutos de folga. Se nem assim se souber qual foi primeiro, a conta fica, e a
pessoa volta a pedir.

Continuam com hora: a criação da conta (30 dias, para os limites das contas novas), a última alteração da
cópia (`copia_em`, que ordena as mudanças entre relays e só muda quando a cópia muda ou é reenviada), a
prova do pedido de apagar e a marca de conta apagada.

## 12. Mensagem dentro do ratchet (payload v1) e estados

O plaintext cifrado pelo Double Ratchet tem agora um formato próprio (o relay nunca o vê):

```
[1 versão=0x01][1 tipo][16 msg_id][8 sent_at ms, BE]
tipo 1 = texto:  [texto UTF-8, máx. 9000 bytes]
tipo 2 = recibo: [1 estado: 2=entregue, 3=vista][2 n BE][n × 16 msg_id], n ≤ 400
         (com n = 0: so confirma a sessao, sem mudar nada; ver "Sessao aberta por um grupo")
tipo 3 = anexo:  [1 versão=1][32 chave][16 blob_id][8 tamanho BE][8 tamanho cifrado BE]
                 [4 largura BE][4 altura BE][1 n][n bytes do tipo MIME]
                 ficheiro: [1 versão=2] e o mesmo, mais [1 k][k bytes do nome, UTF-8]
tipo 4 = convite: [Public ID de quem escreve, UTF-8]
tipo 5 = reação: [16 msg_id da mensagem][emoji UTF-8, máx. 32 bytes; vazio = retirar]
tipo 6 = mensagem de grupo: [16 group_id][payload v1 completo: tipo 1, 3 ou 5]
         (no lugar do msg_id e da hora de fora vai a marca da lista de membros, ver secção 15)
tipo 7 = info do grupo:     [16 group_id][JSON: versão, nome, membros, administradores e origem]
         ou o pedido dela:  [16 group_id][{"ask":1}]
tipo 8 = saída do grupo:    [16 group_id]
tipo 9 = presença: [1 estado: 1 = online, 0 = offline]  (msg_id sempre o mesmo)
tipo 10 = sessão terminada: [vazio] ou [32 chave efémera da sessão recusada] (desde a 1.0.2)
tipo 11 = chamada de voz (ver secção 18)
tipo 12 = foto de perfil: [1 op: 1 = foto, 0 = sem foto][foto WebP ou JPEG, máx. 9 973 bytes]
          (msg_id sempre o mesmo)
```

**Mensagens de voz** são anexos (tipo 3) com o MIME `audio/mp4` (AAC), até 10 s e 1 MiB;
a "largura" leva a duração em ms e a "altura" é 0.

**Ficheiros** (desde a app 0.9.0) são anexos (tipo 3) na versão 2 do corpo: qualquer MIME
`tipo/subtipo` em minúsculas (até 100 bytes, sem parâmetros) e o nome do ficheiro (1 a 200
bytes UTF-8, sem `/`, `\` nem caracteres de controlo, nem `.` ou `..`); largura e altura 0.
Imagens e voz continuam na versão 1, que as versões antigas conhecem. Uma versão antiga
recebe um ficheiro como "atualiza a app".

**Convite** (tipo 4): vai uma vez, antes da primeira mensagem a quem ainda não nos escreveu.
O destinatário só aceita o Public ID se a chave de identidade dele for a da sessão que o
trouxe. Com ele, a app mostra "Aceitar / Recusar / Bloquear" sem pedir o ID à mão.

Um plaintext fora deste formato (clientes antigos) é tratado como texto simples, com `msg_id` derivado do envelope.

**Estados** de uma mensagem enviada: *por enviar* (na outbox) → *enviada* (o relay deu `Ack`) → *entregue* (recibo cifrado do destinatário) → *vista* (recibo cifrado, opcional). Os estados só sobem e um recibo só afeta mensagens enviadas ao próprio remetente do recibo.

**Atomicidade** (`ffi/src/history.rs`): enviar = avançar o ratchet + guardar a mensagem + pôr o envelope na outbox, numa transação; receber = avançar o ratchet + marcar o envelope como visto + guardar a mensagem/aplicar o recibo + agendar o recibo "entregue", numa transação. A outbox só é limpa quando o relay confirma. Testes: `ffi/tests/history_flow.rs`.

**Ordem da outbox (desde a 1.0.4):** os sinais de chamada (os que têm prazo) saem primeiro e o resto pela ordem em que foi criado. Quando o relay responde `demasiados pedidos, tenta daqui a pouco` (limite por conta), a app para e continua no ciclo seguinte, pela mesma ordem.

**Reenvio com uma sessão nova.** Quando um contacto muda de sessão, as mensagens ainda sem recibo "entregue" voltam a ser cifradas e enviadas. As que ainda não tinham saído seguem sempre. Das que o relay já tinha confirmado, seguem no máximo 200 por hora e por contacto; as restantes ficam marcadas e saem nas horas seguintes, sem se perder nenhuma (`requeue_after_session_reset` e `resend_waiting`, `ffi/src/history.rs`).

**Sessão aberta por um grupo (desde a 1.0.4):** quem recebe uma sessão nova numa mensagem de grupo (tipos 6, 7 e 8) responde logo com um recibo vazio (tipo 2 com n = 0). Sem isto, a sessão de quem a abriu ficava por confirmar (os grupos não têm recibos) e, depois de uma recuperação de conta, ganhava o desempate das sessões cruzadas com chaves que já não existem. As apps antigas ignoram o recibo vazio. O administrador de um grupo volta a enviar a info (tipo 7) a um membro com uma sessão nova (ex.: recuperou a conta: os grupos não vão na cópia). Testes: `server/tests/app_e2e.rs`.

## 13. Sessoes cruzadas, reinicio de sessao e eliminacao

**Sessoes cruzadas.** Se A e B iniciam uma sessao PQXDH um com o outro ao mesmo
tempo, cada um recebe uma mensagem com cabecalho PQXDH (tipo 1) que a sua
sessao nao decifra. Desempate deterministico, igual nos dois lados: fica a
sessao iniciada por quem tem a chave de identidade X25519 *menor* (comparacao
byte a byte). Quem perde adota a sessao do outro e volta a cifrar, com a sessao
nova, as mensagens que ainda nao tinham recibo "entregue" (mesmo `msg_id`, por
isso o destinatario nunca as mostra em duplicado). Os envelopes de grupos que
ainda estavam na outbox tambem sao cifrados de novo. Quem ganha le a mensagem
do outro na mesma (o AEAD da sessao dele autentica-a), mas fica com a sua
sessao; o outro adota-a quando receber a primeira mensagem dela. Isto acontece
sobretudo nos grupos: dois membros que nao se conheciam abrem sessao um com o
outro ao mesmo tempo.

**Reinicio de sessao.** Com uma sessao estabelecida, uma mensagem tipo 1 que a
sessao atual nao decifra, mas que abre uma sessao nova valida a partir do seu
cabecalho, substitui a sessao (o contacto apagou-a e voltou a escrever). So o
dono da chave privada de identidade do contacto consegue produzir isto (o
PQXDH usa-a e o AEAD autentica as duas identidades).

**Cada cabecalho so abre uma sessao.** De cada sessao aberta por um contacto, ou
substituida, fica um resumo `SHA-256("QT-OLD-INIT-v1" || contact_id || chave
efemera)[..16]` com os numeros das minhas chaves que ela usou (signed pre-key e
prekey ML-KEM). Um cabecalho com um resumo guardado e recusado. O resumo fica
tambem depois de apagar o contacto e so sai quando essas chaves saem do
telemovel, altura em que o cabecalho ja nao abre nada. Nas sessoes cruzadas, o
cabecalho do outro continua a servir para ler as mensagens dele ate o
cruzamento acabar. Uma base ate a 1.1.x passa a ter o resumo da sessao atual na
primeira abertura. Codigo e testes: `ffi/src/old_sessions.rs`.

**Segunda metade do ID.** Um Public ID tem a chave de identidade (X25519), que a
sessao prova, e a chave de assinatura (Ed25519), que da o endereco no relay e
identifica a conta numa denuncia. Quando o ID chega escrito por outra pessoa
(convite, lista de um grupo ou de uma chamada), a segunda metade so se usa
depois de confirmada com o bundle assinado desse ID. `start_session` confirma
sozinho. Para os outros, a app pergunta quem falta (`public_ids_to_confirm`),
pede o bundle e chama `confirm_public_id`; sem isso, `relay_request_send_item`
e `relay_request_report` devolvem `public_id_unconfirmed` e o envelope fica na
outbox. Os contactos com sessao numa base ate a 1.1.x continuam a receber como
antes, mesmo antes de confirmados. Codigo e testes: `ffi/src/peer_ids.rs`.

**Eliminacao.** *Eliminar conversa* apaga mensagens e outbox do contacto (a
sessao mantem-se). *Apagar contacto* apaga tambem a sessao, os metadados e os
registos anti-repeticao, que sao trocados por `SHA-256("QT-SEEN-TOMBSTONE-v1"
|| len || contact_id || envelope_id)`: um envelope antigo reentregue pelo relay
continua a ser reconhecido, sem o contacto ficar em claro. Tudo com
`secure_delete` (paginas apagadas sobrescritas).

**Sessao terminada (tipo 10, desde a app 0.9.0 de 18/10/2026).** Sem aviso, quem foi
apagado continuava a cifrar com a sessao antiga: a app de quem apagou nao tinha chaves
(`UnknownSession`), confirmava e descartava, e as mensagens perdiam-se em silencio.
Agora, antes de apagar as chaves (`delete_contact_notify`, tambem ao recusar um
convite), a app cifra um tipo 10 com a sessao que vai apagar e deixa-o na outbox com o
endereco do contacto no relay (ele ja nao esta nos contactos). Bloqueado: nao avisa.
Quem recebe (autenticado pelo AEAD da sessao) apaga a sessao dele, fica com o contacto
e o historico, e retem a outbox desse contacto (`restart:`). A app abre logo uma
sessao nova (`sessions_to_restart` + `start_session`): o que estava por entregar
(mensagens sem recibo "entregue" e envelopes de grupo) volta a ser cifrado com a sessao
nova, seguido do convite (tipo 4). Do lado de quem apagou, chega como convite. Se a
sessao nova vier do outro lado primeiro, o reenvio acontece ao recebe-la. Uma versao
antiga mostra o tipo 10 como "atualiza a app". Testes: `ffi/tests/session_reset.rs`.

**Sessao recusada (tipo 10 com 32 bytes, desde a 1.0.2).** Depois de recuperar a conta, um
contacto pode abrir uma sessao com o bundle do telemovel antigo: quem recebe ja nao tem essas
chaves e nunca a consegue abrir. Ao receber um cabecalho PQXDH que nao abre (sem sessao ou
com o `establish_responder` a falhar), a app de um contacto conhecido e nao bloqueado ve quem
ganha o desempate das sessoes cruzadas. Se for ela (a sua chave de identidade e a menor), basta
ter uma sessao, que o outro adota ao recebe-la. Se for ele, guarda a chave efemera desse
cabecalho (`reject:`) e envia um tipo 10 com esses 32 bytes, cifrado com a sessao que tem (ou
com a proxima que abrir). No maximo um aviso por chave efemera e um a cada
10 s por contacto (`reject_sent:`), porque a pista de quem enviou nao e autenticada. Quem recebe
so apaga a sessao que iniciou se o cabecalho por confirmar (`pending:`) comecar por essa chave;
se nao, ignora. Nas sessoes cruzadas, uma mensagem dele que e este aviso para a minha sessao
por confirmar faz-me adotar a dele, seja qual for o desempate. Uma versao antiga trata-o como o
tipo 10 vazio (apaga a sessao e abre uma nova). Testes: `ffi/tests/recovery_both.rs`.

**Tipos desconhecidos.** Um payload v1 com tipo que a versao nao conhece e
guardado como aviso ("atualiza a app"), nunca como texto.

## 14. Anexos: imagens, GIFs, voz e ficheiros (ate 25 MiB)

Implementado em `ffi/src/attachments.rs` (cliente) e `server/src/blobs.rs` (relay).
Testes: `server/tests/attachments_e2e.rs` e `server/tests/relay_blobs.rs`.

**Cifra do ficheiro.** Cada anexo tem uma chave nova de 32 bytes (CSPRNG). O
conteudo e arredondado para cima com Padme (no maximo ~12% a mais, preenchido
com zeros) e cifrado em blocos de 40 944 bytes com ChaCha20-Poly1305, AAD
`QT-ATT-v1` e nonce = `[8 numero do bloco BE][3 zeros][1 ultimo bloco? 1 : 0]`.
Cada bloco cifrado tem 40 KiB, o tamanho de um `BlobPut`. Trocar, repetir,
reordenar ou cortar blocos faz a verificacao falhar; o recetor so marca o
anexo como pronto depois de verificar o ficheiro inteiro. Tipos aceites:
`image/jpeg`, `image/png`, `image/gif`, `image/webp`, `audio/mp4` (voz) e, nos
ficheiros (versao 2, com nome), qualquer tipo bem formado.

**Envio.** O cliente guarda o ficheiro cifrado, reserva espaco no relay, envia
os blocos e so depois manda, pelo Double Ratchet (com Sealed Sender), a
mensagem tipo 3 com a chave, o `blob_id`, os tamanhos e o tipo. O `token` de
escrita nunca sai do telemovel de quem envia.

**Rececao.** So se descarregam sozinhos os anexos de contactos aceites e nao
bloqueados e dos meus grupos ativos (`attachments_pending_download`). Os de quem
ainda nao foi aceite ficam a espera e entram na lista depois de Aceitar.
A mensagem tipo 3 entra no historico como "a descarregar"; o
cliente descarrega os blocos, verifica tudo e pede ao relay `BlobDelete` (so nas
conversas a dois; nos grupos o relay apaga-o ao fim de 24 h, ver secao 15).

**No relay.** Bytes opacos num ficheiro por anexo (`anexos/<blob_id>`, 0600),
registo no Redis (`size`, hash do token, completo/incompleto) e limpeza do disco de 10 em 10
minutos. Um ficheiro completo fica 24 h. Um envio por acabar perde o lugar ao fim de 15 minutos
parado ou 2 h depois de criado (desde 29/12/2026; os que estavam a meio contam a partir da
atualizacao do relay); a app recebe `BlobNotFound` e recomeca. O espaco de um envio por acabar conta
logo por inteiro. Nao fica registado quem criou cada
ficheiro. Limites: 27 MiB por ficheiro, espaco total configuravel, espaco minimo livre
no disco (1 GiB por omissao), anexos novos por conta e por hora, e bytes enviados por conta e por dia (contagem
so em memoria, que recomeca quando o relay reinicia).

**No telemovel.** Os ficheiros ficam cifrados em `<base de dados>.anexos/`, com
nomes derivados de `SHA-256("QT-ATT-FILE" || conversa || msg_id)`; a chave fica
no SQLCipher. A imagem em claro so existe em memoria, para o ecra. Um ficheiro so
e decifrado a pedido: para outra app o ler da memoria (Android: `SealerFileProvider`,
sem copia em disco) ou para o guardar onde o utilizador escolher. Eliminar a
conversa, o contacto, o grupo ou todos os dados apaga os ficheiros.

## 15. Grupos (até 10 pessoas, 3 administradores)

**Envio a cada membro.** Cada mensagem de grupo é cifrada uma vez para cada membro, pelas
sessões 1 a 1 (PQXDH + Double Ratchet + Sealed Sender). O relay não muda e não sabe que
existe um grupo: vê envelopes 1 a 1 como os outros (no máximo 9 por mensagem).

**Info do grupo** (tipo 7): `{"v": versão, "name": nome, "named_at": quando o nome mudou (ms,
opcional), "members": [{"pid": Public ID, "admin": bool}], "origin": {"by": chave de identidade de
quem criou, "nonce": 16 bytes} (opcional)}`. Válida com 1 a 10 membros, 1 a 3 administradores, sem repetidos e nome
até 100 bytes. Um grupo desconhecido só é aceite se a info vier de um administrador que ela
própria nomeia e se eu estiver nos membros. Se esse administrador não estiver nos meus contactos, o
grupo fica à espera: quem me adicionou aparece como um convite normal, com o nome do grupo na
conversa. Com Aceitar, o grupo entra; com Recusar, sai tudo. Num grupo conhecido, a info tem de vir de quem
já era administrador e com versão maior (uma versão sem ele próprio é um administrador a
sair). Quem é removido recebe a versão nova e fica com o grupo inativo. Desde a 0.9.74, o nome só
muda de 24 em 24 horas (a primeira mudança é logo): `group_update` recusa e `rename_wait_ms` diz
quanto falta. Mudar os membros não tem prazo.

**Versões.** Uma info que suba mais de 1000 versões de uma vez é recusada, e um grupo que ainda não
conheço não pode começar acima da 10 000. Se dois administradores mudarem o grupo ao mesmo tempo,
ficam duas listas com a mesma versão: vale a de menor resumo, igual em todos os telemóveis. Se só o
nome for diferente, o resumo é o mesmo, e desde a 1.3.0 o nome também se escolhe da mesma maneira em todos.

**Quem criou o grupo.** Num grupo novo, o `group_id` é
`SHA-256("QT-GROUP-ID-v2" ‖ chave de identidade de quem criou ‖ nonce)[..16]`, e a info leva essa
origem (`origin`). Uma origem que não dá o `group_id` é recusada. Os grupos criados antes não têm
origem e continuam a funcionar como sempre; as apps até à 1.1.x ignoram o campo.

**Lista de membros sempre atual.** Cada mensagem de grupo diz com que lista foi enviada. Vai no
cabeçalho de fora do tipo 6, nos 24 bytes que ali não serviam para nada (o id e a hora da mensagem
vão no payload de dentro): `[4 versão BE][12 resumo]["QTGLIST1"]`, com
`resumo = SHA-256("QT-GROUP-LIST-v1" ‖ grupo ‖ versão ‖ lista)[..12]`. Quem vê uma versão mais recente do que a sua
pede a lista aos administradores (tipo 7 com `{"ask":1}`); um administrador que vê uma mais antiga
manda a atual. No máximo um pedido e uma resposta por minuto. Uma mensagem de alguém que ainda não está na
minha lista, com uma versão mais recente, espera pela lista. As apps até à 1.1.x não leem nem mandam
a marca, e ignoram o pedido.

**Voltar a um grupo de onde saí.** Quem saiu só volta se aceitar: o convite fica em `group_invites`
até `group_accept` ou `group_decline`. O mesmo se o grupo que tenho com um id não for o de quem o
criou (`replaces_current`). Desde a 1.3.0, o convite diz também se quem convida era administrador na
lista que eu tinha (`from_was_admin`; vazio se não se souber). Quem foi removido por um administrador, e não saiu, volta como antes.

**Mensagens** (tipo 6) só são aceites de membros. Uma que chegue antes da info (envelopes
de pessoas diferentes não chegam por ordem) fica guardada até a info chegar (no máximo 300, e 5 por
remetente). Desde a 1.3.0, as de quem não é contacto nem membro de um grupo meu ativo ocupam no máximo
100 desses lugares, e cada uma espera 7 dias, ou 30 se houver um convite desse grupo por responder.
Vão texto, reações e, desde a app 0.9.0, anexos (fotos, GIFs, voz e ficheiros); outros tipos
aparecem como "atualiza a app". Se dois membros usarem o mesmo id de mensagem, ficam as duas: a que
chega depois é guardada com um id derivado de quem a escreveu
(`SHA-256("QT-GROUP-MSG-ID-v1" ‖ autor ‖ id)[..16]`), e as reações seguem a mesma regra.

**Anexos no grupo.** O ficheiro cifrado vai uma só vez para o relay; a mensagem tipo 3 (com a
chave e o `blob_id`) vai dentro do tipo 6 a cada membro (`group_attachment_uploaded`). Quem
recebe descarrega e verifica como numa conversa a dois, mas não pede `BlobDelete`: os outros
membros ainda o podem estar a descarregar. O relay apaga-o ao fim de 24 horas.

**Sair** (tipo 8): os administradores que o recebem publicam logo uma versão sem essa
pessoa. Um administrador que sai publica ele a versão nova; se era o único, passa a sê-lo o
primeiro membro que fica.

**Estados:** sem recibos de entregue e vista nos grupos. A mensagem fica "enviada" quando o
relay confirmou os envelopes de todos os membros. Na base local, a conversa do grupo tem o
id `g:` + group_id e cada mensagem recebida guarda quem a escreveu. Testes: `ffi/tests/groups.rs`.

## 16. Presença (online / offline)

Só para contactos e cifrada (tipo 9, dentro do Double Ratchet): o relay vê um envelope 1 a 1
como os outros. Nada é guardado em disco; o estado fica em memória (`ffi/src/presence.rs`).

* A app diz ao núcleo quem são os contactos (`presence_configure`). Só desses se aceita a
  presença, e só a esses se envia. Com o interruptor desligado, não se envia nem se mostra; ao
  desligar, quem me via online recebe "offline".
* App aberta: "online" a todos os contactos com sessão (não repete antes de 1 min). App
  fechada: "offline" a quem recebeu o meu "online" há menos de 5 min. Com a app aberta, de 4
  em 4 min, um batimento a quem está online.
* Um "online" vale 5 min a contar do envio (`sent_at`, limitado à hora local). Um "online"
  que ficou na fila do relay mais do que isso não conta.
* Ao receber "online" de um contacto, com a app aberta, respondo com o meu (se não lho mandei
  há menos de 30 s): quem acabou de abrir a app fica logo a saber quem está online.
* O `msg_id` é sempre o mesmo: uma versão antiga da app mostra o aviso "atualiza a app" uma só
  vez por contacto. Testes: `ffi/tests/presence.rs`.

## 17. Notificações com a app fechada (FCM no Android, APNs no iPhone)

Implementado em `server/src/push.rs` (relay) e `android/.../Push.kt` (app). Testes:
`server/tests/relay_push.rs` e `server/tests/relay_push_send.rs` (servidor falso no lugar da Google).

**Registo.** A app, sempre que se liga, envia `RegisterPushToken { user_id, token }` com o token
do Firebase Cloud Messaging deste telemóvel (só letras, dígitos e `-_:.`, até 4096). Só o próprio
`user_id` autenticado; `token` vazio apaga (interruptor "Notificações" desligado). Fica em
`contas.db` durante 90 dias (como o bundle) e é apagado também com `DeleteAccount`. Igual ao que já lá
está, não se volta a gravar. Acima do limite por conta (secção 11) a resposta é "demasiados pedidos";
apagar nunca se recusa.
Desde a 0.9.23 um token só acorda uma conta, a que o registou por último. Se o mesmo token chegar de outra conta (ex.: "Esqueci-me do código"
apaga a conta só no telemóvel e cria outra), a conta anterior deixa de o ter, se ainda for o dela.

**Campainha.** Depois de pôr uma mensagem na fila, se ninguém desse destinatário estiver em
`WaitMessages` (app fechada ou em segundo plano há mais de 30 s) e não tiver havido campainha nos
últimos 10 s, o relay envia à Google (FCM HTTP v1, conta de serviço OAuth) uma mensagem só com o
token, `priority: HIGH`, `ttl: 3600s`, `collapse_key: qt` e o campo fixo `{"qt": "1"}`. Não leva o
remetente, o conteúdo, o tamanho nem o `user_id`. Um token que a Google diga já não existir é
apagado. Sem `QT_FCM_CREDENTIALS` no relay, as notificações ficam desligadas.

**Só para mensagens.** Recibos, reações, convites, presença e envelopes de grupo que não são
mensagens (info, saída, reações) vão com `SendMessage{…, silent: true}` (`OutboxItem.silent`,
`relay_request_send_item`): o relay entrega-os, mas não toca. Antes tocava para tudo, por isso
alguém abrir a app (presença a todos os contactos) ou ler uma mensagem acordava os outros com
"Tens mensagens novas". O relay fica a saber que um envio é "silencioso", não o conteúdo nem
quem o enviou. Um relay antigo ignora o campo (toca sempre); uma app antiga não o envia.

**Chamadas (desde a app 0.9.6, aprovado a 19/10/2026).** A oferta (`OUTBOX_CALL`) e o cancelamento
antes de atender (`OUTBOX_CALL_END`) vão com `wake: "Call"` / `"CallEnd"` (`OutboxItem.wake`). O
relay toca com `{"qt": "call"}` / `{"qt": "call_end"}`, `ttl: 60s` e `collapse_key: qt-call`, com
limites próprios: uma campainha de chamada por destinatário a cada 10 s, e o "parar" só até 60 s
depois dessa campainha e uma vez. Serve para uma app com o bloqueio ativo (que não decifra nada)
tocar "Chamada SEALER" sem nome ou parar. Custo aceite: o relay e a Google ficam a saber o momento
de uma chamada (não quem liga nem nada da chamada). Um relay antigo ignora `wake` e toca como numa
mensagem.

**Na app (até à 0.9.5).** Ao receber a campainha, a app mostrava sempre a mesma notificação, "Tens
mensagens novas", sem abrir a base de dados nem decifrar nada em segundo plano.

**Na app (desde a 0.9.6).** A campainha abre a base de dados em segundo plano (a chave do SQLCipher
passou para uma chave do Keystore que funciona com o telemóvel bloqueado, depois do primeiro
desbloqueio; ver `Keystore.kt`), vai buscar o que chegou, decifra, confirma, envia os recibos e a
outbox, e trata as chamadas (`SealerCore` em `android/.../Core.kt`, um só `QtClient` por processo,
partilhado com o ecrã). A notificação das mensagens continua genérica, "Tens mensagens novas", sem
nome nem texto. Uma chamada de um contacto guardado toca com o nome, com a notificação de ecrã
inteiro do Android (por cima do bloqueio do telemóvel, com Atender e Recusar). Com o bloqueio da app
ativo nada se decifra: mensagens com o aviso genérico; `call` toca "Chamada SEALER" sem nome e o
código é pedido ao atender; `call_end` para o toque. Nos primeiros 30 s em segundo plano a app
ainda está ligada (o relay não toca) e trata tudo ela própria.

**iPhone (desde a app iPhone 0.9.13): direto pela Apple, sem Firebase.** Implementado em
`server/src/apns.rs` (relay) e `ios/SealerMessenger/Calls/Push.swift` (app). O token é
`apns:<ambiente>:<token de alertas>:<token VoIP>`, com o ambiente `p` (App Store e TestFlight) ou `s`
(sandbox, apps instaladas pelo Xcode) e os dois tokens em hexadecimal (qualquer um pode faltar, não os
dois). O relay distingue-o pelo prefixo `apns:` e usa os mesmos limites de frequência do FCM.

| campainha | pedido à Apple |
|---|---|
| mensagem | `apns-push-type: alert`, prazo 1 h, `apns-collapse-id: qt`, corpo `{"aps":{"alert":{"title":"SEALER","loc-key":"push_new"},"sound":"default","thread-id":"qt"}}` |
| `Call` | `apns-push-type: voip` (tópico `<bundle>.voip`), prazo 60 s, corpo `{"qt":"call"}` |
| `CallEnd` | nada: o iOS obriga cada push VoIP a mostrar uma chamada nova |

O texto "Tens mensagens novas" vem do `Localizable.strings` da app (`push_new`), na língua do
iPhone: a Apple só recebe a chave. Autenticação por JWT ES256 (chave `.p8` da conta de programador,
renovado a cada 40 min), configurada em `QT_APNS_CREDENTIALS` (`/etc/qt/apns.json`). Uma resposta
410, `BadDeviceToken`, `Unregistered` ou `DeviceTokenNotForTopic` apaga o token.

Na app, o push VoIP mostra logo a chamada no CallKit ("Chamada SEALER") e a app abre a base de dados
(chave "QTK3", que funciona com o iPhone bloqueado depois do primeiro desbloqueio), vai buscar a
oferta e põe o nome do contacto (sem o bloqueio da app). Sem oferta em 20 s, termina a chamada. Com
o bloqueio da app, toca até 45 s e o código é pedido ao abrir a app.

## 18. Chamadas de voz 1 a 1 (sinalização, cifra, relay, áudio e app Android)

Desenho aprovado a 19/10/2026: só Android primeiro, sem ligação direta entre telemóveis (o áudio
passa sempre pelo relay, o contacto nunca vê o IP). Desde a fase 5 (23/10/2026) há ligação direta,
só depois de atender; desde o 0006 é automática entre contactos mútuos e não bloqueados, já na
primeira chamada, sem janela nem opção: **nessas chamadas cada lado vê o IP do outro** (ver
"Ligação direta" abaixo). Fase 1 no núcleo (`core/src/call.rs`,
`ffi/src/call.rs`, testes em `ffi/tests/calls.rs`); fase 2 no relay das chamadas
(`server/src/call_relay.rs`, `server/src/bin/call_relay.rs`, testes em
`server/tests/call_relay_e2e.rs`); fase 3 no motor de áudio (`call/`, crate `qt_call`, testes em
`call/tests/engine_e2e.rs`). App Android: fase 4a (0.9.4, com a app aberta) e 4b (0.9.6, a tocar
com a app fechada ou o telemóvel bloqueado, ver secção 17).

**Sinalização (tipo 11, dentro do Double Ratchet).** Vai como as outras mensagens (envelope v3
com enchimento): o relay não sabe pelo conteúdo que é uma chamada (desde a 0.9.6 a oferta e o
cancelamento levam a campainha marcada, secção 17). `msg_id` = `call_id` (16 bytes aleatórios),
para uma versão antiga mostrar "atualiza a app" uma só vez por chamada. Corpo `[1 op][16 call_id]`:

| op | nome | resto | campainha |
|---|---|---|---|
| 1 | oferta | `[32 offer_secret][2 pad BE]` e, opcional, `[1 n][n nome do relay]` (federação, secção 25.3) | sim, marcada `Call` (desde a 0.9.6) |
| 4 | a tocar | vazio | não (`silent`) |
| 2 | resposta | `[32 answer_secret]` | não |
| 3 | desligar | `[1 motivo]`: 1 desligou, 2 recusou, 3 ocupado, 4 sem resposta, 5 cancelou | só "cancelou" e "sem resposta" de quem liga, marcada `CallEnd` (desde a 0.9.6) |
| 5 | posso ligar direto | vazio (só depois de atender) | não |
| 6 | endereços | `[1 n, 1 a 5][n × 19 endereço]` | não |
| 7 | capacidades | `[1 bit0 vídeo, bit1 videochamada]` (ver "Vídeo") | não |
| 8 | estado do vídeo | `[2 seq BE][1 câmara, aceito, recusei]` (ver "Vídeo") | não |

* Uma chamada de cada vez. Uma oferta que chegue com mais de 45 s (`sent_at`, limitado à hora
  local) não toca: fica "chegou tarde" (chamada perdida). Sem resposta em 45 s, quem liga envia
  "sem resposta" e quem recebe deixa de tocar.
* Oferta com outra chamada em curso: responde "ocupado" sozinha. Os dois a ligar um ao outro ao
  mesmo tempo: fica a chamada com o `call_id` menor (os dois lados decidem igual).
* Cancelar antes de a oferta sair do telemóvel: sai da outbox e não se envia nada.
* Contactos bloqueados: a oferta é descartada como qualquer mensagem. A oferta de quem não está nos
  contactos também é descartada no núcleo, antes de ocupar a linha: não toca, não dá eventos e não
  faz responder "ocupado". Posso continuar a ligar a quem não guardei.
* Tudo fica só em memória (nada em disco), como a presença.

**Chaves da chamada.** A sala só depende da oferta, para os dois lados entrarem enquanto o
telemóvel toca: `HKDF-SHA256(salt = call_id, ikm = offer_secret)` dá o `room_id` (8 bytes,
`"QT-CALL-v1 room"`) e a `relay_key` (32, `"QT-CALL-v1 relay"`). O áudio usa os dois segredos:
`HKDF-SHA256(salt = call_id, ikm = offer_secret ‖ answer_secret)` dá uma chave ChaCha20-Poly1305
por sentido (`"QT-CALL-v1 caller->callee"`, `"QT-CALL-v1 callee->caller"`). A autenticação e a
proteção pós-quântica vêm do ratchet.

**Pacote de áudio (estilo WireGuard, tamanho fixo).**
`[1 0x10 | papel][8 room_id][8 contador BE][ChaCha20-Poly1305([2 tamanho][frame][zeros até pad]) + 16][8 etiqueta]`

* Papel: 0 quem liga, 1 quem atende. Um pacote refletido de volta é recusado.
* Cabeçalho (17 bytes) como dado adicional do AEAD; nonce `[4 zeros][8 contador LE]`.
* Janela anti-repetição de 1024 pacotes (RFC 6479): aceita fora de ordem, recusa repetidos e
  muito antigos. A janela só avança depois de o AEAD passar.
* Todos os pacotes de uma chamada têm o mesmo tamanho (`pad`, 128 por agora: 169 bytes por
  pacote), para o tamanho não revelar o que se diz. Frames vazios servem para abrir a sala.
* Etiqueta = `HMAC-SHA256(relay_key, tudo o que vem antes)[..8]`: só serve para o relay aceitar
  a mudança de IP (Wi-Fi para 4G) sem que outra pessoa desvie a sala. Não decifra nada.

**Entrar na sala (salas anónimas).** `[1 0x20][Noise_N_25519_ChaChaPoly_SHA256]` cifrado para a
chave estática do relay (a do pin), com prólogo `"QT-CALL-JOIN-v1"` e conteúdo
`[1 versão=2][1 papel][8 room_id][32 relay_key][8 número BE]` (99 bytes no total). O número cresce a
cada pedido, por sala e por lado; não é uma hora, porque os relógios dos telemóveis falham. O relay
só aceita um pedido com um número maior do que o último desse lado e não responde aos outros. O
formato antigo, sem número (versão 1, 91 bytes), continua a ser aceite, mas um lado que já entrou
com número não muda com um pedido sem ele. Um relay antigo não conhece a versão 2: sem resposta ao
primeiro pedido, a app manda também o antigo e fica com o formato a que o relay responder. O relay fica a saber a sala,
o papel e a chave das etiquetas; nunca a conta. Responde `[1 0x21][8 room_id][1 o outro já está][8
etiqueta]` (18 bytes, sempre menos do que recebeu) e avisa quem já lá estava quando o outro chega.
A app repete o pedido a cada ~500 ms até à resposta e a cada 10 s enquanto não houver áudio.

**Relay das chamadas (`qt-call-relay`).** Processo à parte do relay das mensagens: recebe UDP da
Internet na porta 443, não tem acesso ao Redis nem a `/etc/qt` (só lê a chave Noise). Reserva para
redes que bloqueiam UDP: `wss://<relay>/call` (WebSocket sem conta, pelo HAProxy, para
`127.0.0.1:9445`), uma mensagem binária por pacote; os dois lados podem usar transportes diferentes.

* Encaminha o áudio de um lado para o outro, só com etiqueta válida. Não decifra nada.
* Mudança de IP (Wi-Fi para 4G): um pacote com etiqueta válida e contador maior do que o último
  desse lado, vindo de outro endereço, passa a ser o endereço desse lado. Um pacote antigo
  repetido de outro sítio não desvia a sala. Um pedido de entrada também muda o endereço, se tiver um
  número maior do que o último desse lado (sem número, só se esse lado nunca usou um).
* Limites: 2 lados por sala; a sala fecha se o segundo não entrar em 60 s ou ao fim de 30 s sem
  nada; 2 000 salas no total e 20 por IP (redes móveis com CGNAT); 60 pedidos de entrada por IP a
  cada 10 s, 500 por segundo no relay inteiro; 500 salas só com um lado (ao chegar a esse número sai
  a mais antiga, e quem está a ligar volta a pedir a entrada; uma sala com os dois lados nunca sai);
  60 pacotes/s por lado, até 256 bytes. Sem registos com IPs: uma linha por minuto só com contagens.
* Vídeo: nunca passa pelo relay (desde a 0.9.53; ver "Vídeo" abaixo). Um pacote de vídeo (só as
  apps 0.9.37 a 0.9.52 o enviam) é deitado fora; quem o enviou (lado válido da sala, do endereço
  atual, etiqueta válida) recebe o aviso "sem vídeo pelo relay" (modo 2), no máximo de 5 em 5 s, e
  essas apps param de enviar imagens. Os pacotes das antigas fichas (`0x25`, `0x27`) não têm
  resposta. O relay das chamadas não fala com o Redis nem guarda nada em disco. Limites no drop-in
  `qt-call-relay.service.d/limites.conf`, gerado pelo `deploy/aws/setup-ec2.sh` (um valor passado
  ao script uma vez fica nas atualizações seguintes).

**Áudio (fase 3, `qt_call`).** libopus 1.6.1 (crate `opusic-sys` 0.7.5, licença BSD, compilado com
CMake), com o DRED e o PLC neural (os modelos vêm no pacote).

* Opus: 48 kHz mono, frames de 20 ms, voz em banda larga, VBR com restrição e teto de 126 bytes
  (cabe no `pad` 128 do pacote, que tem sempre o mesmo tamanho), sem DTX e sem o FEC interno
  (LBRR). Débito pedido 36 kbit/s com perda esperada de 10% e DRED até 500 ms: o libopus tira os
  bits do DRED ao débito total, e na prática cada pacote cobre ~200 ms para trás. Medido: ~90
  bytes por frame. Descodificador com complexidade 5 (PLC neural).
* Jitter buffer (`call/src/jitter.rs`): atraso alvo de 40 a 200 ms, pelo percentil 95 da variação
  das chegadas dos últimos 3 s (desde 23/10/2026 os pacotes que chegam tarde demais também contam).
  Frame em falta com um pacote mais à frente: se o atraso ainda está abaixo do alvo, espera por ele
  (PLC sem avançar, até 200 ms); senão é perdido, reconstruído com o DRED desse pacote. É isto que
  deixa a cópia pelo relay da ligação direta em duplicado chegar a tempo. Sem nada à frente: espera até 200 ms, contados no relógio e não em
  pedidos do altifalante (PLC sem avançar, o atraso cresce 20 ms de cada vez) e depois desiste.
  As estatísticas separam os perdidos na rede dos que não chegaram a tempo. Se depois de desistir
  voltar a chegar um pacote mais antigo do que o seguinte (o outro lado parou e retomou atrasado em
  relação ao tempo real), recomeça nele e corta o excesso até ao atraso alvo. Atraso a mais durante
  0,5 s: salta um frame.
* Motor (`call/src/engine.rs`): a app entrega 20 ms do microfone (`push_capture`) e pede 20 ms
  para tocar (`pull_playback`); a rede corre numa thread própria. Entra na sala (pedido a cada
  500 ms até à resposta, a cada 10 s depois, o que mede também a ida e volta ao relay), envia por
  UDP e passa para `wss://<relay>/call` se o UDP não responder em 2 s.
* Ferramenta do PC `tools/call-demo` (fora do workspace, precisa do ALSA): modo eco, a voz vai ao
  relay e volta, com `--perda N` para simular pacotes perdidos.

**Ligação direta (P2P, fase 5, 23/10/2026).** A chamada começa sempre pelo relay. Os endereços
para a ligação direta só são trocados depois de atender, dentro do ratchet (ops 5 e 6).

* REGRA, de cada lado (`p2p_allowed`, sem verificação, QR nem códigos; desde o 0006 sem janela de
  aviso nem opção): o outro está nos meus contactos (a lista é da app e passa ao núcleo em
  `call_contacts_sync`, guardada em `call:contact:<contact_id>`) e não está bloqueado. Liga direto
  logo na primeira chamada. As respostas da antiga janela (`call:direct:<contact_id>`, 0005) são
  apagadas no `call_contacts_sync` e não contam para nada.
* **Cada lado vê o IP do outro** (público e locais, com a porta) nas chamadas entre contactos
  mútuos: é o preço da ligação direta, sem pergunta nem forma de o evitar na app (decisão do Nuno,
  23/10/2026). Quem não é contacto mútuo, ou está bloqueado, nunca vê o IP.
* Quem cumpre a regra envia "posso" (op 5, sem endereços) ao atender. Só quem enviou "posso" E
  recebeu o "posso" do outro envia os seus endereços (op 6). Os endereços recebidos só vão para o
  motor de quem enviou "posso" (a regra volta a ser vista nesse momento). Como o outro lado aplica a
  mesma regra, só há endereços entre contactos MÚTUOS: nenhum endereço sai antes de atender nem
  para quem não me tem nos contactos (ou me bloqueou).
* Contacto apagado (`delete_contact`), bloqueado ou retirado da lista a meio de uma chamada: o áudio
  volta logo ao relay (`p2p_disable`, até ao fim da chamada) e os meus endereços já não saem.
* Compatibilidade: uma app antiga ignora as ops 5 e 6 e nunca envia "posso" (fica tudo no relay).
  Uma app 0.9.36 (0005) continua a pedir o OK do lado dela: sem esse OK, a chamada fica no relay.
  Um relay antigo não responde ao pedido de endereço (0x22): a recolha acaba ao fim de 1,5 s só com
  os endereços locais. Uma app antiga com um relay novo não muda nada.
* Endereço (19 bytes): `[1 família 4|6][16 IP, o IPv4 nos 4 primeiros e zeros][2 porta BE]`.
  No máximo 5 por mensagem (o corpo do tipo 11 tem no máximo 128 bytes). O IP público primeiro.
* Endereço visto pelo relay: `[1 0x22][8 room_id][8 txid][23 zeros][8 etiqueta relay_key]` (48
  bytes) responde `[1 0x23][8 room_id][8 txid][19 endereço][8 etiqueta]` (44 bytes, sempre menos do
  que recebeu). Só por UDP, só para salas abertas, e conta para o limite de pedidos por IP.
* Motor: um só socket UDP para o relay e para o direto (dual IPv4/IPv6 quando o sistema deixa; a
  porta que o relay vê é a que o outro telemóvel usa). Endereços locais por escolha de rota (sem
  enviar nada) e o visto pelo relay, IPv6 incluído.
* Sondas: `[1 0x30|papel][8 room_id][8 txid][8 etiqueta]` e a resposta `[1 0x32|papel]...`, com a
  `p2p_key` (`HKDF(call_id, offer_secret ‖ answer_secret)`, `"QT-CALL-v1 p2p"`): o relay não a tem
  e não consegue forjar sondas. Procura inicial a cada 200 ms durante 10 s (no máximo 30 s no
  total). Áudio vindo de fora do relay só é aceite de endereços que já mandaram uma sonda válida.
* Caminho em uso: sonda a cada 100 ms. Cada pacote sai pelos dois caminhos (direto e relay) até
  decidir quando falta resposta às sondas há mais de 250 ms, ou quando o áudio do outro lado vinha
  pelo direto e parou há mais de 150 ms (50 pacotes/s: vê-se antes das sondas). O áudio recebido
  não conta como "o direto está vivo": só prova o sentido do outro para mim; uma falha só no meu
  sentido é apanhada pelas sondas. Volta a só direto depois de 1 s bom (2 s se tinha caído). Sem
  resposta em 3 s: só relay, com 1 sonda/s até o direto responder (e aí volta aos 100 ms). O
  primeiro segundo de um caminho novo também vai pelos dois. O relay nunca deixa a sala (os
  pedidos de entrada a cada 10 s mantêm-na aberta).
* Mudança de rede a meio (Wi-Fi para 4G, outra rede Wi-Fi): o motor vê os endereços locais de
  segundo a segundo. Quando mudam, volta a recolher os endereços (o local e o visto pelo relay), o
  núcleo anuncia a lista nova com outra op 6, pelas mesmas regras, e os dois lados voltam a sondar.
  Entretanto o áudio segue pelo relay. Uma lista só se envia se for diferente da anterior, no
  máximo 20 por chamada. Testes: `mudar_de_rede_a_meio_*` em `call/tests/engine_e2e.rs` e
  `ffi/src/call.rs`.
* A cópia repetida (o mesmo contador pelos dois caminhos) é recusada pela janela anti-repetição
  (1024 pacotes, ou seja 20 s; a cópia pelo relay chega 3 a 8 pacotes depois) e não chega ao jitter
  buffer: não conta como recebida, atrasada nem perdida (`duplicates` à parte).
* Medido (`call/tests/engine_e2e.rs`, com os dois a falar): numa queda brusca do direto nos dois
  sentidos perdem-se ~7 pacotes e ~0,2 s são inventados pelo PLC/DRED; só num sentido, ~13 pacotes
  e ~0,45 s. Com sondas a 200 ms e limite de 0,5 s eram ~0,75 s.

**Vídeo (fase 5a, 23/10/2026; só pela ligação direta desde a 0.9.53).** Um fluxo a mais dentro da
chamada de voz, **só pela ligação direta** entre contactos mútuos (a mesma regra `p2p_allowed` do
áudio, acima). Nunca passa pelo relay: nem imagens, nem relatórios, nem pedidos de imagem completa.
Durante a duplicação (direto e relay ao mesmo tempo) o vídeo vai só pelo direto. Sem ligação
direta (contacto não mútuo ou bloqueado, rede que não deixa, caminho que caiu) a chamada continua só
com voz pelo relay e o vídeo fica em pausa, sem texto no ecrã; volta sozinho quando o direto voltar,
com uma imagem completa. Assim o vídeo não pesa no servidor. A chamada começa sempre só com voz.

* Sinalização (tipo 11, depois de atender): op 7 "tenho vídeo" `[1 bit0 = vídeo, bit1 = videochamada]`
  e op 8 estado do vídeo `[2 seq BE][1 bit0 câmara ligada, bit1 aceito o teu vídeo, bit2 recusei]`. Só
  a build com a feature `video` (a do Android, desde a fase 5b) envia a op 7; o botão da câmara só
  aparece se os dois lados a enviaram.
  Uma app antiga, ou o iPhone por agora, ignora as ops 7 e 8: chamada só de voz, sem erro.
* Videochamada (desde 23/10/2026, botão da conversa, `call_start_video`): logo a seguir à oferta
  (mesma transação, `silent`) vai a op 7 com os bits 0 e 1. Quem recebe, ainda a tocar, marca a
  chamada como videochamada (`call_is_video`: "Videochamada de [Nome]", também no aviso de ecrã
  inteiro) e recebe um `CallEvent::Video`. A câmara de quem liga começa ligada (e aceita o vídeo do
  outro); nada sai antes de o outro aceitar. Quando chega a op 7 de quem atendeu, o pedido da câmara
  (op 8) segue sozinho e quem atendeu escolhe Ver, Ligar a minha câmara ou Agora não, como num pedido
  normal. Uma app antiga ignora a op 7 antes de atender (só olha para ela com a chamada atendida).
* Anúncio "tenho vídeo" fora de uma chamada: op 7 com o `call_id` fixo `"QT-CAPS-v1"` + 6 zeros,
  uma vez por contacto e por capacidade (`call:caps:sent:<contact_id>`), enviado por
  `call_contacts_sync` a contactos com sessão e não bloqueados. Volta a seguir com uma sessão nova
  (o contacto reinstalou). Quem recebe guarda `call:video:<contact_id>`; também a op 7 de uma
  chamada o guarda. Uma chamada atendida de 10 s ou mais sem a op 7 do outro apaga-o (passou para
  um telemóvel sem vídeo). O botão da videochamada só aparece para estes contactos
  (`call_video_contacts`, vazio numa build sem vídeo). Uma app com chamadas ignora o anúncio (não
  é a chamada atual).
* Consentimento: o vídeo de A só sai quando B aceitou ver ("[Nome] quer mostrar vídeo": Ver, Ligar a
  minha câmara, Agora não). Quem recebe nem lê pacotes de vídeo que não aceitou. Ligar a própria câmara
  aceita o vídeo do outro. Uma câmara que volta a ligar é um pedido novo.
* Chaves: `HKDF(call_id, offer_secret ‖ answer_secret)` com `"QT-CALL-v1 video caller->callee"` e
  `"... callee->caller"`: contador e janela anti-repetição próprios. A sessão do vídeo só se tira
  uma vez de cada chamada (`MediaSession::video()`), para o contador nunca recomeçar.
* Pacote: `[1 0x40|papel][8 room_id][8 contador BE][ChaCha20-Poly1305([2 tamanho][conteúdo][zeros]) +
  16][8 etiqueta relay_key]`. O texto cifrado cresce de 256 em 256 bytes até 1184 (pacote de 1225
  bytes, cabe nos 1232 do MTU mínimo do IPv6): o tamanho só revela cada imagem arredondada a 256.
* Conteúdo (`call/src/video.rs`): pedaço de imagem `[1 0][4 imagem][2 pedaço][2 pedaços][1 opções:
  bit0 imagem completa, bits 1-2 quartos de volta para a mostrar direita][4 ts][dados]`; relatório de
  quem recebe a cada 250 ms `[1 1][2 ms][4 recebidos][4 esperados][2 atraso de fila][1 % perdido no
  áudio][1 rede][4 bit/s][8 maior contador + 1]`; pedido de imagem completa `[1 2]`; capacidade de
  quem recebe `[1 3][2 altura máxima]` (desde a 0.9.61, a cada 2 s: o maior vídeo que descodifica;
  as apps antigas deitam-no fora como tipo desconhecido). Recebidos e esperados contam todos os
  pacotes de vídeo (o contador é um só para todos os tipos). O "atraso de fila" do relatório é o
  maior entre o do vídeo e o do áudio que chega pela ligação direta (fila parada contra a menor
  chegada dos últimos 10 s, ou a variação acima de 40 ms), desde a 0.9.61.
* `ts` = momento da captura na linha de tempo do áudio de quem envia (contador do áudio x 20 ms):
  quem recebe mostra cada imagem quando o áudio que está a tocar chega lá (menos 30 ms; no máximo
  400 ms de espera).
* Remontagem: um pedaço em falta espera 150 ms (pode vir atrasado);
  perdida a imagem, só uma imagem completa recomeça, e pede-se uma (250 ms, depois cada vez mais
  espaçado, até 2 s).
* Envio: as imagens H.264 da app são partidas e cifradas só quando saem do ritmador (5 ms, ao débito
  pedido com 30 % de folga): o contador só avança com pacotes enviados. O áudio nunca espera pelo
  vídeo. Fila acima de ~0,4 s ao débito atual: deita-se fora e pede-se uma imagem completa.
* Débito: sobe 20 %/s até ao primeiro sinal de congestão e 8 %/s depois; desce 15 % (a partir do que
  chegou) com perdas acima de 10 %, fila acima de 100 ms ou perdas no áudio de 3 % ou mais, 30 % se
  nada está a chegar (pacotes enviados há mais de 800 ms acima do maior contador do relatório); um
  relatório vazio não sobe nem desce. Nunca abaixo de 150 kbit/s: com a congestão a continuar aí
  2 s, o vídeo pausa e volta, com imagem completa, depois de 4 s com o áudio limpo. Sem relatórios
  nenhuns em 4 s (caminho direto que não deixa passar vídeo): pausa. Sem ligação direta: pausa
  (`VideoPause::NoDirect`) sem mexer no débito; ao voltar o direto, recomeça no débito de arranque
  com uma imagem completa e as contas dos relatórios do zero. Desde o 0006 nenhuma pausa tem texto no ecrã
  (ver "App Android" abaixo).
* Resolução: 240p (15 imagens/s, a partir de 150 kbit/s), 360p (350 k), 480p (700 k), 720p (1,2 M),
  1080p (2,2 M), 1440p (3,8 M) e 2160p (7 M); desce logo, sobe só depois de 2 s com 15 % de folga.
  Teto (0.9.61): com dados móveis de qualquer dos lados, 720p a 2,5 Mbit/s; com Wi-Fi dos dois lados,
  sem teto fixo: o maior degrau que o codificador de quem envia faz e que o descodificador de quem
  recebe aguenta (até 2160p a 16 Mbit/s); sem saber (app antiga do outro lado), 1080p a 4 Mbit/s.
  Começa a 1,2 Mbit/s (720p) com Wi-Fi dos dois lados e a 500 kbit/s (360p) nos outros casos.
  Os tetos pelo relay (360p e 240p) saíram na 0.9.53.
* Aviso do relay `[1 0x24][8 room_id][1 modo][8 etiqueta]` (18 bytes). Desde a 0.9.53 o relay só envia
  o modo 2 (sem vídeo pelo relay), a quem ainda lhe envia vídeo (apps 0.9.37 a 0.9.52). Os modos 0
  (normal) e 1 (só 240p) ficam no formato porque essas apps os conhecem. As apps 0.9.53 ignoram o
  aviso (nunca enviam vídeo ao relay).
* Medido (`call/tests/video_e2e.rs`, localhost, codificador sintético): ver `ESTADO-VIDEO.md`.
* App Android (fase 5b, com a app aberta; `Video.kt`, `CallScreen.kt`): câmara pela Camera2 e H.264 em
  hardware (MediaCodec, perfil base, débito constante quando o codificador deixa, imagens completas só
  a pedido, SPS/PPS antes de cada uma). A cada 250 ms aplica `video_params` (débito, resolução,
  imagens/s, `keyframe_seq`). Rotação da imagem a partir da orientação do telemóvel e do sensor; quem
  recebe roda a vista. O descodificador recomeça numa imagem completa e pede uma se falhar. FLAG_SECURE
  no ecrã da chamada; o serviço da chamada é também do tipo câmara com a câmara ligada; a permissão da
  câmara só é pedida ao carregar no botão. Wi-Fi sem limite de dados conta como Wi-Fi; Wi-Fi com limite
  (partilha de dados) conta como dados móveis.
* App Android (23/10/2026, `0005`): botão da videochamada ao lado do de ligar, só para contactos em
  `call_video_contacts`; a minha câmara aparece logo enquanto chama. Uma videochamada atendida sem
  vídeo do outro lado ao fim de 5 s desliga a câmara. Sem a faixa "Qualidade limitada · Verifica o
  contacto"; mensagens de pausa "Vídeo em pausa · Rede fraca" e "Vídeo em pausa · Limite do mês
  atingido". Sem a opção "Chamadas sempre pelo servidor" nas Definições.
* App Android 0.9.37 (`0006`): **nenhum aviso de estado no ecrã da chamada**. Saem as mensagens de
  pausa (rede fraca, limite do mês), em todas as línguas; nada sobre rede, limite, direto ou relay
  aparece na app (os números da rede só vão para o registo, `adb logcat`). Quando o vídeo do outro
  para (pausa, rede, sem ligação direta) ao fim de 2 s sem imagens, o ecrã mostra só a foto ou a inicial
  dele, sem texto. Só fica "À espera de [Nome]…" (o pedido da câmara). Sai também a janela de aviso
  da ligação direta e a opção "Ligação direta nas chamadas" do menu da conversa.
* App Android 0.9.42 (`0010`): videochamada com a app fechada ou o telemóvel bloqueado. O aviso de ecrã
  inteiro diz "Videochamada de [Nome]" (também quando a op 7 chega noutro lote, sem voltar a tocar) e o
  ecrã por cima do bloqueio tem o pedido e o vídeo do outro. Com a app fora do ecrã (segundo plano,
  ecrã bloqueado) a minha câmara fecha e `CallAudio.video_hold(true)` para o envio SÓ deste lado, sem
  op 8: para o outro o vídeo para (2 s depois vê a minha foto ou a inicial). Ao voltar,
  `video_hold(false)` repõe o que o núcleo autorizou, com imagem completa. A pausa nunca autoriza nada.
  Serviço da chamada `phoneCall|microphone|camera` (câmara só com a câmara ligada); sensor de
  proximidade só de voz.

**API (`QtClient`).** `call_start`, `call_accept`, `call_hangup` (o motivo sai do estado),
`call_events` (Incoming, Ringing, Answered, Ended; chamar depois de cada lote recebido e de
segundo a segundo durante uma chamada), `call_current`, `call_join_packet` (com a chave pública
do relay), `call_join_ok`, `call_seal` e `call_open`. Com a feature `calls` (app Android):
`call_audio_start(call_id, relay_url, relay_public_key)` devolve um `CallAudio` (motor da fase 3,
já na sala, mesmo antes de atender) com `push_capture` e `pull_playback` (20 ms de PCM 16 bits,
48 kHz, mono, 1920 bytes little-endian), `stats`, `active` e `stop`; ao atender, as chaves do
áudio passam para o motor, e ao terminar a chamada ele para sozinho. As chaves nunca atravessam
a FFI. Ligação direta: `call_contacts_sync` (lista de contactos e anúncio do vídeo; quem sai da
lista volta logo ao relay); `CallAudioStats.direct` e `both_paths` (só para o registo). Saem no 0006
`call_direct_choice` e `call_set_direct_choice`. Vídeo: `call_start_video`,
`call_is_video`, `call_video_contacts`, `call_video_supported`, `call_video_set_camera` (devolve
`None` ao desligar a câmara de uma videochamada para quem não tem vídeo), `call_video_respond`
(`View`, `ViewAndCamera`, `NotNow`) e o evento `CallEvent::Video`; no `CallAudio`: `video_params` (enviar, débito, resolução, imagens/s,
pausa: `WeakNetwork` ou `NoDirect`; saiu `limited_by_relay` na 0.9.53, `keyframe_seq`), `video_push` (imagem H.264, rotação, idade),
`video_pull` (a próxima imagem do outro lado, já na hora certa), `video_request_keyframe`,
`video_hold` (pausa local da minha câmara, desde o 0010) e
`set_network` (Wi-Fi ou dados móveis).

## 19. Foto de perfil (desde a app 0.9.9)

Cada pessoa escolhe uma foto (a original até 20 MB desde a app 0.9.11; antes 3 MB). A app
corta-a ao centro e reduz para um quadrado em WebP (256 px, ou menos até caber) com no máximo
9 900 bytes, mostra-a para confirmar e, com "Aplicar", o núcleo
(`ffi/src/profile.rs`) envia-a aos contactos guardados no tipo 12, dentro do Double Ratchet.
Com o cabeçalho cabe no maior balde do enchimento (10 240), por isso o relay vê um envelope
do mesmo tamanho que uma mensagem de texto longa e não sabe que é uma foto. Nada vai ao
armazenamento de anexos do relay.

- **Tamanho:** o payload inteiro (27 bytes de cabeçalho mais a foto) tem de caber nos 10 000
  bytes de plaintext, por isso o núcleo aceita fotos até 9 973 bytes (`MAX_PHOTO_BYTES`). Até à
  0.9.10 o limite era 10 000 só para a foto: uma foto reduzida entre 9 974 e 10 000 bytes passava
  a validação mas era recusada ao cifrar (`"plaintext"`), e a app dizia "Essa imagem não serve".
- **72 horas:** só se escolhe uma foto nova 72 h depois da anterior (`profile_photo_set` devolve
  `InvalidInput { field: "photo_wait" }`). Tirar a foto pode-se sempre e não reinicia o prazo.
  Quem recebe não aceita uma foto nova do mesmo contacto antes de 71 h (hora local), por isso
  uma app alterada não troca mais depressa.
- **Só contactos:** a app passa a lista dos contactos guardados; `profile_photo_sync` manda o
  estado atual (foto ou "sem foto") a quem ainda não tem essa versão (contactos novos, sessões
  novas), uma só vez por versão. Precisa de sessão: um contacto acabado de adicionar recebe a
  foto depois da primeira troca de mensagens. Desde a 0.9.29, ao receber uma sessão nova de um
  contacto (ex.: recuperou a conta noutro telemóvel), a app esquece o que lhe tinha enviado
  (`profile:sent:`) e a foto volta a seguir.
- **Guardado:** na base de dados cifrada (SQLCipher, tabela `kv`). A foto de um contacto apaga-se
  com o contacto. No ecrã, só se mostram imagens até 1024 px de lado.
- Versões antigas da app (até à 0.9.8) não conhecem o tipo 12: mostram "atualiza a app" no
  máximo uma vez por contacto (o `msg_id` é sempre o mesmo).

Testes: `ffi/tests/profile.rs`.

## 20. Badges (desde a app 0.9.14)

Badges: Founder, Co-founder, Dev, Tester, Contributor, Bug Hunter, Support, Troll e Legacy. Quem
tem um badge aparece com um aro colorido à volta da foto e a medalha no canto; a Legacy é um escudo
prateado à volta da foto, sem aro nem medalha (desde a 0.9.51). O servidor não guarda nada: o badge é um certificado assinado pelo
emissor, que segue cifrado como qualquer mensagem.

- **Certificado** (`core/src/badge.rs`, 106 bytes): `[1 versão=1][1 badge][8 emitido_em ms]
  [32 identidade X25519][64 assinatura Ed25519]`. A assinatura (verificação estrita) cobre
  `SEALER-BADGE-v1` seguido dos primeiros 42 bytes. Badges: 0 nenhum, 1 Founder, 2 Co-founder,
  3 Dev, 4 Tester, 5 Contributor, 6 Bug Hunter, 7 Support, 8 Troll, 9 Legacy (6 a 9 desde a 0.9.51;
  as apps até à 0.9.50 recusam números acima de 5 e não mostram nada). A chave pública do
  emissor está fixa no núcleo
  (`ISSUER_PUBLIC_KEY`, igual no Android e no iPhone); a privada fica só com o emissor.
- **Atribuir:** a ferramenta do emissor (`server/examples/badge.rs`, no computador do operador) tem uma
  identidade própria, abre sessão com a pessoa pelo ID e envia o certificado no tipo 13, dentro do
  Double Ratchet. O relay vê um envelope normal. A app guarda o certificado se a assinatura for
  válida e ele for para a sua identidade (vem de quem vier, só a assinatura conta). O emissor não
  aparece como conversa.
- **Mostrar aos outros:** `badge_sync` manda o certificado aos contactos guardados (tipo 13), uma
  vez por versão, junto com a foto de perfil. Quem recebe só o aceita se a identidade do
  certificado for a de quem o enviou: copiar o badge de outra pessoa não serve. Desde a 0.9.29,
  uma sessão nova recebida de um contacto (ex.: recuperou a conta) apaga `badge:sent:` desse
  contacto e o certificado volta a seguir. A cópia de recuperação é refeita quando o meu badge
  chega ou muda.
- **Mudar ou retirar:** vale sempre o certificado mais recente (`emitido_em`). Retirar é um
  certificado novo com o badge 0, que também segue para os contactos.
- **Medalhas retiradas** (24/12/2026, `core/src/badge_revoked.rs`): uma lista assinada pelo emissor
  diz que certificados deixaram de valer, sem nomes nem IDs: `[1 versão=1][8 número BE][8 hora BE,
  ms][4 quantos BE][32 SHA-256 do certificado]*[64 assinatura]`, com os resumos por ordem crescente
  (até 1200) e a assinatura Ed25519 sobre `SEALER-BADGE-REVOKED-v1` ‖ tudo o que vem antes dela. As ferramentas
  `badge` e `comunidade` fazem-na a partir do registo (`<db>.registo`): de cada pessoa só vale o
  certificado mais recente. Fica em `<db>.retiradas` e o número só sobe quando a lista muda.
  `comunidade publicar` envia-a a todos os relays (`AdminBadgeRevoked { data }`, só o operador).
  O relay guarda-a sem prazo (`{p}:brevoked`) e não troca uma lista por outra mais antiga. A app pede-a com
  `BadgeRevoked { have }` (`have`: o número da que tem) → `BadgeRevokedList { data }` ou
  `BadgeRevokedNone`, confirma a assinatura, guarda a mais recente e deixa de contar os
  certificados que lá estão, os já guardados e os que cheguem depois. Sem lista (relay antigo),
  tudo funciona como antes.
- **Aro:** um só desenho em tons de cinza (`badge_ring`), pintado com uma cor de sombra e outra de
  brilho (Android `ColorMatrix`, iPhone `CIFalseColor`).
- Versões antigas não conhecem o tipo 13: mostram "atualiza a app" no máximo uma vez por contacto
  (`msg_id` fixo).

Testes: `ffi/tests/badges.rs`, `core/src/badge.rs`, `core/src/badge_revoked.rs` e
`server/tests/relay_community.rs`.

## 21. Denúncias e banimentos (desde a app 0.9.18)

Quem recebe mensagens abusivas pode denunciar o contacto. A denúncia vai cifrada para o
operador: o relay guarda-a sem a conseguir ler e sem saber quem denunciou.

- **Chave do operador** (`core/src/report.rs`): uma semente de 32 bytes, só no PC do operador
  (`server/examples/denuncias.rs -- chave`). Com HKDF-SHA256 (sal `SEALER-OPERATOR`) dá duas
  chaves: X25519 das denúncias (`report-x25519`; a pública está fixa em `OPERATOR_REPORT_PUBLIC`,
  igual no Android e no iPhone) e Ed25519 do relay (`relay-ed25519`; a pública, em hex, fica em
  `/etc/qt/operator.pub` no servidor). Com a chave das apps a zeros, a opção "Denunciar" não
  aparece.
- **Cifra** (estilo "sealed box"): `[1 versão=1][32 pública efémera][ChaCha20-Poly1305]`, chave =
  HKDF-SHA256(DH(efémera, operador), sal = efémera ‖ operador, info `SEALER-REPORT-v1`), nonce a
  zeros (chave única por denúncia), AAD = versão. Dentro: `[4 tamanho][JSON][zeros até um múltiplo
  de 1024]`. No máximo 12 288 bytes.
- **Conteúdo** (`ffi/src/report.rs`, JSON): `denunciado_public_id`, `denunciado_relay_id`,
  `motivo` (spam, assedio, ilegal, outro), `criada_em_ms` e até 20 `mensagens` escolhidas pela
  pessoa (`de_denunciado`, `enviada_em_ms`, `texto` até 1000 caracteres, `anexo`). Os anexos não
  seguem. Não leva o ID de quem denuncia.
- **App:** menu da conversa → Denunciar → motivo e mensagens (vêm marcadas as 10 mais recentes da
  outra pessoa) → `SubmitReport`. Se o relay aceitar, a app bloqueia o contacto. O núcleo só prepara
  a denúncia depois de confirmar o ID denunciado com o bundle assinado dele (secção 13).
- **Relay** (`SubmitReport { sealed }`): só contas registadas, até 10 por conta e por dia, até
  5 000 guardadas (as últimas 2 000 vagas ficam para contas com mais de 30 dias). De uma conta com
  menos de 7 dias, a resposta é `Ack` e nada fica guardado. Fica `{p}:report:{id}` = `[8 recebida_em ms][denúncia]` com TTL de 30 dias. O
  limite por dia conta-se só em memória: nada no Redis diz quem denunciou.
- **Operador:** a ferramenta autentica-se com a chave Ed25519 do operador. Só essa conta faz
  `AdminListReports { after }` (resposta `Reports { reports, more }`), `AdminDeleteReport { id }`,
  `AdminBan { user_id }`, `AdminUnban { user_id }` e `AdminListBans` (resposta `Bans`); as outras
  recebem `Error` "so o operador". Banir apaga o bundle, as one-time prekeys, a fila e a
  campainha, fecha as ligações abertas e passa a recusar a autenticação e o registo ("conta
  banida"). Limite: sem número de telefone, a pessoa pode criar um ID novo (com prova de trabalho).
  O texto de uma denúncia é escrito pelo telemóvel de quem denuncia: uma denúncia sozinha não é
  prova e nunca chega para banir.
- **Ordens assinadas** (24/12/2026, `core/src/order.rs` e `server/src/ordens.rs`): banir, desbanir, dar ou
  tirar premium, o bloqueio premium e as duas listas vão em `AdminOrder { order: { kind, user_id, value,
  at_ms, sig } }`. A ferramenta assina no PC do operador, com a mesma chave Ed25519, `SEALER-OPERATOR-ORDER-v1`
  ‖ `[1 tipo][32 conta ou zeros][8 valor BE][8 at_ms BE]`. Tipos: 1 banir, 2 desbanir, 3 premium (valor: até
  quando, 0 tira), 4 bloqueio premium (1 ou 0), 5 lista de banidas, 6 lista de premium. O relay confirma a
  assinatura com o seu `/etc/qt/operator.pub`, recusa uma ordem com mais de 10 minutos de diferença
  para o seu relógio e, por conta, uma que não seja mais recente do que a última (banir e desbanir contam
  juntos, premium à parte: `{p}:ordem:ban:` e `{p}:ordem:premium:`, 1 h). Resposta `AdminDone { result,
  failed }`: `failed` diz em que relays a ordem não ficou cumprida e porquê. Os pedidos sem ordem
  (`AdminBan`, `AdminUnban`, …) continuam a servir, só para o relay que os recebe.

- **Pessoas online** (27/10/2026): `AdminOnline` (só o operador) → `Online { users }`, o número de
  contas diferentes com a app ligada ao relay agora (não ligações; sem o operador). Contado em
  memória, sem nada no Redis e sem IDs na resposta. Relays antigos respondem `Error`.

Testes: `core/src/report.rs`, `ffi/src/report.rs`, `server/tests/relay_reports.rs`,
`server/tests/relay_online.rs` e `server/tests/redis_acl.rs`.

## 22. Chave de recuperação (desde a app 0.9.19)

12 palavras recuperam a conta num telemóvel novo: a mesma identidade (o mesmo ID), os
contactos (nomes e IDs), os bloqueados e o meu badge. O histórico de mensagens e os grupos não
vão na cópia.

- **Palavras** (`core/src/recovery.rs`): 128 bits aleatórios em 12 palavras da lista BIP-39
  inglesa (com verificação na última). Argon2id (64 MiB, 3 passagens, sal `SEALER-RECOVERY-v1`)
  dá 64 bytes: a **chave** da cópia (nunca sai do telemóvel) e o **identificador** da cópia no
  relay (`lookup`, 64 hex).
- **Cópia** (`ffi/src/recovery.rs`): JSON `{v, identity, signing, contacts: [{n, p}], blocked,
  badge, created_at_ms}` cifrado com XChaCha20-Poly1305 (nonce aleatório de 24 bytes, AAD =
  versão): `[1 versão=1][24 nonce][cifrado]`, com enchimento até um múltiplo de 4096 bytes. Até
  2 000 contactos (256 KB).
- **Relay:** `BackupPut { lookup, generation, part, parts, data }` em partes de até 40 KB (no
  máximo 8). Só contas registadas; só a conta dona substitui a cópia daquele `lookup`. A cópia
  nova só substitui a anterior quando chega a última parte. Palavras novas apagam a cópia das
  antigas. Guardada 90 dias, renovados quando a app regista o bundle; apagada com
  `BackupDelete` (ou `BackupDeleteSigned { at_ms, sig }`, com a assinatura da conta: secção 11, ponto 6)
  e com a conta (`DeleteAccount`). Ao banir, fica mais 30 dias. `BackupGet { lookup, part }`
  (resposta `BackupPart` ou `BackupNotFound`) serve qualquer ligação autenticada: num telemóvel
  sem identidade, a app autentica-se com uma chave temporária só em memória.
- **Em todos os relays (desde 26/11/2026):** o relay da conta passa a cópia aos outros da federação,
  e cada mudança (cópia nova, apagar, apagar a conta, banir) segue o mesmo caminho (secção 25.1).
  Com um relay parado, a mudança fica em fila e chega-lhe quando voltar.
- **Onde fica (desde 26/11/2026):** num ficheiro no disco do relay (`/var/lib/qt/copias`, 0600, um
  por cópia; `server/src/backups.rs`). Em `contas.db` fica só o índice (dono, partes e prazo) e as partes
  a meio do envio. A resposta `Ack` à última parte só sai com o ficheiro gravado (fsync). Uma cópia
  guardada no Redis por uma versão anterior passa inteira para `contas.db` com as contas, lê-se na
  mesma e vai para o ficheiro dela quando a app abre.
  Se o ficheiro não se conseguir ler, a resposta é um erro, nunca `BackupNotFound`. A limpeza (de
  hora a hora) só apaga um ficheiro parado há mais de 90 dias e sem índice. Abaixo de 2 GB livres no
  disco não se gravam cópias novas.
- **Quando é enviada:** ao confirmar as palavras, quando os contactos ou os bloqueados mudam e
  ao abrir a app. O núcleo só devolve pedidos se o conteúdo mudou (resumo SHA-256) ou, desde a
  1.1.0, se o último envio foi há mais de 7 dias (assim uma cópia que se perca no relay volta).
- **Recuperar:** palavras → Argon2 → `BackupGet` das partes → abrir → instalar a identidade
  (pre-keys novas) → cada contacto fica marcado para recomeçar a sessão (`sessions_to_restart`)
  e receber o convite. O outro lado troca para a sessão nova ao receber a primeira mensagem dela
  (o mecanismo de sessões substituídas da secção das sessões cruzadas). As mensagens enviadas
  para o telemóvel antigo antes disso perdem-se. Uma conta só funciona num telemóvel de cada vez.
  Desde a 1.1.0, se o relay da app não responder (20 s por pedido), pede a cópia ao seguinte e a
  conta fica nesse. `BackupNotFound` é uma resposta final.

Testes: `core/src/recovery.rs`, `ffi/src/recovery.rs`, `server/tests/relay_backup.rs`,
`server/tests/backup_disco.rs`, `server/tests/relay_copias.rs` e `server/tests/redis_acl.rs`.

## 23. Acesso por conta (desde a app 0.9.20; bloqueio no relay desde a 0.9.21)

Sempre abertos: mensagens de texto (também em grupos onde a pessoa foi adicionada), reações, foto
de perfil, e **receber** tudo (fotos, voz, ficheiros, atender chamadas). Podem ficar reservados a
contas com acesso: fazer chamadas, criar grupos e enviar fotos, GIFs, voz e ficheiros. Os nomes
das mensagens do protocolo mantêm o prefixo histórico `Premium`.

- **Relay:** `{p}:premium:{conta}` = até quando (ms). `PremiumStatus` (a própria conta, resposta
  `Premium { until_ms, enforced, active }`, 0 = sem acesso; `active` desde a 0.9.23: ativo agora
  pelo relógio do relay, para as apps não dependerem do relógio do telemóvel; ausente num relay
  antigo). Operador: `AdminGrantPremium { user_id, until_ms }` (0 tira) e `AdminListPremium`
  (resposta `PremiumList`). Apagar a conta tira o acesso. O relay sabe que a conta tem acesso,
  não quem é a pessoa.
- **Bloqueio (desde a 0.9.21):** `{p}:premium_enforce` = "1". Só o operador o liga ou desliga
  (`AdminPremiumEnforce { on }`, `on: null` só pergunta; resposta `PremiumEnforce { on }`).
  Desligado (o normal), está tudo aberto. Ligado, o relay recusa com `Error "precisa de premium"`
  o `BlobCreate` (fotos, GIFs, voz, ficheiros) e o `SendMessage` com `wake: Call` (oferta de
  chamada) de contas sem acesso dentro do prazo. Texto, fim de chamada, atender e receber
  continuam abertos. Criar grupos não passa pelo relay: só a app o fecha.
- **Operador:** `--example denuncias -- premium-dar --user qt1:... (--dias N | --sempre)`,
  `premium-tirar` (`qt1:` ou id do relay), `premium-lista`, `premium-bloqueio [--ligar|--desligar]`.
- **App:** pergunta ao relay ao ligar-se, ao abrir o ecrã do acesso e antes de cada ação reservada
  (acesso dado ou tirado conta logo); sem rede, fica o último estado conhecido. Sem acesso e com o
  bloqueio ligado, uma ação reservada abre esse ecrã. Se o relay recusar um anexo ou uma chamada, a
  app abre o mesmo ecrã e a oferta da chamada sai da fila. Desde a 0.9.21 não há interruptores de
  teste: decide só o relay.

## 24. Fichas anónimas do vídeo pelo relay (0006 a 0.9.52; retiradas na 0.9.53)

Retiradas na 0.9.53: o vídeo passou a ir só pela ligação direta (secção 18, "Vídeo") e as fichas
deixaram de fazer sentido. O que fica, só para as apps 0.9.37 a 0.9.52:

* Relay das mensagens: `IssueFichas` (os campos não são lidos) responde sempre `Error` com
  `"fichas desligadas neste relay"` (`FICHAS_OFF`), que essas apps tratam como "relay sem fichas"
  (voltam a perguntar só 6 h depois). Saíram `AdminSetFichasQuota`, a resposta `Fichas`, a semente,
  as chaves `{p}:fichas:*` no Redis e o utilizador `qt-fichas` da ACL.
* Relay das chamadas: os pacotes de resgate (`0x25`) e de pedido da chave do mês (`0x27`) não têm
  resposta (essas apps desistem ao fim de 4 pedidos, 2 s, e mandam o vídeo como num relay sem
  fichas); o vídeo delas recebe o aviso "sem vídeo pelo relay" (modo 2) e pára.
* Apps 0.9.53: ao abrir a base de dados, a tabela `fichas` e as chaves `fichas:*` do kv são apagadas
  (`DROP TABLE IF EXISTS`, com `secure_delete`). Já não vão buscar o `estado.json` do site.

## 25. Federação de relays (fase 1: descoberta e registo único)

Federação **fechada**: só os relays da lista `/etc/qt/federacao.json` (escrita pelo operador, fora do
git) falam entre si. O ID das contas não muda (a chave Ed25519). As apps continuam a falar só com o seu
relay, por uma ligação; nesta fase nada muda nas apps nem no protocolo das apps. Código em
`server/src/federation.rs`, testes em `server/tests/relay_federacao.rs`.

**Lista.** `{"nome": "estocolmo", "pares": [{"nome": "espanha", "url": "wss://relay-es.sealerapp.com/fed",
"chave": "<chave Noise do par, 64 hex>", "ip": "<IP público do par>"}]}`. Nomes com `a-z`, `0-9` e `-`.
Sem ficheiro, o relay funciona sozinho, como antes. `RELAY_FED_FILE` muda o caminho e `RELAY_FED_BIND`
a porta local (por omissão `127.0.0.1:9446`).

**Ligação.** `wss://<par>/fed`, pelo HAProxy (porta 443, sem portas novas), que só deixa passar o `/fed`
aos IPs da lista (os outros levam 403). Dentro, o mesmo Noise_XX das apps, com a chave fixada dos dois
lados: quem liga confirma a chave do par; quem recebe só aceita chaves da lista e fecha a ligação a
qualquer outra. A chave de cada relay é a sua chave Noise de sempre (o pin das apps): trocá-la obriga a
atualizar a lista nos outros relays. Cada relay abre uma ligação a cada par para as suas perguntas e
volta a ligar sozinho (espera de 1 s a 60 s); ping de 30 em 30 s, ligação morta ao fim de 90 s sem nada.
O serviço `qt-relay` só fala com localhost e com os IPs dos pares (drop-in `federacao.conf` do
`setup-ec2.sh`).

**Pedidos** (JSON dentro do Noise, `{"n": <número>, "p": <pedido>}`, respostas `{"n", "r"}`, pela ordem
em que ficam prontas):
* `Ola { nome, versao }`: primeira mensagem de cada ligação, nos dois sentidos; o nome tem de ser o da lista.
* `OndeEsta { ids }` (até 100) → `Aqui { estados }`, pela mesma ordem: `Tenho`, `TenhoPorVerificar`,
  `Apagada`, `Banida` ou `NaoTenho`. Cada relay só responde com o que tem na sua base.
* `Reservar { id }` → `Reserva { ok, banida }`: `ok = false` se o par tem a conta, a tem banida
  (`banida = true`) ou a está a registar (reserva de 60 s, em memória).
* Até 64 pedidos em curso por par; acima disso `Erro { motivo: "ocupado" }`.

**Registo único.** Uma conta só existe num relay. Só quando uma conta **nova** se regista (sem bundle neste
relay e com prova de trabalho válida), o relay pede `Reservar` a todos os pares (no máximo 2 s). Se algum
já a tem: `Error{"conta noutro relay"}`; se está banida noutro relay: `Error{"conta banida"}`. Renovar o
bundle (cada vez que a app abre) não faz nenhum pedido aos pares.

**Par em baixo ao registar.** A conta regista-se na mesma e fica marcada para verificar
(em `contas.db`). De minuto a minuto, quando os pares respondem: se outro relay
já tinha a conta, este larga-a (bundle, one-time prekeys e campainha), fecha as ligações dela e passa-lhe
as mensagens que entretanto chegaram (`Entregar`; só saem daqui depois de `Feito`); se os dois a
registaram sem verificar, fica no relay de nome menor; se estava banida no outro, fica banida também
aqui; senão fica verificada. Assim nenhuma conta nova falha por um relay estar em baixo. Uma conta
recuperada (o relay tem a cópia dela) não conta para o teto de contas novas.

**Descoberta.** `onde_esta`: primeiro as contas deste relay, depois a cache, depois os pares. A cache fica **só em
memória** (nunca no disco, que vai para as cópias): "a conta está no relay X" 24 h; "nenhum relay a tem",
apagada ou banida 60 s (contra IDs inventados); sem resposta de algum par, não guarda. Usada pela fase 2
(mensagens entre relays), que apaga a entrada quando o relay de casa disser que já não tem a conta.

**Privacidade.** O par fica a saber que alguém do outro relay procura a conta X (não quem). Sem registos
de pedidos; os registos do relay só têm o nome dos pares e contagens.

### 25.1 Fase 2: mensagens, bundles, anexos e cópias entre relays

O relay de quem pede encaminha para o relay de casa da conta (descoberto como acima). As apps não mudam:
continuam a fazer os mesmos pedidos ao seu relay.

* `SendMessage` para uma conta que não está neste relay (`RecipientUnknown`, ou apagada aqui e viva
  noutro): pedido `Entregar { to, sealed_from, ciphertext, silent, wake, jovem, ja }` (binários em base64;
  `jovem`: conta com menos de 7 dias, opcional; `ja`: gravar logo, sem entrega direta, opcional) →
  `Feito` ou `Recusado { motivo }`. O relay de casa põe na fila sem verificar quem envia (está registado no
  outro relay, que já aplicou os limites e o acesso), acorda quem está à espera e toca a campainha como
  num envio local. Só sai de quem está registado no relay local. Enquanto a memória disser que a conta
  está num par (24 h), o envio vai logo para lá, sem a procurar primeiro aqui. O relay de casa só sabe que a mensagem veio
  do outro relay (sealed sender igual). Relay de casa sem resposta:
  `Error{"relay do destinatario sem resposta, tenta daqui a pouco"}` (fica na outbox da app).
* `FetchPreKeyBundle` de uma conta de outro relay: `PedirBundle { id }` → `Bundle { bundle, otpk }` (gasta a
  one-time prekey no relay de casa) ou `SemBundle`.
* Anexos: ficam no relay de quem os enviou. `BlobInfo`, `BlobGet` e `BlobDelete` de um anexo que não está
  aqui: `InfoBlob` a todos os pares (o primeiro que o tem fica em memória 24 h), depois `LerBlob { blob_id,
  offset }` → `BlobDados` (blocos de 40 KB, como as apps) e `ApagarBlob`. "Nenhum par o tem" fica 60 s em
  memória. Perguntas novas: 60 seguidas e 120 por minuto por conta. Anexos e cópias usam no máximo 16 das
  64 perguntas em curso por par.
* Cópia de recuperação (desde 26/11/2026 fica em todos os relays): `BackupPut` é feito no relay da
  conta, que depois a passa aos pares com `ConferirCopia { owner, lookup, generation, at, ttl }` →
  `QueroCopia` (seguem as partes em `GuardarCopia`) ou `Feito` (o par já a tem, com o prazo acertado,
  ou tem algo mais recente). Apagar, apagar a conta e banir: `ApagarCopia { owner, at, conta, prova }`. A `prova`
  (`{ conta, at_ms, sig }`) é a assinatura do dono (secção 11, ponto 6), guardada 30 dias no relay onde ele fez o
  pedido (`{p}:prova:<conta>`, apagada se a conta se voltar a registar). Uma conta registada no par, ou que
  passou dele para outro relay, e a cópia dela só saem com essa prova, e só se a conta se registou
  lá pela última vez antes da hora assinada (`regem`: no disco só o dia, ver secção 11.2); sem ela, a resposta é `Recusado` e fica tudo como estava. A cópia
  de uma conta que não é do par sai como antes. `at`
  é a hora da última alteração (`bkat:<conta>`): ganha a mais recente, uma cópia velha nunca passa por
  cima de uma nova nem volta depois de apagada. O que falta enviar a cada par fica numa lista
  (`bksync:<par>`, tentada quando o par liga e de 30 em 30 s). 60 s depois de arrancar e uma vez por
  dia, o relay revê as cópias das suas contas (assim as antigas chegam aos outros). Um relay por
  atualizar ignora estes pedidos e fica tudo na lista. `BackupGet` que não está aqui (ou que não se
  consegue ler) → `LerCopia { lookup, part }` a todos os pares (o que a tem fica em memória 10 min,
  para as outras partes). Só há `BackupNotFound` se todos responderem que não a têm; um par parado ou
  com erro dá erro.
* Bloqueio de acesso: cada relay guarda a última ordem assinada do bloqueio (`{p}:premium_enforce_ordem`) e
  troca-a ao ligar (`OrdemBloqueio { ordem }`, nos dois sentidos). Depois de confirmada com a chave do
  operador, fica a mais recente, sem limite de idade. A um relay por atualizar, que ainda pergunta com
  `Bloqueio { on, at }`, responde-se com o estado daqui; o dele, sem assinatura, não conta.
* Registos: só contagens (`fed_enviadas`, `fed_recebidas`, `fed_pedidos`, `fed_indisponivel`).

### 25.2 Fase 3: vários relays nas apps

* **Lista na build.** O relay principal (`qtRelayUrl`, `qtRelayPin`, `qtRelayName`; iPhone `QT_RELAY_*`) e os
  outros da federação (`qtRelaysOutros` / `QT_RELAYS_OTHERS`: `nome|wss://...|pin`, separados por `;`). Todas
  as chaves fixadas. A app guarda o nome do relay da conta (`relay_home`); sem ele, o principal (todas as contas
  antigas estão lá). Código: `Relays.kt` e `Relays.swift`.
* **Contas novas** (desde a 0.9.69) ficam no relay que responde mais depressa. Ao criar a conta, a app pede ao
  núcleo a ordem (`relay_order_for_new_account`, `ffi/src/relay_choice.rs`): mede só a ligação TCP à porta de
  cada relay da lista (aberta e fechada logo, sem TLS nem pedidos; duas vezes cada um, todos ao mesmo tempo, fica a menor; no
  máximo 2 s no total) e ordena do mais rápido para o mais lento; os que não respondem ficam no fim e, sem
  nenhuma resposta, fica a ordem da lista. Um relay com `RELAY_NOVAS_CONTAS=0` (decisão do operador, por
  exemplo cheio) recusa contas novas com `Error{"relay sem contas novas"}` (`relay_no_new_accounts_reason`) e
  a app passa ao seguinte dessa ordem (`relay_next_for_new_account`). Na recuperação com as 12 palavras a app
  começa no relay guardado (ou no principal) e só mede se receber essa recusa (a conta tem de ser criada de
  novo). Nunca depois: as contas que já existem ficam onde estão e continuam a renovar o registo. Nada disto
  muda no relay nem no protocolo, e nada aparece no ecrã.
* **Conta noutro relay.** O registo de uma conta que vive noutro relay (por exemplo, recuperada com as 12
  palavras num telemóvel novo) dá `Error{"conta noutro relay: <nome>"}` (`relay_elsewhere_name`). Só chega a
  quem prova ser a conta (registo assinado). A app guarda esse relay e volta a ligar-se a ele. A cópia de
  recuperação encontra-se em qualquer relay (25.1). No máximo 4 mudanças por sessão. Uma conta
  recuperada noutro relay, com o dela parado, recebe o mesmo erro em `WaitMessages` e `SendMessage`
  quando o dela voltar, e a app (1.1.0) muda; uma app anterior muda quando for reaberta.
* **Operador.** O operador fala com um relay, que passa as ordens assinadas (secção 21) aos outros tal
  como as recebeu (`Ordem { ordem }`). Banir e premium de uma conta de outro relay vão para o relay
  dela; desbanir, o bloqueio e as listas vão a todos. Sem se saber onde está a conta (um relay em
  baixo), a ordem fica cumprida no relay que a recebeu e tenta-se nos outros. Cada relay confirma a ordem com o seu
  `operator.pub`; um relay sem essa chave recusa todas. Um pedido do operador sem assinatura vindo de um
  par é recusado, menos a contagem de `AdminOnline` (um número). Um relay por atualizar responde
  "pedido desconhecido" e a ferramenta diz que falta atualizá-lo. Uma conta por verificar que está banida
  noutro relay sai deste, e fica por conta do relay que a baniu.
  As denúncias ficam no relay de quem denunciou (o operador lista-as em cada relay).
* **Notificações.** Cada relay precisa de `/etc/qt/fcm.json` e `/etc/qt/apns.json` (a app regista o token no
  relay da conta).

### 25.3 Fase 4: chamadas entre relays

As duas apps usam o relay das chamadas (`qt-call-relay`) **de quem liga**. A oferta (tipo 11, op 1) leva o
nome do relay de quem liga (`[1 n][n nome]`, depois do `pad`) só quando esse relay não é o principal; sem
nome, as duas usam o principal (as ofertas das contas do principal ficam iguais às de antes). Quem atende
procura o nome na sua lista (URL e chave fixada) e entra na mesma sala desse relay das chamadas (salas
anónimas, sem conta). `call_set_relay` (o relay desta conta, quando não é o principal) e `call_relay`
(o relay de uma chamada). Uma app antiga ignora uma oferta com nome.

**Vídeo.** Não depende do relay: vai só pela ligação direta, também entre contas de relays diferentes
(desde a 0.9.53 já não há fichas nem semente partilhada entre relays).

## 26. Comunidade (desde a app 0.9.52)

Ecrã novo nas apps (nas Definições) com todas as pessoas que têm medalha. Cada membro aparece **só
com a foto e a medalha**: sem nome, sem iniciais e sem ID. Ordem: por medalha (Founder, Co-founder,
Dev, …, Legacy, como os números) e, dentro de cada medalha, por ordem de entrada. Sem foto, o
avatar por omissão com a medalha. Código: `core/src/community.rs`, `ffi/src/community.rs`,
`server/examples/comunidade.rs` e o painel do operador (página Comunidade).

- **Quem entra:** quem tem uma medalha válida (todas, incluindo a Troll e a Legacy), sem ter de
  aceitar nada. O operador pode marcar "não mostrar" por membro, no painel. Uma medalha
  retirada (certificado `nenhum` no registo da ferramenta `badge`, ver abaixo) sai na atualização
  seguinte.
- **Envio da foto (app):** a miniatura dos contactos (WebP ou JPEG, até 9 973 bytes) ou "sem foto",
  com o certificado da medalha (106 bytes, §20) e a hora. Conteúdo:
  `[SEALER-COMMUNITY-SUB-v1][certificado][8 enviada_em ms BE][1 tem_foto][foto][32 HMAC]`.
  O HMAC-SHA256 cobre tudo o que vem antes, com a chave HKDF-SHA256(DH(identidade X25519 da conta,
  chave pública das denúncias), sal `SEALER-COMMUNITY`, info `SEALER-COMMUNITY-AUTH-v1` ‖
  identidade ‖ chave das denúncias). Só quem tem a chave privada da identidade do certificado o
  faz; o certificado sozinho (que os contactos recebem) não chega. O conteúdo é selado como uma
  denúncia (§21) para a chave das denúncias. A app envia só quando é preciso: a primeira vez com
  a medalha (ou num telemóvel novo), quando a medalha ou a foto mudam (tirar a foto também) e, sem
  mudanças, no máximo uma vez por semana.
- **Relay, envios:** `CommunitySubmit { sealed }` (base64). Só contas registadas; até 3 por conta e
  por dia (`COMMUNITY_LIMIT`); até 2 000 guardados. Fica `{p}:csub:{id}` = `[8 recebido_em ms]
  [envio]` com TTL de 30 dias, sem o ID de quem enviou (como nas denúncias, o limite por dia
  conta-se só em memória).
- **Operador:** `AdminListCommunity { after }` → `CommunitySubmissions { items, more }`,
  `AdminDeleteCommunity { id }`, `AdminCommunityKeep { hashes }` (até 200; renova 8 dias às fotos
  que já lá estão) → `CommunityMissing { hashes }`, `AdminCommunityPhoto { hash, data }` (o relay
  confere que `hash` = SHA-256 de `data`) e `AdminCommunityPublish { version, index }`. Só a chave
  do operador (os outros recebem "so o operador").
- **Atualização semanal** (painel do operador → Atualizar Comunidade → Publicar lista): a ferramenta
  `comunidade` recolhe os envios dos dois relays, abre-os com a semente do operador e confere o
  certificado (chave do emissor), o HMAC e o registo das medalhas (`<db>.registo`, uma linha JSON
  por medalha entregue, escrito pela ferramenta `badge` desde a 0.9.52). Os recusados são apagados
  logo. Os válidos ficam num estado local cifrado com uma chave derivada da semente do operador
  (`community-state`), nunca na AWS. Depois monta a lista, assina-a com a chave das medalhas,
  cifra-a e envia a mesma lista, com as fotos que faltam, aos dois relays; só então apaga os
  envios tratados. Envia também a lista de medalhas retiradas (secção 20), que é um documento à parte. A mesma foto mantém a mesma foto cifrada (e o mesmo hash) de semana para semana.
- **Índice:** em claro `[1 versão=1][8 número BE][8 criado_em ms BE][2 membros BE]` e, por membro,
  `[1 medalha][1 tem_foto][32 hash da foto se tem_foto]`, já pela ordem da lista; segue-se a
  assinatura Ed25519 (chave das medalhas, `ISSUER_PUBLIC_KEY`) sobre `SEALER-COMMUNITY-INDEX-v1` ‖
  claro. Tudo cifrado com ChaCha20-Poly1305: `[1 versão][12 nonce][cifrado]`, AAD
  `SEALER-COMMUNITY-LIST-v1`, chave `COMMUNITY_KEY` (dentro das apps). Até 1 000 membros.
- **Fotos:** `[1 versão][12 nonce][ChaCha20-Poly1305 da foto]`, AAD `SEALER-COMMUNITY-PHOTO-v1`,
  chave `COMMUNITY_KEY`; identificadas pelo SHA-256 dos bytes cifrados (o índice assinado tem o
  hash: uma foto trocada é recusada).
- **Relay, lista:** `{p}:cver`, `{p}:cindex` e `{p}:cphoto:{hash}`, todos com TTL de 8 dias (uma
  semana e um dia de folga). `CommunityVersion` → `CommunityVersion { version }` (0 = sem lista);
  `CommunityIndex` → `CommunityIndex { version, data }` ou `CommunityNone`; `CommunityPhotos {
  hashes }` (até 20) → `CommunityPhotos { photos }` com as que cabem numa página. Qualquer conta
  autenticada pode ler. Comandos do Redis: só os que o ACL já permitia.
- **Tráfego (app):** nada em segundo plano nem ao arrancar. Ao abrir o ecrã, a app mostra a lista
  guardada e pede só o número; igual ao guardado, nada mais desce. Se mudou, pede o índice, confere
  a assinatura e o número (nunca aceita um número mais baixo), apaga as fotos de quem saiu e pede
  só as fotos que ainda não tem. Tudo fica na base de dados cifrada da app. Sem lista no relay, a
  app mostra a última que guardou.
- **Apps antigas** (até à 0.9.51) não enviam nem pedem nada disto; o relay novo continua a
  responder-lhes como antes.

Testes: `core/src/community.rs`, `ffi/tests/community.rs`, `server/tests/relay_community.rs` e
`server/tests/redis_acl.rs`; no painel do operador, `tests/test_logic.py`.

## 27. Chamadas de grupo (desde a app 0.9.62)

> **Desde a 0.9.70 os grupos não têm chamadas.** Desde a 0.9.71 a chamada de grupo começa numa
> chamada a dois, com "Adicionar à ligação", e tem a sua própria lista de participantes. Corpo do
> tipo 14: `[1 op][16 id da chamada]` e: op 9 convite `[1 flags: bit0 vídeo, bit1 vem da chamada a
> dois][lista]`, op 10 entrei (vazio), op 11 sai (vazio), op 12 adicionado `[lista dos novos]`; lista
> = `[1 n, 1..=5][n x 64 public ID]`. Os ops 4 a 8 (pernas, endereços, câmara, nome) ficam iguais.
> Os ops 1 a 3 (com o id do grupo, 0.9.62 a 0.9.69) são ignorados. O texto abaixo é o da 0.9.62.
>
> **Desde a 0.9.74:** o convite só toca se vier de um contacto meu, como nas chamadas a dois, e toca
> também com a app fechada. Na passagem de uma chamada a dois, a câmara, o microfone e a saída do som
> ficam como estavam, e a chamada no sistema (CallKit, Telecom) continua. O bit0 do convite só diz como
> tocar. Os sinais levam o endereço no relay tirado da lista, por isso quem não se conhece recebe-os.
> Só se envia para um endereço da lista depois de confirmar esse ID (secção 13). Bloquear alguém que
> está na chamada fecha logo a ligação com essa pessoa, e o que ela mandar depois é ignorado.
> Se duas pessoas adicionarem alguém ao mesmo tempo, fica a chamada com o id menor. Um sinal de chamada
> que não saiu em 2 minutos sai da fila.

O que as apps fazem:

* **Até 5 pessoas** de um grupo de conversa, com voz e vídeo, cifradas ponta a ponta como as
  chamadas a dois. Quem liga escolhe chamada de voz ou videochamada, e cada pessoa liga ou desliga a
  sua câmara quando quiser.
* **Convite a todos os membros do grupo:** a chamada toca a quem está com a app aberta.
* **Um nome por chamada** (desde a 0.9.67): cada pessoa pode escolher o nome com que aparece nessa
  chamada, até 32 caracteres. O nome vai cifrado só a quem está na chamada.
* **Entrar depois** (desde a 0.9.65): quem não atendeu, ou saiu, pode voltar a entrar enquanto a
  chamada decorre.
* **Só membros do grupo:** as apps ignoram pedidos de quem não é membro do grupo e de contactos
  bloqueados. Não se entra numa chamada de grupo durante uma chamada a dois.
* **Apps antigas:** uma app que ainda não tem chamadas de grupo mostra "atualiza a app" uma vez por
  chamada.

As limitações estão em [`known-limitations.md`](known-limitations.md) (47).

## Documentos relacionados

- [`threat-model.md`](threat-model.md): modelo de ameaças formal (quem
  é o adversário, o que está protegido e o que **não** está); leitura
  obrigatória antes de avaliar este projeto tecnicamente
- [`../ROADMAP.md`](../ROADMAP.md): o plano, por fases
- [`../CHANGELOG.md`](../CHANGELOG.md): histórico do que já mudou

Ainda por escrever: `architecture-decisions/0001-escolha-x3dh-vs-pqxdh.md`,
`architecture-decisions/0002-uniffi-ffi.md` (registos formais de decisões
de arquitetura; por agora, essas decisões estão documentadas de forma
menos formal ao longo das secções acima).
