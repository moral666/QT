# Limitações conhecidas

[Read this in English →](known-limitations.en.md)

Ordenadas por impacto. O detalhe do modelo de adversário está em
`threat-model.md`. **Nenhum item aqui foi resolvido por "o teste passa".**

## Segurança / criptografia
1. **Acesso antecipado (1.x).** O protocolo e as apps ainda podem mudar. Para já, não usar
   como única proteção de pessoas em risco.
2. **Autenticação e Sealed Sender são clássicos** (Ed25519/X25519). Só o segredo
   inicial é híbrido pós-quântico. O transporte Noise é clássico.
3. ~~**HKDF do PQXDH sem *transcript binding***~~ (resolvido na 0.9.3): PQXDH v2 com
   transcrição, prefixo 0xFF e salt de zeros, como na especificação do Signal. As sessões
   iniciadas antes continuam com o v1 até serem reiniciadas.
4. ~~**Ratchet sem `pn` no cabeçalho**~~ (resolvido): o cabeçalho leva `PN` e as mensagens
   atrasadas da cadeia DH anterior decifram-se com as chaves puladas
   (`fora_de_ordem_entre_cadeias_dh_recupera_com_pn`).
5. **Chaves de mensagens puladas** ficam no estado até serem usadas (quem roubar o estado nesse
   momento obtém-nas); no máximo 1000 por cadeia e 2000 no total (as mais antigas são descartadas).
6. ~~**Sem one-time prekeys servidas pelo relay**~~ (resolvido na 0.9.3): lotes diários de
   100, uma por pedido. Podem esgotar-se se alguém pedir muitos bundles (há limite por conta).
7. ~~**Bundles sem validade e sem rotação**~~ (resolvido na 0.9.3): signed pre-key e prekey
   ML-KEM rodam a cada 7 dias; o bundle tem data assinada e é recusado com mais de 90 dias.
8. **Rollback do ficheiro SQLCipher** não é detetado (sem contador monotónico).
9. **Zeroização incompleta** de chaves nas dependências (`snow`, SQLite), na JVM e no iOS. No
   código do QT, as chaves das identidades, das prekeys e das sessões, e as 12 palavras, são limpas.
10. **Reinício de sessão incompleto.** Já existem *safety numbers* e a adoção
    automática de uma sessão nova autêntica (sessões cruzadas, contacto que
    apagou e voltou a escrever). Falta o caso em que quem apagou o contacto
    recebe primeiro: hoje essas mensagens são descartadas (ver
    `field-tests.md`). Uma reinstalação da app gera uma identidade nova.
11. **Sem verificação de tempo constante / canais laterais** das dependências.

## Relay / rede
12. **Sem consentimento de contacto**; fila ≤ 1000 mensagens e 2 MB. Desde a 0.9.3: 300 envelopes por minuto e
    60 pedidos de bundle por minuto por conta, e prova de trabalho (Argon2id, uns segundos)
    para criar conta. As apps novas juntam uma prova leve, que o relay verifica primeiro; as que
    não a mandam (até à 1.1.x) têm uma quota própria mais pequena, por isso, com muita gente a criar
    conta ao mesmo tempo, podem ter de tentar mais vezes. Desde 29/12/2026 há mais 10 contas novas por minuto
    para quem fizer uma prova maior, o que as apps fazem desde a 1.3.0. Um atacante com muitas máquinas continua a conseguir criar contas.
    Desde 19/10/2026 há limites de ligações (100 por IP no HAProxy, 2 000 por autenticar e 8 por
    conta no relay), mas criar contas custa pouco, por isso os limites por conta contornam-se
    com contas novas. Desde 22/10/2026 só contas registadas (com bundle) escrevem no relay, e só
    para contas registadas. As filas de todas as contas juntas têm um limite (1 GB por relay,
    `RELAY_QUEUE_MAX_TOTAL_MB`). Desde 29/12/2026, com mais de 25 % ocupado, uma conta com menos de 7 dias
    só guarda 200 KB à espera (umas 470 mensagens curtas), dos quais quem envia com menos de 7 dias usa até
    160 KB (umas 380). Quando uma fila, ou o total, está cheio, quem envia recebe "fila cheia" e a app tenta
    mais tarde. Nos anexos, as contas com menos de 7 dias enviam até 20 MB
    por dia: nesses dias, um ficheiro maior é recusado.
