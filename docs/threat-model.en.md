# Threat model

[Ler em português →](threat-model.md)

> Translated from the Portuguese version, which is the reference if the two ever differ. It describes what
> the code does today (test release; the text was written up to 0.9.69 and the apps are now on 1.3.0:
> `CHANGELOG.md` lists what changed since), what the tests demonstrate and, with equal weight, what is
> **not** protected.

## 1. Assets

1. **Message content.**
2. **Sender identity** (who sent a specific message).
3. **Private keys**: X25519/Ed25519 identity, signed pre-key, ML-KEM prekey, one-time prekeys, ratchet
   state, Noise static key.
4. **Metadata**: who talks to whom, when, how much (only partly protected).
5. **Session state** (ratchet, envelope deduplication).

## 2. Adversaries

| Adversary | Assumed capabilities |
|---|---|
| **Compromised or curious relay** | Full access to the relay's process, Redis and disk; can log, delay, duplicate, reorder, drop or forge envelopes and bundles. |
| **Another relay in the federation** (curious or compromised) | Receives the peer relay's requests: where an account lives, messages and attachments for its own accounts, bundles and, since 26 November 2026, holds a replica of the (encrypted) recovery backups of the other relay's accounts. It can lie about where an account lives, delay or drop what it is asked for, or delete and replace those replicas. It cannot issue operator orders or delete an account registered on the other relay (those need the operator's or the owner's signature). |
| **Passive network attacker** | Sees all client↔relay and relay↔relay traffic. |
| **Active network attacker** | Injects, replays, reorders, cuts or modifies frames. |
| **Someone who reads the relay's storage** | Full copy of what the relay persists: accounts and waiting messages (SQLCipher, with the key on the same machine), Redis, attachments and recovery backups. |
| **Someone who obtains only one of the relay's account files** | `contas.db`, its daily copy, or `filas.db`, encrypted and without the key. |
| **Someone capturing traffic today (harvest now, decrypt later)** | Stores everything; later has a quantum computer able to run Shor's algorithm. |
| **Someone who obtains a copy of the SQLCipher file** | Encrypted file, without the key. |
| **Someone who obtains the *state* of a session at time T** | Copy of the ratchet state at that moment. |
| *Out of scope* | A fully compromised device; the other participant in the conversation; see §4. |

## 3. What QT protects, and the evidence

Each row gives the mechanism and **the test that demonstrates it** (run with `cargo test --workspace`; the
relay tests need Redis). Test names are in Portuguese, as they appear in the code.

