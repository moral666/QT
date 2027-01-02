# Modelo de Ameaças

[Read this in English →](threat-model.en.md)

> Descreve o que o código faz hoje (versão de testes; o texto foi escrito até à 0.9.69 e as apps
> estão agora na 1.3.0: o `CHANGELOG.md` diz o que mudou depois), o que
> os testes demonstram e, com igual peso, o que **não** está protegido.

## 1. Ativos

1. **Conteúdo das mensagens.**
2. **Identidade do remetente** (quem enviou uma mensagem concreta).
3. **Chaves privadas**: identidade X25519/Ed25519, signed pre-key, prekey
   ML-KEM, one-time prekeys, estado do ratchet, chave estática Noise.
4. **Metadados**: quem fala com quem, quando, quanto (proteção só parcial).
5. **Estado de sessão** (ratchet, deduplicação de envelopes).

## 2. Adversários

| Adversário | Capacidades assumidas |
|---|---|
| **Relay comprometido / curioso** | Acesso total ao processo, ao Redis e ao disco do relay; pode registar, atrasar, duplicar, reordenar, descartar ou fabricar envelopes e bundles. |
| **Outro relay da federação** (curioso ou comprometido) | Recebe os pedidos do relay par: onde está uma conta, mensagens e anexos para as contas dele, bundles e, desde 26/11/2026, guarda uma réplica das cópias de recuperação (cifradas) das contas do outro. Pode mentir sobre onde está uma conta, atrasar ou descartar o que lhe pedem, ou apagar e substituir essas réplicas. Não consegue dar ordens de operador nem apagar uma conta registada no outro relay (precisam da assinatura do operador ou do dono). |
| **Atacante passivo na rede** | Vê todo o tráfego cliente↔relay e relay↔relay. |
| **Atacante ativo na rede** | Injeta, repete, reordena, corta ou modifica frames. |
| **Quem lê o armazenamento do relay** | Cópia total do que o relay persiste: as contas e as mensagens à espera (SQLCipher, com a chave na mesma máquina), o Redis, os anexos e as cópias de recuperação. |
| **Quem obtém só um dos ficheiros das contas do relay** | `contas.db`, a cópia diária dele ou `filas.db`, cifrados e sem a chave. |
| **Quem captura tráfego hoje (harvest-now-decrypt-later)** | Guarda tudo; mais tarde tem um computador quântico capaz de correr Shor. |
| **Quem obtém uma cópia do ficheiro SQLCipher** | Ficheiro cifrado, sem a chave. |
| **Quem obtém o *estado* de uma sessão num instante T** | Cópia do estado do ratchet nesse momento. |
| *Fora de âmbito* | Dispositivo totalmente comprometido; o outro participante da conversa; ver §4. |

## 3. O que o QT protege, e a evidência

Cada linha indica o mecanismo e **o teste que o demonstra** (corre com
`cargo test --workspace`; os testes de relay precisam de Redis).