13. **Metadados visíveis ao relay:** destinatário, instante, IP e o tamanho arredondado
    (desde a 0.9.3 o texto leva enchimento até 256, 1024, 4096 ou 10 240 bytes). Ainda sem
    atraso aleatório (*jitter*).
14. **Federação pequena e fechada (desde 29/10/2026):** dois relays (Estocolmo e Espanha) entregam
    mensagens entre si, mas cada conta vive num só. Com o relay de casa em baixo, as contas dele não
    recebem nem renovam o registo até ele voltar (o que lhes enviam fica na fila de saída de quem
    envia). Desde a 1.1.0, quem tem a chave de recuperação pode recuperar a conta com as 12 palavras
    no outro relay; quando o de casa voltar, a conta regressa. Os dois relays são do mesmo operador,
    por isso a pressão legal continua num só sítio.
    Cada relay fica a saber que alguém do outro procura uma conta sua (não quem) e quando lhe chega
    uma mensagem do outro relay. Uma conta registada com um par em baixo e depois largada (porque o
    outro relay já a tinha) perde as mensagens que estavam na fila do relay que a largou. Desde a
    0.9.69, as contas novas ficam no relay que responde mais depressa (ver 48).
    Apagar a conta, ou só a cópia, no outro relay com o de casa em baixo (desde 24/12/2026) vale também no de casa quando ele
    voltar, se o pedido levar a assinatura da conta. As apps até à 1.1.x não a mandam (a 1.2.0 já): a conta e a
    cópia ficam no relay de casa até expirarem (90 dias). O mesmo acontece com a hora do telemóvel
    errada em mais de 10 minutos.
    As ordens do operador precisam da hora certa no PC dele e de todos os relays atualizados; se
    faltar algum, a ferramenta diz qual.
15. **`ws://` nos testes.** Produção: `wss://` + pinning da chave Noise.
16. **A chave estática Noise do relay está em ficheiro** (0600), sem HSM.
17. **Contas e filas do relay no disco (desde 25/12/2026):**
    - A chave delas está na mesma máquina: protege um ficheiro que saia de lá, não protege de quem tenha
      root no relay (`threat-model.md`, §4). Sem a chave não há contas: guardar uma cópia fora do relay
      (`deploy-wss.md`).
    - Os dois ficheiros não encolhem: o espaço do que se apaga é usado outra vez, não volta ao disco.
    - Só o `contas.db` tem cópia, uma por dia e no mesmo disco. Repor a cópia perde o que mudou desde ela.
      Se o `filas.db` se estragar, perdem-se as mensagens à espera.
    - Um envio espera pelo disco ou, com muito movimento, até 0,4 s pela confirmação de quem recebe
      (`performance.md`). Se o disco falhar ou encher, o relay
      responde com erro e a app volta a tentar.
    - O Redis, com o que é de todos ou dura pouco, escuta só em `127.0.0.1`, com o utilizador `default`
      desligado e um utilizador com a lista mínima de comandos; sem TLS (não sai da máquina).
18. **Mensagens de texto ≤ 10 000 bytes** (JSON dentro de um frame Noise de 64 KiB).
    Imagens e GIFs ate 25 MiB seguem por outro caminho (ver 36).

<!-- -->

46. **Vídeo das chamadas a dois só pela ligação direta (desde a 0.9.53).** Só há vídeo entre contactos
    mútuos e quando os dois telemóveis se conseguem ligar diretamente. Em redes que não o deixam
    (algumas operadoras móveis, redes de empresas ou públicas que fecham o UDP), ou com quem não é
    contacto mútuo, a chamada continua só com voz pelo relay e o vídeo fica em pausa, sem aviso no
    ecrã. Não há reserva de vídeo pelo servidor (nem TURN).

<!-- -->