| Threat | Mechanism | Evidence |
|---|---|---|
| Relay reads the content | Double Ratchet; the relay only stores opaque envelopes | `server/tests/two_clients_over_relay.rs` reads the relay's database and checks there is no plaintext |
| Relay learns the sender | Sealed Sender: the sender's identity travels in a box sealed to the recipient; the PQXDH header does **not** contain the identity; the relay does not store the sender (the sender's connection is authenticated, so a malicious relay can link it at that moment) | `ffi/tests/client_flow.rs::sealed_sender_relay_nao_ve_plaintext_nem_remetente`; same test on the relay's database |
| Whoever sees the queue groups the messages of one conversation | Since app 1.4.0 the whole envelope is sealed to the recipient, including the ratchet and session-start headers: two envelopes from the same conversation have nothing in common (with an older app on the other side, only the identity is sealed) | `os_envelopes_nao_dizem_que_sao_da_mesma_conversa`, `envelope_inteiro_so_abre_para_o_destinatario_e_intacto` |
| Relay replaces someone else's bundle | `start_session` checks the bundle against the QT Public ID (identity keys) and the Ed25519 signature, which covers the signed pre-key **and** the ML-KEM key (this stops a relay from removing post-quantum protection by swapping it); ML-KEM keys are validated (size and canonical encoding) | `bundles_invalidos_sao_rejeitados`, `relay_malicioso_nao_pode_substituir_a_chave_mlkem` |
| Relay serves an old bundle of a contact | The date is signed. Refused when older than 90 days, or much older than another one already used with that contact (since 1.4.0) | `bundle_antigo_ou_v3_e_recusado`, `um_relay_nao_consegue_voltar_a_chaves_velhas` |
| Passive attacker reads the traffic | Noise XX (X25519, ChaChaPoly, SHA256) with E2EE on top | `transport/` and `relay_hardening.rs` |
| Active attacker corrupts, replays or reorders transport frames | Noise uses a strict nonce counter: any corrupted, repeated or out-of-order frame makes the relay end the session | `frame_noise_corrompido…`, `frame_noise_repetido…`, `frame_noise_fora_de_ordem…` |
| Reuse of an authentication signature in another session | Relay authentication signs `context ‖ Noise handshake hash` (channel binding) | `assinatura_de_autenticacao_nao_serve_noutra_sessao` |
| User A reads or deletes B's queue, or registers B's bundle | `user_id` authenticated by an Ed25519 signature; the relay only accepts operations on the caller's own `user_id` | `utilizadores_nao_acedem_a_filas_ou_bundles_de_outros` |
| Messages lost when the network drops | *At-least-once* delivery: the relay only deletes after `AckMessages` | `entrega_at_least_once_so_apaga_apos_ack`, `conversa_a_b_pelo_relay_com_quedas_e_reinicios` |
| Messages lost when the relay goes down | The relay only answers "accepted" once the write is on disk (fsync) or the recipient has confirmed receipt | `morto_a_meio_de_envios_tem_la_tudo_o_que_teve_aceite`, `disco_cheio_da_erro_e_nao_perde_nada`, `quem_esta_ligado_recebe_sem_passar_pelo_disco`, `sem_confirmacao_vai_para_a_fila_e_a_atrasada_ainda_vale` |
| The relay hands out the same one-time prekey twice | It is taken and deleted in the same transaction and only leaves after the fsync; when a copy of the database is restored, all of them are dropped | `a_mesma_prekey_pedida_100_vezes_sai_uma`, `a_mudanca_recomeca_de_onde_parou`, `a_copia_diaria_repoe_se_sem_prekeys_e_com_as_contas_apagadas_e_banidas` |
| Copy of one of the relay's account files | SQLCipher with a random 32-byte key that only root can read and that systemd hands to the relay (limits in §4) | `com_a_chave_ou_os_ficheiros_errados_nao_arranca_nem_comeca_outra_base` |
| Envelope replay or duplicates | Persistent deduplication by (ratchet DH key, n) before decrypting, plus single-use message keys | `replay_e_rejeitado_tambem_depois_de_reiniciar`, `message_key_usada_nao_pode_ser_reutilizada` |
| Ciphertext tampering | AEAD (ChaCha20-Poly1305) with the header (DH key, n) as AAD; a failure does not change the state | `ciphertext_alterado_falha_e_nao_estraga_o_estado`, `decrypt_falhado_nao_altera_o_estado` |
| Forged message meant to break the session (DoS) | `RatchetState::decrypt` is transactional; the FFI works on copies from disk | `decrypt_falhado_nao_altera_o_estado`, `cabecalho_forjado_nao_gasta_a_prekey` |
| One-time prekey reused, or consumed by a forger | It is only deleted after the first message authenticates | `prekey_reutilizada_e_rejeitada`, `cabecalho_forjado_nao_gasta_a_prekey` |
| Compromised state exposes past messages | Double Ratchet forward secrecy (message keys deleted after use) | `core/tests/forward_secrecy.rs` |
| Compromised state exposes future messages | Post-compromise security after a new DH step (limits in §4) | `post_compromise_security_cura_apos_novo_passo_dh` |
| Copy of the database file | SQLCipher with a 32-byte binary key from the Android Keystore; no plaintext SQLite header. Message history is stored **only** inside the encrypted database (with `secure_delete`), never in the clear | `storage/tests/storage_extended.rs::texto_das_mensagens_nunca_fica_em_claro_no_ficheiro` |
| Garbage or malformed input | Every network and disk input returns an error (no `unwrap` in network or crypto paths); size limits | `sessao_inexistente_e_lixo_nao_fazem_panic`, `limites_e_validacao_de_entrada`, state fuzzing in `forward_secrecy.rs` |
| Call video goes through the server (the operator sees when and how much video each room sends; cost) | Since 0.9.53 video never goes through the relay; in two-person calls it only uses the direct connection between mutual contacts (the same rule as audio). The call relay never forwards video: it drops it and answers old apps with "no video through the relay" | `call_relay::tests::video_nunca_passa_e_quem_envia_ouve_sem_video`, `call/tests/video_e2e.rs::video_so_pelo_direto_e_nunca_pelo_relay`, `direto_que_cai_pausa_o_video_e_volta` |
| Another server impersonates the relay | The core compares the relay's static key right after the second Noise message; if it is not the expected one, the third message (carrying the client's key) is never sent | `outra_chave_para_antes_da_terceira_mensagem`, `android_so_se_identifica_ao_relay_com_a_chave_esperada` |
| An old session start shows up again | Each PQXDH header opens only one session; its digest is kept for as long as the keys exist, even if the contact is deleted | `um_cabecalho_antigo_nao_troca_a_sessao_atual`, `apagar_o_contacto_nao_esquece_a_sessao_dele` |
| Public ID with one wrong half (invite, group list or call list) | The second half is only used, for reports and sending, after being confirmed with that ID's signed bundle; for a contact, only the ID the person saved counts (since 1.3.0) | `a_segunda_metade_do_id_so_se_usa_depois_de_confirmada`, `para_um_contacto_so_vale_o_id_guardado` |
| An old join request changes the address of one side of a call | Increasing number per room and per side; the relay only accepts one higher than the last | `pedidos_de_entrada_com_numero_so_contam_uma_vez`, `pedido_antigo_so_vale_para_quem_nunca_entrou_com_numero` |
| A stranger ties up the line or uses up data | Call offers only from contacts; attachments are only downloaded from accepted conversations; resending is limited per contact | `quem_nao_e_contacto_nao_toca_nem_ocupa_a_linha`, `ficheiro_a_dois_chega_com_nome_e_tipo`, `reenvio_por_contacto_tem_limite_e_nao_perde_nada` |
| One account invents identities to fill the conversation list | At most 200 unanswered conversations opened by people who are not contacts (since 1.4.0) | `desconhecidos_a_mais_nao_abrem_conversa` |
| What the servers only hold in memory ends up on disk | The services use no swap and leave no core dump files | `deploy/systemd/`, `deploy/aws/setup-ec2.sh` |
| Group members hold different member lists without noticing | Each message carries the list's version and a digest; whoever is behind receives the current one | `quem_ficou_para_tras_recebe_a_lista_atual`, `duas_mudancas_ao_mesmo_tempo_acabam_na_mesma_lista` |
| A group member interferes with messages, the group's id or its version | The group id is bound to its creator; messages with the same id are both kept; large version jumps are refused; whoever left only returns if they accept | `o_id_de_um_grupo_novo_pertence_a_quem_o_criou`, `duas_mensagens_com_o_mesmo_id_ficam_as_duas`, `saltos_grandes_de_versao_sao_recusados`, `quem_saiu_so_volta_se_aceitar` |