| Ameaça | Mecanismo | Evidência |
|---|---|---|
| Relay lê o conteúdo | Double Ratchet; o relay só guarda envelopes opacos | `server/tests/two_clients_over_relay.rs` lê a base do relay e verifica que não há plaintext |
| Relay descobre o remetente | Sealed Sender: identidade do remetente numa caixa selada para o destinatário; o cabeçalho PQXDH **não** contém a identidade; o relay não guarda o remetente (a ligação de quem envia é autenticada, por isso um relay mal-intencionado pode associá-la no momento) | `ffi/tests/client_flow.rs::sealed_sender_relay_nao_ve_plaintext_nem_remetente`; mesmo teste na base do relay |
| Quem vê a fila junta as mensagens da mesma conversa | Desde a app 1.4.0 o envelope inteiro vai fechado para o destinatário, com os cabeçalhos do ratchet e do início de sessão: dois envelopes da mesma conversa não têm nada em comum (com uma app anterior do outro lado, só a identidade vai fechada) | `os_envelopes_nao_dizem_que_sao_da_mesma_conversa`, `envelope_inteiro_so_abre_para_o_destinatario_e_intacto` |
| Relay substitui o bundle de outra pessoa | `start_session` verifica o bundle contra o QT Public ID (chaves de identidade) e a assinatura Ed25519, que cobre a signed pre-key **e** a chave ML-KEM (impede um relay de anular a proteção pós-quântica trocando-a); chaves ML-KEM validadas (tamanho e codificação canónica) | `bundles_invalidos_sao_rejeitados`, `relay_malicioso_nao_pode_substituir_a_chave_mlkem` |
| Relay serve um bundle antigo de um contacto | A data está assinada. Recusado com mais de 90 dias, ou bem mais antigo do que outro já usado com esse contacto (desde a 1.4.0) | `bundle_antigo_ou_v3_e_recusado`, `um_relay_nao_consegue_voltar_a_chaves_velhas` |
| Atacante passivo lê o tráfego | Noise XX (X25519, ChaChaPoly, SHA256) + E2EE por cima | `transport/` e `relay_hardening.rs` |
| Atacante ativo corrompe, repete ou reordena frames de transporte | O Noise tem contador de nonce estrito: qualquer frame corrompido/repetido/fora de ordem faz o relay encerrar a sessão | `frame_noise_corrompido…`, `frame_noise_repetido…`, `frame_noise_fora_de_ordem…` |
| Reutilização de uma assinatura de autenticação noutra sessão | A autenticação do relay assina `contexto ‖ hash do handshake Noise` (channel binding) | `assinatura_de_autenticacao_nao_serve_noutra_sessao` |
| Utilizador A lê/apaga a fila de B ou regista o bundle de B | `user_id` autenticado por assinatura Ed25519; o relay só aceita operações sobre o próprio `user_id` | `utilizadores_nao_acedem_a_filas_ou_bundles_de_outros` |
| Perda de mensagens por queda de rede | Entrega *at-least-once*: o relay só apaga após `AckMessages` | `entrega_at_least_once_so_apaga_apos_ack`, `conversa_a_b_pelo_relay_com_quedas_e_reinicios` |
| Perda de mensagens por o relay ir abaixo | O relay só responde "aceite" depois de a escrita estar no disco (fsync) ou de o destinatário confirmar que a recebeu | `morto_a_meio_de_envios_tem_la_tudo_o_que_teve_aceite`, `disco_cheio_da_erro_e_nao_perde_nada`, `quem_esta_ligado_recebe_sem_passar_pelo_disco`, `sem_confirmacao_vai_para_a_fila_e_a_atrasada_ainda_vale` |
| A mesma one-time prekey entregue duas vezes pelo relay | É tirada e apagada na mesma transação, e só sai depois do fsync; ao repor uma cópia da base, saem todas | `a_mesma_prekey_pedida_100_vezes_sai_uma`, `a_mudanca_recomeca_de_onde_parou`, `a_copia_diaria_repoe_se_sem_prekeys_e_com_as_contas_apagadas_e_banidas` |
| Cópia de um ficheiro das contas do relay | SQLCipher com uma chave aleatória de 32 bytes, que só o root lê e que o systemd entrega ao relay (limites em §4) | `com_a_chave_ou_os_ficheiros_errados_nao_arranca_nem_comeca_outra_base` |
| Replay / duplicados de envelopes | Deduplicação persistente por (chave DH do ratchet, n) antes de decifrar + chaves de mensagem de uso único | `replay_e_rejeitado_tambem_depois_de_reiniciar`, `message_key_usada_nao_pode_ser_reutilizada` |
| Manipulação de ciphertext | AEAD (ChaCha20-Poly1305) com o cabeçalho (chave DH, n) como AAD; falha não altera o estado | `ciphertext_alterado_falha_e_nao_estraga_o_estado`, `decrypt_falhado_nao_altera_o_estado` |
| Mensagem forjada para quebrar a sessão (DoS) | `RatchetState::decrypt` é transacional; a FFI trabalha sobre cópias do disco | `decrypt_falhado_nao_altera_o_estado`, `cabecalho_forjado_nao_gasta_a_prekey` |
| One-time prekey reutilizada / consumida por um forjador | Só é apagada depois de a 1.ª mensagem autenticar | `prekey_reutilizada_e_rejeitada`, `cabecalho_forjado_nao_gasta_a_prekey` |
| Estado comprometido expõe mensagens passadas | Forward secrecy do Double Ratchet (chaves de mensagem apagadas após uso) | `core/tests/forward_secrecy.rs` |
| Estado comprometido expõe mensagens futuras | Post-compromise security após um novo passo DH (limites em §4) | `post_compromise_security_cura_apos_novo_passo_dh` |
| Cópia do ficheiro da base de dados | SQLCipher com chave binária de 32 bytes vinda do Android Keystore; sem cabeçalho SQLite em claro. O histórico de mensagens é guardado **só** dentro da base cifrada (com `secure_delete`), nunca em claro | `storage/tests/storage_extended.rs::texto_das_mensagens_nunca_fica_em_claro_no_ficheiro` |
| Lixo / entradas malformadas | Todas as entradas de rede e disco devolvem erro (sem `unwrap` em caminhos de rede/cripto); limites de tamanho | `sessao_inexistente_e_lixo_nao_fazem_panic`, `limites_e_validacao_de_entrada`, fuzz do estado em `forward_secrecy.rs` |
| Vídeo das chamadas passa pelo servidor (o operador vê quando e quanto vídeo cada sala envia; custo) | Desde a 0.9.53 o vídeo nunca passa pelo relay; nas chamadas a dois só vai pela ligação direta entre contactos mútuos (a mesma regra do áudio). O relay das chamadas nunca encaminha vídeo: deita-o fora e responde "sem vídeo pelo relay" às apps antigas | `call_relay::tests::video_nunca_passa_e_quem_envia_ouve_sem_video`, `call/tests/video_e2e.rs::video_so_pelo_direto_e_nunca_pelo_relay`, `direto_que_cai_pausa_o_video_e_volta` |
| Outro servidor faz-se passar pelo relay | A chave estática do relay é comparada no núcleo logo a seguir à 2.ª mensagem do Noise; se não for a esperada, a 3.ª (com a chave do cliente) não sai | `outra_chave_para_antes_da_terceira_mensagem`, `android_so_se_identifica_ao_relay_com_a_chave_esperada` |
| Início de sessão antigo volta a aparecer | Cada cabeçalho PQXDH só abre uma sessão; o resumo fica enquanto as chaves existirem, mesmo com o contacto apagado | `um_cabecalho_antigo_nao_troca_a_sessao_atual`, `apagar_o_contacto_nao_esquece_a_sessao_dele` |
| Public ID com uma metade errada (convite, lista de grupo ou de chamada) | A segunda metade só se usa, em denúncias e envios, depois de confirmada com o bundle assinado desse ID; para um contacto, só vale o ID que a pessoa guardou (desde a 1.3.0) | `a_segunda_metade_do_id_so_se_usa_depois_de_confirmada`, `para_um_contacto_so_vale_o_id_guardado` |
| Pedido de entrada antigo muda o endereço de um lado da chamada | Número crescente por sala e por lado; o relay só aceita um maior do que o último | `pedidos_de_entrada_com_numero_so_contam_uma_vez`, `pedido_antigo_so_vale_para_quem_nunca_entrou_com_numero` |
| Desconhecido ocupa a linha ou gasta dados | Ofertas de chamada só de contactos; anexos só se descarregam de conversas aceites; reenvio com limite por contacto | `quem_nao_e_contacto_nao_toca_nem_ocupa_a_linha`, `ficheiro_a_dois_chega_com_nome_e_tipo`, `reenvio_por_contacto_tem_limite_e_nao_perde_nada` |
| Uma conta inventa identidades para encher a lista de conversas | No máximo 200 conversas por responder abertas por quem não é contacto (desde a 1.4.0) | `desconhecidos_a_mais_nao_abrem_conversa` |
| O que os servidores só têm em memória acaba no disco | Os serviços não usam swap nem deixam ficheiros de core dump | `deploy/systemd/`, `deploy/aws/setup-ec2.sh` |
| Membros de um grupo com listas diferentes sem darem por isso | Cada mensagem leva a versão e um resumo da lista; quem está atrasado recebe a atual | `quem_ficou_para_tras_recebe_a_lista_atual`, `duas_mudancas_ao_mesmo_tempo_acabam_na_mesma_lista` |
| Membro de um grupo interfere com mensagens, id ou versão do grupo | Id do grupo ligado a quem o criou; mensagens com o mesmo id ficam as duas; saltos grandes de versão recusados; quem saiu só volta se aceitar | `o_id_de_um_grupo_novo_pertence_a_quem_o_criou`, `duas_mensagens_com_o_mesmo_id_ficam_as_duas`, `saltos_grandes_de_versao_sao_recusados`, `quem_saiu_so_volta_se_aceitar` |