48. **Conta nova no relay mais rápido (desde a 0.9.69): a recuperação não mede sempre.** Na
    recuperação com as 12 palavras, a app começa no relay guardado (num telemóvel novo, o
    principal) e só mede os relays quando esse relay responde "sem contas novas". O relay responde
    da mesma forma a uma conta que existe e a uma criada nesse momento, por isso, se o relay
    principal aceitar contas novas, uma conta recuperada que já não exista fica criada nele, sem
    medir. Desde que o principal (Estocolmo) voltou a aceitar contas novas, isto pode acontecer.

## Android / app
19. ~~**`build-android.sh` não foi executado**~~ (resolvido): é o script usado para as APKs
    testadas em telemóveis reais.
20. **A chave do storage passa pela memória da JVM** no arranque.
21. ~~**O histórico em claro para a UI não é gerido pelo Rust**~~ (resolvido): o histórico fica
    no SQLCipher do Rust e as imagens ficam cifradas no disco. Em claro, as apps têm em memória o
    que mostram e, durante o envio de uma imagem, um ficheiro temporário com a imagem já
    comprimida, apagado logo a seguir. Isto depende de as apps não escreverem mais nada em claro.
22. ~~**Lógica de reconnect/ack do Kotlin ainda por escrever**~~ (resolvido): escrita em
    `RelayLink.kt` / `RelayLink.swift` e no `MainViewModel` / `AppModel`, sem testes automáticos
    de interface; a referência testada continua em Rust (`RelayClient`).
23. **Sem backup/restauro** entre dispositivos (por desenho: `allowBackup=false`).
24. **Dispositivo comprometido, root, malware, depuração** fora de âmbito.

## Código
25. **Demos** (`messenger_demo`) usam `expect`/`unwrap`: são ferramentas de demonstração, não
    de produção. O `messenger` pede a passphrase escondida no terminal (nunca por argumento). O texto
    dado em `--message` fica à vista dos outros utilizadores da máquina: usar `--message-file` (um
    ficheiro, ou `-` para o stdin).
26. **`legacy-api`** (FFI antiga) expõe chaves privadas; só para testes.
27. `cargo audit` corre no CI (vulnerabilidades conhecidas); `cargo deny` não, e as dependências
    não foram revistas à mão.
28. Os testes de relay precisam de um Redis local em `127.0.0.1:6379`. As contas e as filas deles ficam
    em pastas temporárias.

## Apps Android e iPhone (`android/`, `ios/`)
29. ~~**Sessões cruzadas**~~ (resolvido): quando as duas pessoas enviam a primeira mensagem ao mesmo
    tempo, um desempate determinístico fica com uma das sessões e as mensagens cifradas com a outra
    são reenviadas (teste `sessoes_cruzadas_nao_perdem_mensagens`; no teste prolongado de 30 minutos,
    nenhuma mensagem perdida).
30. **Para responder a quem nos escreveu primeiro** é preciso o QT Public ID dessa pessoa (o Sealed
    Sender só revela a chave de identidade, não a caixa de correio no relay).
31. ~~**Histórico só em memória**~~ (resolvido): o histórico fica no SQLCipher, na mesma transação
    que o avanço do ratchet.
32. ~~**Mensagens por enviar só em memória**~~ (resolvido): a outbox fica no SQLCipher e sobrevive
    ao reinício da app.
33. ~~**Poll de 3 s** em vez de *push*~~ (resolvido com a app aberta, 16/10/2026): entrega
    imediata com `WaitMessages` (o relay responde no instante em que a mensagem chega; ver
    `docs/protocol-spec.md`). Com a app fechada chega um aviso genérico (ver 41); o interruptor
    "Notificações" do menu desliga também o aviso no servidor (a app envia
    um token vazio e apaga o token na Google). Android
    (desde a 0.7.0): 30 s depois de a app sair do ecrã, fecha as ligações ao relay (antes
    ficavam abertas, com ping e pedido de espera de 25 em 25 s, a gastar bateria sem mostrar
    nada); ao voltar, religa e vai buscar o que chegou. Até lá, quem envia vê só ✓.