### 3.1 Post-quantum security: exactly what is claimed

The session's initial secret is `HKDF-SHA256(0xFF×32 ‖ DH1 ‖ DH2 ‖ DH3 [‖ DH4] ‖ ss_ML-KEM-768)`, with the
handshake transcript in the info (`QT-PQXDH-v2`), and it then feeds the Double Ratchet's root key.

* **Claimed:** *confidentiality of the initial secret against harvest now, decrypt later*. An adversary who
  breaks **only** X25519 (quantum computer) but **not** ML-KEM-768 does not obtain the initial secret; one
  who breaks only ML-KEM but not X25519 does not either. Since the following root and chain keys are derived
  from that secret (later DH outputs are *mixed* into the root key, they do not replace it), the content of
  the session's messages depends on the ML-KEM secret for the whole conversation. Tested: the secret diverges
  if either the classical **or** the post-quantum component is changed (`segredo_depende_do_componente_*`).
* **NOT claimed:**
  * **Post-quantum authentication.** Signatures (Ed25519) and identity DH are classical: a future *active*
    quantum adversary could forge identities (it does not decrypt old traffic).
  * **Post-quantum healing.** *Post-compromise security* rests on X25519; a quantum adversary who obtains the
    state and later breaks X25519 can follow the session.
  * **Sealed Sender** uses X25519: the sender's identity is protected against classical adversaries, **not**
    against quantum harvest now, decrypt later.
  * **The Noise transport is classical.** Only the E2EE (content) is hybrid.
  * ML-KEM uses the `ml-kem 0.2.3` implementation (RustCrypto); we have not verified its constant-time
    guarantees.
  * Since app 0.9.3 (PQXDH v2), the HKDF includes the transcript (all public keys and the KEM ciphertext).
    Sessions started earlier stay on v1.