### 3.1 Segurança pós-quântica: o que exatamente se afirma

O segredo inicial da sessão é
`HKDF-SHA256(0xFF×32 ‖ DH1 ‖ DH2 ‖ DH3 [‖ DH4] ‖ ss_ML-KEM-768)`, com a transcrição do
aperto de mão no info (`QT-PQXDH-v2`), e depois alimenta a root key do Double Ratchet.

* **Afirmado:** *confidencialidade do segredo inicial contra harvest-now-
  decrypt-later*. Um adversário que quebre **só** X25519 (computador
  quântico) mas **não** ML-KEM-768 não obtém o segredo inicial; um que quebre
  só ML-KEM mas não X25519 também não. Como as root/chain keys seguintes são
  derivadas desse segredo (as saídas DH posteriores são *misturadas* na root
  key, não a substituem), o conteúdo das mensagens da sessão depende do
  segredo ML-KEM durante toda a conversa. Testado: o segredo diverge se o
  componente clássico **ou** o pós-quântico for alterado
  (`segredo_depende_do_componente_*`).
* **NÃO afirmado:**
  * **Autenticação pós-quântica.** Assinaturas (Ed25519) e DH de identidade
    são clássicos: um adversário quântico *ativo* no futuro poderia falsificar
    identidades (não decifra o tráfego antigo).
  * **Cura pós-quântica.** O *post-compromise security* assenta em X25519; um
    adversário quântico que obtenha o estado e depois quebre X25519 pode
    acompanhar a sessão.
  * **Sealed Sender** usa X25519: a identidade do remetente protege-se contra
    adversários clássicos, **não** contra harvest-now-decrypt-later quântico.
  * **O transporte Noise é clássico.** Só o E2EE (conteúdo) é híbrido.
  * ML-KEM usa a implementação `ml-kem 0.2.3` (RustCrypto); as garantias de
    tempo constante não foram verificadas por nós.
  * Desde a app 0.9.3 (PQXDH v2) o HKDF inclui a transcrição (todas as chaves
    públicas e o ciphertext KEM). Sessões iniciadas antes continuam com o v1.