34. Sem ABI `x86_64` com o NDK r26d (o OpenSSL embebido não compila o assembly x86 de SM3/SM4).
    Com o NDK 30 (30.0.16248370) compila: `ABIS="arm64-v8a armeabi-v7a x86_64"`. Sem a
    x86_64, a app fecha logo no emulador do Android Studio (não encontra `libqt_ffi.so`).
35. **Bloqueio da app (Android):** o código só tem números (mínimo 6). Fora do telemóvel não serve
    para nada, porque a chave cifrada também depende do Keystore do aparelho. Mas num telemóvel com
    root, quem conseguir correr código como a app pode tentar códigos através desse Keystore: cada
    tentativa custa cerca de 0,5 a 1 s (Argon2id, 64 MiB), por isso um código de 6 dígitos aguenta
    dias, não anos. Códigos mais longos protegem mais. No Android, o Keystore só exige o telemóvel
    desbloqueado a partir do Android 15 (desde a 1.2.0): nos anteriores, o sistema podia apagar essa
    chave ao tirar o bloqueio do ecrã, e perdia-se tudo. A espera crescente depois de 5 erros só trava
    tentativas pela interface (desde a 0.9.22 conta pelo relógio desde que o telemóvel ligou, por
    isso mudar a hora não a salta, e recomeça inteira depois de reiniciar). Com o desbloqueio por impressão digital ativo, quem souber o PIN do
    telemóvel também abre a app (é uma escolha do utilizador). No iPhone (desde a 0.9.13) é igual,
    com o Secure Enclave no lugar do Keystore e o Face ID / Touch ID / código do iPhone.
36. **Imagens e GIFs (anexos).** O conteúdo e a chave são cifrados ponta a ponta, mas o relay vê:
    o tamanho arredondado (Padme, revela cerca de metade dos bits do tamanho), a hora do envio e
    da descarga e, enquanto a ligação está aberta, que utilizador enviou e que utilizador
    descarregou cada ficheiro. Correlacionar isto liga quem fala com quem, que o Sealed Sender
    esconde nas mensagens de texto. O relay não guarda esta ligação (nem nos registos), mas um
    relay malicioso podia guardá-la. Quem tiver o `blob_id` consegue ler (cifrado) e apagar o
    ficheiro. Um anexo não descarregado em 24 horas perde-se. Ainda sem miniatura antes da
    descarga, sem vídeos, e a app iPhone só recebe GIFs do teclado colando-os.
    O tamanho e as dimensões da imagem vão dentro da mensagem cifrada. A localização da foto
    é removida ao recomprimir. As que vão sem recomprimir (PNG, WebP e GIF) levam só os blocos precisos
    para se verem: saem os textos, as datas, o EXIF, o XMP e a origem da imagem.
37. **Grupos (desde a 0.8.0).** Texto, reações e, desde a 0.9.0, fotos, GIFs, voz e ficheiros. Sem
    recibos de entregue e vista. Os anexos de grupo ficam no relay (cifrados) até 24 horas, mesmo
    depois de todos os descarregarem: quem recebe não os apaga, porque os outros membros ainda
    podem estar a descarregar. Para escrever no grupo é preciso sessão com cada membro: quem
    ainda não publicou as chaves no relay fica de fora dessa mensagem (não volta a recebê-la
    depois). Cada mensagem sai uma vez por membro (até 9 envelopes), por isso gasta mais
    dados do que uma conversa a dois. Os membros veem os Public IDs uns dos outros (estão na
    info do grupo, cifrada). Quem está com uma lista de membros antiga só dá por isso quando chega
    uma mensagem de alguém com uma app que manda a versão da lista, e precisa de um administrador que
    responda. Os grupos criados até à 1.1.x não ficam ligados a quem os criou. Quem saiu de um grupo
    e volta a ser adicionado tem de aceitar o convite, que aparece no topo das conversas desde a 1.2.0
    (as apps até à 1.1.x não o mostram). Recusar não avisa quem convidou.
    De um membro que não está nos contactos, a app só conhece o Public ID que vem na lista do grupo e
    fica com o primeiro que o relay confirmar. Desde a 1.3.0, para um contacto vale sempre o ID que a
    pessoa guardou; quem quiser essa certeza com um membro adiciona-o como contacto, com o ID dado por ele.
    As mensagens de um grupo que o telemóvel ainda não conhece esperam 7 dias, ou 30 com o convite por
    responder.