## 4. What is NOT protected (limitations)

* **Compromised device** (root, malware with memory access, debugging of the app): the storage key, session
  keys and plaintext are in memory; no software defence in Rust solves this. The storage key passes through
  JVM memory at startup.
* **The other participant's endpoint** being compromised, screenshots, screen recordings.
* **Metadata at the relay:** the relay sees the recipient (`to`), the size, the time and the IP address of
  each connection (the relay does **not** log them, but a malicious operator could). Sealed Sender removes the
  sender from the stored envelope, but the sender's connection is authenticated: a malicious operator can link
  the sending account to each envelope at that moment. Nor does it protect against traffic analysis or timing
  correlation.
* **Direct connection in two-person calls** (automatic since 0006, 23 October 2026): between mutual contacts
  who have not blocked each other, from the very first call and without asking, **each side sees the other's
  IP** (public and local, with the port) after answering. The app has no warning and no option to avoid this
  (a project decision). There is no contact verification: the saved ID is trusted to belong to whom one thinks
  it does. If either side does not have the other as a contact, or has blocked them, everything goes through
  the relay; blocking, deleting or removing the contact mid-call returns to the relay at once.
* **Call video (since 0.9.53): direct connection only.** Video never goes through the relay, so the relay does
  not see when or how much video a call has. In two-person calls this carries the direct connection's
  condition: there is video only between mutual contacts (and each sees the other's IP, as with audio).
  Without a direct connection (non-mutual or blocked contact, or a network that does not allow it) the call is
  voice only, through the relay. The anonymous tokens of 0006 are gone (and with them the seed, the record of
  spent tokens in Redis and the key published on the website). Apps 0.9.37 to 0.9.52 still send video and
  token packets to the relay: the relay drops them and only answers with the "no video through the relay"
  notice (18 bytes, at most every 5 s, smaller than the packet received).
* **The relay's account key is on the same machine and the same disk as the accounts** (since 25 December 2026
  accounts and waiting messages live on the relay's disk, in SQLCipher). This protects a file that leaves on
  its own. It does not protect against someone with root on the relay, nor against someone holding a copy of
  the whole disk (a *snapshot*, for example), which carries both. Whoever has them sees which accounts exist,
  the notification tokens, the day (not the hour) each one last opened the app, and how many messages are
  waiting and their sizes; the content stays end-to-end encrypted. What is deleted is also deleted inside the
  files (`secure_delete`, and hourly in the `-wal` files), but the daily copy of `contas.db` keeps for up to a
  day what has already left it.
* **The relay can censor, delay, drop or reorder** (availability is not guaranteed). In the federation, each
  account's home relay can do the same to what reaches it from the other relay.
* **Federation (since 29 October 2026):** closed federation (`/etc/qt/federacao.json`): a `wss://<peer>/fed`
  connection with Noise_XX and the key pinned on both sides, and HAProxy only lets through the IPs on the list.
  What changes:
  * The peer relay learns that someone on the other relay is looking for account X (not who), when a message
    arrives from the other relay for one of its accounts (the sender stays sealed), and which attachments or
    recovery backups it is asked for. The cache "this account is on relay X" is kept only in memory (24 h).
  * The home relay queues what the peer delivers without checking again who sent it: it trusts that the peer
    has already applied the limits. A compromised relay on the list can fill the queues of the other's
    accounts.
  * A relay on the list can claim that an account is its own and divert bundle requests for it. The apps still
    verify the bundle against the ID (see section 3): it cannot impersonate the account, only prevent messages
    from reaching it.
  * **Recovery backups on every relay (since 26 November 2026):** each relay also keeps the encrypted backups
    of the others' accounts, and knows which account each belongs to and when it changed. It gains no access to
    the content (the key is the 12 words). A compromised relay on the list can delete the backups it holds and
    put garbage in their place, on the other relay too (the app cannot open it). With a relay down, a deletion
    only reaches it when it comes back; an operator order fails, and the tool says on which relay it must be
    repeated.
  * **Signed orders and requests (since 24 December 2026):** a relay only obeys an operator order coming from
    the other relay if it carries the operator's signature, within 10 minutes and only once. An account
    registered on a relay, and its backup, are only removed at the other's request with the owner's signature,
    made after registration. Proof of the request is kept for 30 days, for a relay that may be down, and says
    only that the account asked to be deleted and when. The operator's and the badge issuer's keys never leave
    the operator's PC.
  * Both relays belong to the same operator.
* **New account on the fastest relay (since 0.9.69):** when creating the account (and on recovery, when the
  account has to be created again), the app opens and closes a TCP connection to each relay on the list to see
  which answers faster, without TLS or any request. Both relays then see the IP of whoever is creating the
  account at that moment, and nothing about the account.
* **Group calls (since 0.9.62):** up to 5 people from a group, end-to-end encrypted like two-person calls. The
  apps only accept requests from group members and ignore blocked contacts; blocking someone during the call
  closes the connection with that person at once. The name each person picks for the call is free: a group
  member who is not one of your contacts can pick the name of one of your contacts. Limitations in
  `known-limitations.en.md` (47).
* **Spam and abuse:** any registered account can queue messages for any registered `user_id` (limit of 1000
  messages per queue; since 0.9.17 the relay refuses writes from unregistered accounts). Since 0.9.3 there are
  per-account limits (300 envelopes per minute) and a proof of work when creating an account (a few seconds of
  CPU; the relay first checks a light proof, which costs it almost nothing), but an attacker with many machines
  can still create accounts. Since 5 November 2026 there are also byte limits per account and per queue, a cap
  on new accounts per relay and lower limits during each account's first 24 hours (list in `protocol-spec.md`,
  section 11). Since 29 December 2026, until the account is 7 days old, the limits on waiting messages (when
  the space shared by all runs short) and on attachments are lower too, and part of the space is always kept
  for older accounts. With the cap on new accounts reached, there are more places for whoever does a bigger
  proof of work (section 11.1; the apps do it since 1.3.0). There is no contact consent at the relay. Since
  0.9.18 there are reports (encrypted to the operator) and bans by ID; a banned ID can be replaced by a new one.