## 4. O que NÃO está protegido (limitações)

* **Dispositivo comprometido** (root, malware com acesso à memória, depuração
  da app): a chave do storage, as chaves de sessão e o plaintext estão em
  memória; nenhuma defesa de software no Rust resolve isto. A chave do storage
  passa pela memória da JVM no arranque.
* **Endpoint do outro participante** comprometido, screenshots, capturas.
* **Metadados no relay:** o relay vê o destinatário (`to`), o tamanho, o
  instante e o endereço IP de cada ligação (o relay **não** os regista, mas um
  operador mal-intencionado pode). Sealed Sender tira o remetente do envelope guardado, mas
  a ligação de quem envia é autenticada: um operador mal-intencionado pode associar
  a conta que envia a cada envelope no momento. Também não protege contra análise de
  tráfego/correlação temporal.
* **Ligação direta nas chamadas a dois** (automática desde o 0006, 23/10/2026): entre contactos mútuos e
  não bloqueados, já na primeira chamada e sem perguntar nada, **cada lado vê o IP do outro**
  (público e locais, com a porta), depois de atender. A app não tem janela de aviso nem opção para
  o evitar, por decisão de desenho. Não há verificação de contactos: confia-se que o ID guardado é de
  quem se pensa. Se um dos lados não tiver o outro nos contactos, ou o bloqueou, tudo passa pelo
  relay; bloquear, apagar ou tirar dos contactos a meio volta logo ao relay.
* **Vídeo das chamadas (desde a 0.9.53): só pela ligação direta.** O vídeo nunca passa pelo relay,
  por isso o relay não vê quando nem quanto vídeo há numa chamada. Nas chamadas a dois, isso tem a
  condição da ligação direta: só há vídeo entre contactos mútuos (e cada um vê o IP do outro, como no áudio). Sem direto (contacto
  não mútuo ou bloqueado, rede que não deixa) a chamada fica só com voz pelo relay. As fichas
  anónimas do 0006 saíram (e com elas a semente, o registo das fichas gastas no Redis e a chave
  publicada no site). As apps 0.9.37 a 0.9.52 ainda enviam vídeo e pacotes das fichas ao relay: o
  relay deita-os fora e responde só com o aviso "sem vídeo pelo relay" (18 bytes, de 5 em 5 s no
  máximo, menor do que o pacote recebido).