38. **App iPhone (desde a 0.9.13; a 0.9.15 foi testada com a Android 0.9.16 a 20/10/2026, sem erros):**
    as mesmas funcionalidades da Android. Diferenças: com a app fechada não envia os recibos de entregue (só ao abrir); com o
    bloqueio da app ativo, uma chamada cancelada, de um bloqueado ou de quem não é contacto toca até
    45 s ou até se escrever o código (o iOS não deixa um push VoIP sem chamada nova, e sem o código a
    app não sabe quem liga); sem o bloqueio, para assim que a app confirma com o relay que não há
    chamada válida; os ficheiros HTML, SVG e webarchive só se guardam, não se abrem na app; sem a conta paga da Apple não há notificações nem chamadas com a app
    fechada; o CallKit não é aceite na App Store da China continental.
39. **Online / offline.** Só com a app aberta (a app fechada não diz nada).
    Se a app morrer ou o telemóvel ficar sem rede, os contactos continuam a ver "online" até 5
    min. Bloquear a app (código) não manda "offline": passa a offline ao fim desses 5 min. O
    relay não sabe o que é, mas vê que, ao abrir a app, sai um envelope para cada contacto
    (como uma rajada de mensagens pequenas). Mostra-se só "online": não há "visto por último".
40. **Ficheiros (desde a 0.9.0).** PDF, documentos e outros ficheiros até 25 MB vão tal como
    estão (sem compressão nem limpeza de metadados, ao contrário das fotos): uma foto enviada assim
    leva a data e o local, se a câmara os guardou. A app avisa antes de enviar. O nome e o tipo
    vão dentro da mensagem cifrada. A app nunca mostra um ficheiro: abre-o noutra app, que o
    lê da memória do SEALER (sem cópia decifrada em disco, até 10 minutos ou até a app
    bloquear), ou guarda-o onde o utilizador escolher. Em ambos os casos, a partir daí, a
    cópia está fora do SEALER e a outra app pode guardá-la. As versões 0.8 e anteriores
    mostram "atualiza a app" no lugar de um ficheiro.
41. **Notificações (desde a 0.9.0).** Usam o Firebase Cloud Messaging da Google: a Google fica a
    saber que aquele telemóvel recebeu um aviso e a que horas (não o conteúdo, quem enviou nem o
    ID). O relay guarda o token FCM de cada utilizador, o que liga o ID a um identificador do
    telemóvel dado pela Google. A notificação é sempre genérica ("Tens mensagens novas"): para
    ver quem escreveu é preciso abrir a app. Telemóveis sem serviços Google (ex.: Huawei
    recentes) não recebem avisos com a app fechada.
42. **Medalhas (desde a 0.9.14).** O certificado não tem validade: retirar uma medalha é emitir um
    certificado mais recente com "nenhuma" e, desde 24/12/2026, pôr o antigo na lista de medalhas
    retiradas, que as apps vão buscar ao relay. Conta a partir da publicação da lista e de a app a
    receber (desde a 1.2.0, no máximo um pedido por dia); as apps até à 1.1.x não a pedem e continuam a mostrar a medalha antiga. A lista sai do registo da ferramenta:
    um certificado que não esteja no registo nem num envio da Comunidade não entra nela. Cabem 1200.
43. **Denúncias (desde a 0.9.18).** Quem denuncia escolhe as mensagens que seguem, e o texto não
    leva prova de quem o escreveu: uma app alterada pode inventar mensagens. A equipa da SEALER
    lê a denúncia, mas não consegue confirmar o conteúdo. O ID denunciado é confirmado com o bundle
    dele, por isso não se consegue denunciar quem já não tem conta no relay. Os anexos não seguem. Banir recusa
    aquele ID, mas sem número de telefone a pessoa pode criar um ID novo (com a prova de
    trabalho). A denúncia é cifrada com X25519 para a chave da equipa: não é pós-quântica, e o mesmo vale para a foto
    e a medalha enviadas para a Comunidade.