* **Reports:** the operator reads the messages the reporter chose to send. There is no proof of who wrote them
  (a modified app can make them up), so a report is an indication, not evidence.
* **Recovery key (since 0.9.19):** the 12 words give the whole account to whoever has them (ID, contacts,
  blocked contacts). The relay keeps the encrypted backup (XChaCha20-Poly1305, key derived with Argon2id) and
  sees which account sent it and when. Since 26 November 2026 the backup exists on every relay in the
  federation (one more place it could be taken from, always encrypted).
* **One-time prekeys and bundle validity (since 0.9.3):** the relay hands out one one-time prekey per request
  and the bundle carries a signed date (refused when older than 90 days). Someone requesting bundles in bulk
  can exhaust another person's one-time prekeys (the per-account limit slows this down); without them PQXDH is
  still valid.
* **Storage rollback:** restoring an old copy of the SQLCipher file moves the ratchet back (reopening windows
  for replay and old keys). SQLCipher protects the confidentiality and integrity of the pages, not their
  *freshness*.
* **Ratchet:** skipped message keys stay in the state until used (stealing the state at that moment exposes
  them); at most 1000 per chain and 2000 in total. (Late messages from the previous DH chain are no longer
  lost: the header carries `PN`.)
* **Size:** maximum plaintext of 10,000 bytes per text message (a limit of the Noise + JSON framing). Images
  and GIFs up to 25 MiB are encrypted per file, with a rounded size; the relay sees the approximate size and
  who uploads and downloads each file (see `known-limitations.en.md`, 36).
* **Partial zeroisation:** identity, prekey and session keys (including those of skipped messages), call keys,
  the 12 words, the initial secret and the storage key are wiped from memory in the paths QT controls
  (`limpeza_memoria` tests in `core/` and `storage/`, which inspect the freed memory blocks). Internal copies in
  dependencies (such as the Noise key inside `snow`), SQLite, the JVM and iOS are not guaranteed to be wiped.