* **A chave das contas do relay está na mesma máquina e no mesmo disco que elas** (desde 25/12/2026 as
  contas e as mensagens à espera ficam no disco do relay, em SQLCipher). Isto protege um ficheiro que
  saia sozinho de lá. Não protege de quem tenha root no relay, nem de quem fique com uma cópia do disco
  inteiro (um *snapshot*, por exemplo), que leva as duas coisas. Quem as tiver vê que contas existem, os
  tokens das notificações, o dia (não a hora) em que cada uma abriu a app pela última vez, e quantas
  mensagens tem à espera, de que tamanho; o conteúdo continua cifrado de ponta a ponta. O que se apaga é apagado também dentro dos ficheiros (`secure_delete`, e
  de hora a hora nos `-wal`), mas a cópia diária do `contas.db` guarda até um dia o que já saiu dele.
* **O relay pode censurar, atrasar, descartar ou reordenar** (disponibilidade
  não é garantida). Na federação, o relay de casa de cada conta pode fazer o mesmo ao que lhe chega do
  outro relay.
* **Federação (desde 29/10/2026):** federação fechada (`/etc/qt/federacao.json`): ligação `wss://<par>/fed`
  com Noise_XX e a chave fixada dos dois lados, e o HAProxy só deixa passar os IPs da lista. O que muda:
  * O relay par fica a saber que alguém do outro relay procura a conta X (não quem), quando chega uma
    mensagem do outro relay para uma conta sua (o remetente continua selado) e que anexos ou cópias de
    recuperação lhe pedem. A cache "a conta está no relay X" fica só em memória (24 h).
  * O relay de casa põe na fila o que o par entrega sem voltar a verificar quem envia: confia que o par
    já aplicou os limites. Um relay da lista comprometido pode encher as filas das contas do outro.
  * Um relay da lista pode dizer que uma conta é sua e desviar os pedidos de bundle dessa conta. As
    apps continuam a verificar o bundle contra o ID (ver secção 3): não consegue fingir ser a conta, só
    impedir que lhe cheguem mensagens.
  * **Cópias de recuperação em todos os relays (desde 26/11/2026):** cada relay guarda também as
    cópias cifradas das contas dos outros, e sabe a que conta pertence cada uma e quando mudou. Não
    ganha acesso ao conteúdo (a chave são as 12 palavras). Um relay da lista comprometido pode apagar
    as cópias que guarda e pôr lixo no lugar delas, também no outro relay (a app não consegue abrir).
    Com um relay parado, um apagar só lá chega quando ele voltar; uma ordem do operador falha e a
    ferramenta diz em que relay falta repeti-la.
  * **Ordens e pedidos assinados (desde 24/12/2026):** um relay só cumpre uma ordem do operador vinda do
    outro com a assinatura dele, dentro de 10 minutos e uma só vez. Uma conta registada num relay, e a
    cópia dela, só saem a pedido do outro com a assinatura do dono, feita depois do registo. A prova do pedido
    fica guardada 30 dias, para o relay que estiver parado, e diz só que aquela conta pediu para ser apagada
    e quando. As chaves do operador e do emissor das medalhas nunca saem do PC do operador.
  * Os dois relays são do mesmo operador.
* **Conta nova no relay mais rápido (desde a 0.9.69):** ao criar a conta (e na recuperação, quando a
  conta tem de ser criada de novo), a app abre e fecha uma ligação TCP a cada relay da lista para ver
  qual responde mais depressa, sem TLS nem nenhum pedido. Os dois relays ficam a ver o IP de quem cria
  a conta nesse momento, sem nada da conta.
* **Chamadas de grupo (desde a 0.9.62):** até 5 pessoas de um grupo, cifradas ponta a ponta como as
  chamadas a dois. As apps só aceitam pedidos de membros do grupo e ignoram os contactos bloqueados;
  bloquear alguém durante a chamada fecha logo a ligação com essa pessoa.
  O nome que cada pessoa escolhe para a chamada é livre: um membro do grupo que não está nos teus
  contactos pode escolher o nome de um contacto teu. Limitações em `known-limitations.md` (47).