44. **Chave de recuperação (desde a 0.9.19).** Quem tiver as 12 palavras recupera a conta noutro
    telemóvel e passa a receber as mensagens dela (uma conta só funciona num telemóvel de cada
    vez). As palavras têm 128 bits e passam por Argon2id (64 MiB), por isso adivinhá-las não é
    viável, mas uma fotografia ou um papel perdido chega. O relay guarda a cópia cifrada ligada
    ao ID, e quem pedir uma cópia com o identificador certo recebe-a (cifrada). Não leva
    histórico nem grupos; as mensagens enviadas para o telemóvel antigo antes da recuperação
    perdem-se.
45. **Traduções (desde a 0.9.24).** A app e o site estão em dez línguas. As traduções foram feitas
    com IA, revistas e testadas na app (23/10/2026). Em caso de dúvida nos
    textos legais vale a versão portuguesa. Erros de tradução: Definições → "Reportar erro de
    tradução", ou o link no fim das páginas do site traduzido. O árabe é a única língua escrita da
    direita para a esquerda; os ecrãs foram adaptados.

<!-- -->

47. **Chamadas de grupo (desde a 0.9.62).** Quem fica 60 s
    sem rede sai da chamada (pode voltar a entrar enquanto ela decorre). Se duas pessoas entrarem
    ao mesmo tempo quando já há 4 na chamada, as duas entram e algumas pessoas não se ouvem umas às
    outras. É raro. Com o bloqueio da app ativo não se pode adicionar pessoas a meio da chamada (era
    preciso mostrar a lista de contactos). Um sinal para alguém da lista que não está nos contactos só sai depois de o ID
    ser confirmado com o relay.
49. **O que o bundle mostra.** Quem tem o Public ID de uma conta pode pedir o bundle dela ao relay. Vê o
    dia em que a chave da semana foi criada e o número dela, ou seja, que a app foi aberta nesse dia e há
    mais ou menos quantas semanas a conta existe. A hora e quantas one-time prekeys já saíram não se veem
    desde a 1.4.0.
50. **Pedidos por responder (desde a 1.4.0).** Cabem 200 conversas abertas por pessoas que não são
    contactos e a quem ainda não se respondeu. Com esse espaço cheio, quem escrever pela primeira vez não
    aparece, e a pessoa não é avisada, até aceitar, responder, bloquear ou apagar algum pedido. Os contactos e os
    membros dos grupos não contam.
51. **O teclado é outra app.** O que se escreve passa por ele antes de chegar ao Sealer. No Android, desde a
    1.4.0, a app pede-lhe que não aprenda com esse texto, mas não o pode obrigar. No iPhone, um teclado de
    terceiros com acesso total pode enviar para fora o que se escreve; o teclado da Apple é o mais seguro.
52. **Cabeçalhos do ratchet visíveis para o relay (até à 1.3.0).** Antes da 1.4.0, os cabeçalhos do Double
    Ratchet eram visíveis para o relay, embora a ligação até ele já fosse cifrada. Um operador, ou alguém com
    acesso ao relay, podia associar mensagens da mesma conversa através da chave pública DH e dos contadores,
    sem conseguir decifrar o conteúdo. Desde a 1.4.0, o envelope inteiro, com esses cabeçalhos, é selado para o
    destinatário. Só se aplica quando os dois lados têm uma versão compatível; entre membros de um grupo que
    não são contactos, pode começar só com uma sessão nova. O selo usa X25519 e a chave de identidade do
    destinatário: não é pós-quântico nem protege se essa chave privada for obtida mais tarde. Quem tiver
    guardado os envelopes e a obtiver pode abrir o selo e recuperar a identidade do remetente, os cabeçalhos e
    o texto cifrado do Double Ratchet. O conteúdo continua protegido pelas chaves do Double Ratchet. O relay
    continua a conhecer o destinatário, o IP da ligação, o tamanho do envelope e o momento da transmissão, por
    isso continua possível alguma análise estatística e correlação temporal do tráfego.