* **Groups created up to 1.1.x** do not have their id bound to their creator: they keep working under the old
  rules. In new groups, if the creator has left and the invite comes from another administrator, that
  administrator's word is what counts.
* **Relay with old apps:** while the relay accepts requests from apps up to 1.1.x, call sides joining without a
  number and registrations without a light proof have only the earlier protections.
* **Incomplete session reset:** a new, authentic session is adopted automatically (crossed sessions, a contact
  who deleted and wrote again), but one case is missing: when the person who deleted the contact receives first
  (see `known-limitations.en.md`, 10). Reinstalling the app creates a new identity.
* **Community (0.9.52):** the list (index and photos) is encrypted with a key shipped inside the apps
  (`COMMUNITY_KEY`). It protects the list in AWS storage and from people who do not have Sealer, but **not from
  whoever installs the app**: anyone with the app (or with the key taken from it) can see the photos and badges
  of people who have a badge. This is accepted (a project decision): the list shows only photo and badge, with
  no name or ID, which is what any user sees on screen. Authenticity does not depend on this key: the index is
  signed with the badge key, which never leaves the operator's PC. The relay sees the list's number, when each
  account asks for it and how many photos it requests, and which accounts sent a photo (only at that moment and
  in the day's count, in memory). Someone who uses the same profile photo for contacts and in the Community can
  be recognised by a contact who already knows it; for that reason only people with a badge are included, and
  they are told outside the app.
* **Out-of-band identity verification:** the QT Public ID has to be exchanged over an authentic channel (in
  person, the QR code solves this). The apps show a 60-digit *safety number* to compare over another channel,
  but nobody is forced to do it.
* **`ws://` only in local tests** (debug builds). Release builds only accept `wss://`; Noise protects the
  content and TLS avoids exposing the Noise pattern.
* **No side-channel analysis and no continuous fuzzing.** There has been fuzzing with `cargo-fuzz` since 0.9.17
  (5 targets, run by hand); the invalid-input and property-based tests are in section 3.
* **Legacy:** the FFI's `legacy-api` feature exposes private keys and states as bytes. It must never be enabled
  in the Android build (the bindings script fails if it shows up in the Kotlin).

## 5. Trust model per component

| Component | Trusted to… | Not trusted to… |
|---|---|---|
| Rust `core` (+ dependencies) | Do all the cryptography | - |
| Android Keystore / iPhone Secure Enclave | Protect the key that encrypts storage | Resist a compromised device |
| Operator (key for reports and bans) | Read reports, ban and issue badges | Read any other messages (there is no way to) |
| Relay (with its databases on disk and Redis) | Deliver what it receives, whenever it chooses | Confidentiality, authenticity of bundles, ordering, availability |
| Peer relay in the federation | Deliver to its accounts what the other relay passes on; say where each account lives; pass on signed orders | Confidentiality, who sends, authenticity of bundles, unsigned operator orders, deleting the other relay's accounts |
| Call relay | Forward voice for anonymous rooms (never video) | Know which account a room belongs to (there is no way to) |
| Network | Nothing | Everything |
| Kotlin and Swift apps | Move bytes, UI, life cycle, preparing images before encryption | Any cryptography (forbidden) |

## 6. Internal security review

* Looked for: hard-coded passwords, keys or secrets (none), RNG (only `OsRng`), `unwrap`/`expect`/`panic` in
  network and crypto paths (removed from `core`, `storage`, `server`, `ffi`, `transport`; `expect` remains only
  in the demo and CLI binaries), logging of plaintext or keys (none; the relay no longer logs IP addresses and
  hides credentials in the Redis URL), nonce reuse (random 96-bit AEAD nonces under single-use message keys;
  a new ephemeral for each sealed envelope), downgrade (the high-level API only accepts PQXDH; the fixed-format
  bundle does not allow the ML-KEM key to be removed), serialisation (parsers with size checks; truncation and
  bit-flip tests).
* Fixed: PQXDH bundle with the ML-KEM key outside the signature (a relay could remove post-quantum protection),
  relay without authentication, destructive delivery, non-transactional `decrypt`, SQLCipher depending on the
  system (unusable on Android), legacy API exposing keys, permissions of the relay's Noise key.
* **Not** done: formal review, constant-time analysis, prolonged fuzzing, manual review of dependencies (CI runs
  `cargo audit`).