* **Spam / abuso:** qualquer conta registada pode enfileirar mensagens para
  qualquer `user_id` registado (limite de 1000 mensagens por fila; desde a 0.9.17
  o relay recusa escritas de contas sem registo). Desde a 0.9.3 há limites por
  conta (300 envelopes por minuto) e uma prova de trabalho ao criar conta (alguns
  segundos de CPU; o relay verifica primeiro uma prova leve, que quase não lhe custa), mas um atacante com muitas máquinas continua a conseguir criar
  contas. Desde 5/11/2026 há também limites em bytes por conta e por fila, um teto de
  contas novas por relay e limites mais baixos nas primeiras 24 horas de cada conta
  (lista em `protocol-spec.md`, secção 11). Desde 29/12/2026, até aos 7 dias da conta, são também mais baixos os
  das mensagens à espera (quando o espaço de todas aperta) e os dos anexos, e parte do espaço fica sempre para as
  contas mais antigas. Com o teto de contas novas cheio, há mais lugares para quem
  fizer uma prova de trabalho maior (secção 11.1; as apps fazem-na desde a 1.3.0). Não há consentimento de contacto no relay. Desde a 0.9.18 há denúncias
  (cifradas para o operador) e banimentos por ID; um ID banido pode ser trocado
  por outro novo.
* **Denúncias:** o operador lê as mensagens que quem denuncia escolheu enviar. Não
  há prova de autoria dessas mensagens (uma app alterada pode inventá-las), por
  isso uma denúncia é um indício, não uma prova.
* **Chave de recuperação (desde a 0.9.19):** as 12 palavras dão a conta inteira a
  quem as tiver (ID, contactos, bloqueados). O relay guarda a cópia cifrada
  (XChaCha20-Poly1305, chave por Argon2id) e vê que conta a enviou e quando. Desde 26/11/2026 a
  cópia existe em todos os relays da federação (mais um sítio de onde pode ser levada, sempre cifrada).
* **One-time prekeys e validade dos bundles (desde a 0.9.3):** o relay entrega uma
  one-time prekey por pedido e o bundle tem data assinada (recusado com mais de 90
  dias). Quem pede bundles em massa pode esgotar as one-time prekeys de alguém (o
  limite por conta atrasa isto); sem elas o PQXDH continua válido.
* **Rollback do armazenamento:** quem restaurar uma cópia antiga do ficheiro
  SQLCipher faz o ratchet recuar (reabrindo janelas de replay/chaves antigas).
  O SQLCipher protege confidencialidade e integridade das páginas, não a
  *frescura*.
* **Ratchet:** chaves de mensagens puladas ficam no estado até serem usadas
  (o roubo do estado nesse momento expõe-nas); no máximo 1000 por cadeia e
  2000 no total. (As mensagens atrasadas da cadeia DH anterior já não se
  perdem: o cabeçalho leva `PN`.)
* **Tamanho:** plaintext máximo de 10 000 bytes por mensagem de texto (limite
  do enquadramento Noise + JSON). Imagens e GIFs até 25 MiB vão cifrados por
  ficheiro, com o tamanho arredondado; o relay vê o tamanho aproximado e quem
  envia e descarrega cada ficheiro (ver `known-limitations.md`, 36).
* **Zeroização parcial:** as chaves de identidade, das prekeys, das sessões (incluindo
  as das mensagens puladas), das chamadas, as 12 palavras, o segredo inicial e a chave de storage
  são limpos da memória nos caminhos controlados pelo QT (testes `limpeza_memoria` em `core/` e
  `storage/`, que veem os blocos de memória libertados). As cópias internas das dependências (por
  exemplo a da chave Noise dentro do `snow`), do SQLite, da JVM e do iOS não são garantidamente
  limpas.
* **Grupos criados até à 1.1.x** não têm o id ligado a quem os criou: continuam a funcionar com as
  regras antigas. Nos novos, se quem criou já saiu e o convite vem de outro administrador, vale a
  palavra desse administrador.
* **Relay com apps antigas:** enquanto o relay aceitar pedidos das apps até à 1.1.x, os lados que
  entram numa chamada sem número e os registos sem prova leve têm só as proteções anteriores.
* **Reinício de sessão incompleto:** uma sessão nova e autêntica é adotada
  automaticamente (sessões cruzadas, contacto que apagou e voltou a
  escrever), mas falta o caso em que quem apagou o contacto recebe primeiro
  (ver `known-limitations.md`, 10). Uma reinstalação da app gera uma
  identidade nova.
* **Comunidade (0.9.52):** a lista (índice e fotos) é cifrada com uma chave que vai dentro das
  apps (`COMMUNITY_KEY`). Protege a lista no armazenamento da AWS e de quem não tem o Sealer, mas
  **não de quem instala a app**: qualquer pessoa com a app (ou com a chave tirada dela) pode ver
  as fotos e as medalhas de quem tem medalha. Isto está aceite: a lista mostra
  só foto e medalha, sem nome nem ID, e é o mesmo que qualquer utilizador vê no ecrã. A
  autenticidade não depende desta chave: o índice é assinado com a chave das medalhas, que nunca
  sai do PC do operador. O relay vê o número da lista, quando cada conta a pede e quantas fotos
  pede, e que contas enviaram uma foto (só no momento e na contagem do dia, em memória).
  Quem tem uma foto de perfil igual nos contactos e na Comunidade pode ser reconhecido por um
  contacto que já a conhece; por isso entram só pessoas com medalha, avisadas fora da app.
* **Verificação de identidade fora de banda:** o QT Public ID tem de ser
  trocado por um canal autêntico (pessoalmente, o código QR resolve isto). As
  apps mostram um *safety number* de 60 dígitos para comparar por outro
  canal, mas ninguém é obrigado a fazê-lo.
* **`ws://` só em testes locais** (builds de debug). As builds de release só
  aceitam `wss://`; o Noise protege o conteúdo e o TLS evita expor o padrão
  Noise.
* **Sem análise de canais laterais nem fuzzing contínuo.** Há fuzzing com
  `cargo-fuzz` desde a 0.9.17 (5 alvos, corrido à mão); os testes de entradas
  inválidas e por propriedades estão na secção 3.
* **Legacy:** a feature `legacy-api` da FFI expõe chaves privadas e estados
  em bytes. Nunca deve ser ativada na build Android (o script de bindings
  falha se aparecer no Kotlin).

## 5. Modelo de confiança por componente

| Componente | Confiado para… | Não confiado para… |
|---|---|---|
| Rust `core` (+ dependências) | Toda a criptografia | - |
| Android Keystore / Secure Enclave do iPhone | Proteger a chave que cifra o storage | Resistir a um dispositivo comprometido |
| Operador (chave das denúncias e dos banimentos) | Ler as denúncias, banir e emitir medalhas | Ler outras mensagens (não tem como) |
| Relay (com as bases do disco e o Redis) | Entregar o que recebe, quando quiser | Confidencialidade, autenticidade de bundles, ordem, disponibilidade |
| Relay par da federação | Entregar às suas contas o que o outro relay lhe passa; dizer onde está cada conta; passar as ordens assinadas | Confidencialidade, quem envia, autenticidade de bundles, ordens do operador sem assinatura, apagar contas do outro relay |
| Relay das chamadas | Encaminhar a voz de salas anónimas (nunca vídeo) | Saber de que conta é uma sala (não tem como) |
| Rede | Nada | Tudo |
| Apps Kotlin e Swift | Mover bytes, UI, ciclo de vida, preparar imagens antes de as cifrar | Qualquer criptografia (proibido) |

## 6. Revisão de segurança interna

* Procuradas: passwords/chaves/segredos fixos (nenhum), RNG (só `OsRng`),
  `unwrap`/`expect`/`panic` em rede/cripto (removidos de `core`, `storage`,
  `server`, `ffi`, `transport`; restam `expect` apenas nos binários de demo/CLI),
  logs de plaintext/chaves (nenhum; o relay deixou de registar endereços IP e
  oculta credenciais do URL do Redis), reutilização de nonce (nonces AEAD
  aleatórios de 96 bits sob chaves de mensagem de uso único; ephemeral novo
  por envelope selado), downgrade (a API de alto nível só aceita PQXDH; o
  bundle de formato fixo não permite remover a chave ML-KEM), serialização
  (parsers com verificação de tamanhos; testes de truncagem/bit-flip).
* Corrigido: bundle PQXDH com a chave ML-KEM fora da assinatura (relay podia anular a proteção pós-quântica), relay sem autenticação, entrega destrutiva, `decrypt` não
  transacional, SQLCipher dependente do sistema (inutilizável no Android),
  API legacy a expor chaves, permissões da chave Noise do relay.
* **Não** feito: revisão formal, análise de tempo constante, fuzzing
  prolongado, revisão manual de dependências (o CI corre o `cargo audit`).
