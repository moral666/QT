# SEALER (protocolo QT)

<p align="center"><img src="branding/sealer-logo-transparente.png" width="140" alt="Logotipo SEALER"></p>

**SEALER** é um mensageiro privado: sem número de telefone, sem email, com cifra ponta a ponta e proteção pós-quântica. **QT** é o nome do protocolo e deste repositório.

**Estado:** versão **1.4.0** para Android e iPhone, em acesso antecipado por convite, com dois relays em federação na União Europeia (Estocolmo e Espanha). A seguir: Google Play e App Store.

[Read this in English →](README.en.md)

<p align="center">
  <img src="site/public/ecras/conversas-0.9.11.jpg" width="180" alt="Ecrã inicial: cabeçalho roxo com o logo, a foto de perfil e o ID, e a lista de conversas">
  <img src="site/public/ecras/chat-0.9.11.jpg" width="180" alt="Uma conversa">
  <img src="site/public/ecras/definicoes-0.9.11.jpg" width="180" alt="Ecrã Definições">
  <img src="site/public/ecras/novo-contacto-0.9.11.jpg" width="180" alt="Ecrã Novo contacto com o código QR">
</p>
<p align="center"><sub>App Android. Os nomes e as mensagens são exemplos.</sub></p>

## Porque existe

Quase todos os mensageiros pedem o número de telefone. Mesmo com as mensagens cifradas, esse registo deixa um rasto: quem fala com quem, quando e com que frequência. O QT responde a isto com engenharia, não só com uma política de privacidade:

- **A tua identidade é uma chave criptográfica**, criada no telemóvel. Não há telefone, email nem nome de utilizador.
- **Cifra ponta a ponta** que nem o servidor consegue abrir. O envelope não diz quem o enviou, e o servidor não guarda quem enviou cada mensagem.
- **Código aberto**, para qualquer pessoa poder verificar o que a app faz.

É também um exemplo prático de "proteção de dados desde a conceção", como pede o RGPD: cada peça foi construída e testada a sério, com testes automáticos a confirmar que faz o que diz.

## O que a app faz

- **Conversas a dois e em grupo** (até 10 pessoas, 3 administradores), entre Android e iPhone, com *Enviado / Entregue / Visto*.
- **Chamadas de voz e videochamadas cifradas** no Android e no iPhone, também entre os dois. No Android, as chamadas a dois tocam com a app fechada ou o telemóvel bloqueado, com toque próprio, e passam para o auricular Bluetooth e para o carro, sem nada no registo de chamadas do telemóvel.
- **Chamadas de grupo** (até 5 pessoas, voz e vídeo, cifradas ponta a ponta): começam numa chamada normal, com "Adicionar à ligação" (qualquer participante adiciona contactos seus); cada um escolhe o nome com que aparece na chamada, e quem recusou pode entrar depois.
- **Vídeo que se ajusta à rede:** no Wi-Fi sobe até ao que a ligação e os telemóveis aguentam (até 4K); com dados móveis fica até 720p. A voz tem sempre prioridade sobre o vídeo.
- **Fotos, GIFs, mensagens de voz e ficheiros até 25 MB.** Cada ficheiro tem uma chave própria e sai do servidor quando é descarregado (ou ao fim de 24 horas).
- **Notificações com a app fechada**, sempre genéricas ("Tens mensagens novas"): sem nome nem texto.
- **Foto de perfil** só para os teus contactos, cifrada (o servidor nem sabe que é uma foto). Pode mudar-se de 72 em 72 horas.
- **Convites por código QR**, reações, bloquear contactos e "online" só para os contactos.
- **Medalhas** (Founder, Co-founder, Dev, Tester, Contributor, Bug Hunter, Support, Troll e Legacy): um aro e uma medalha na foto (na Legacy, um escudo à volta da foto), com certificado assinado, enviados cifrados só aos contactos. Quem tem medalha aparece no ecrã **Comunidade** das apps, só com a foto e a medalha.
- **Denunciar um contacto:** o motivo e até 20 mensagens seguem cifrados para a equipa da SEALER; o servidor guarda a denúncia sem a ler e sem saber quem a fez, e o contacto fica bloqueado.
- **Bloqueio da app** com código próprio, impressão digital ou rosto (Face ID no iPhone). Depois de 5 códigos errados a espera vai até 15 minutos, e mudar a hora do telemóvel não a salta.
- **Chave de recuperação:** 12 palavras recuperam o ID, os contactos, os bloqueados e a medalha num telemóvel novo. A cópia fica cifrada no servidor; o histórico e os grupos não vão nela.
- **Dez línguas:** português, inglês, francês, espanhol, alemão, italiano, japonês, chinês simplificado, hindi e árabe (da direita para a esquerda).
- **Dois servidores, uma só rede:** a tua conta vive num dos relays da federação (ao criá-la, a app escolhe o que responde mais depressa) e falas com quem está no outro sem dares por isso (ver [Federação](#federação-dois-relays-uma-só-rede)).
- **Apagar a conta** do telemóvel e do servidor com um toque.

## Como protege a privacidade

- **Protocolo do tipo Signal:** PQXDH (X25519 + ML-KEM-768) para começar a conversa, com proteção pós-quântica do conteúdo contra quem o grave hoje para o decifrar no futuro (a autenticação é clássica), Double Ratchet para cada mensagem e Sealed Sender: o remetente vai cifrado dentro da mensagem e o servidor não o guarda (ao enviar, a ligação é a da tua conta, e um servidor mal-intencionado podia associá-la).
- **Chaves que rodam:** as chaves publicadas no servidor (signed pre-key e ML-KEM) rodam a cada 7 dias, e há chaves de uso único, uma por cada conversa nova.
- **Mensagens do mesmo tamanho:** o texto leva enchimento até 4 tamanhos fixos, por isso o servidor não distingue uma mensagem curta de um recibo.
- **Ligação protegida:** Noise Protocol por cima de TLS (`wss://`), com a chave do servidor fixada nas apps.
- **Tudo cifrado no telemóvel:** histórico em SQLCipher, com a chave guardada no Keystore do Android ou no Secure Enclave do iPhone (só neste aparelho, fora das cópias na nuvem). A miniatura nas apps recentes não mostra as conversas.
- **Chamadas a dois diretas só entre contactos mútuos:** nas chamadas a dois, quando os dois se têm nos contactos, a chamada liga-se de telemóvel para telemóvel depois de atender, e nesse caso cada um vê o IP do outro. Nos outros casos (ou se um bloquear ou apagar o outro), passa pelo servidor das chamadas e o IP não é partilhado. Sempre cifradas ponta a ponta; pelo servidor, os pacotes de áudio têm todos o mesmo tamanho e o mesmo ritmo, e o servidor das chamadas não sabe que contas estão a falar.
- **O vídeo nunca passa pelo servidor:** nas chamadas a dois, a imagem vai só pela ligação direta entre contactos mútuos. Sem ligação direta, a chamada continua só com voz.
- **Defesas no servidor:** prova de trabalho para criar conta, limites por conta e por IP, e só contas registadas podem enviar.

O que isto protege e o que não protege está em [`docs/threat-model.md`](docs/threat-model.md) e [`docs/known-limitations.md`](docs/known-limitations.md).

## Federação: dois relays, uma só rede

Desde 29/10/2026 a SEALER tem **dois relays em federação**, os dois na União Europeia: `estocolmo` (AWS eu-north-1) e `espanha` (AWS eu-south-2). Cada conta vive num só relay, e quem está num fala com quem está no outro como se fosse o mesmo servidor.

- **O ID não muda:** continua a ser a chave pública (`qt1:...`). Os relays perguntam uns aos outros onde está cada conta, e uma conta só pode existir num relay.
- **A app fala só com o seu relay**, por uma ligação. Mensagens, chaves para começar conversas, anexos e a cópia de recuperação seguem de relay para relay.
- **O remetente continua selado:** o relay de destino só fica a saber que a mensagem veio do outro relay, não de quem.
- **Federação fechada:** só os relays de uma lista aprovada falam entre si, por `wss://<relay>/fed`, com Noise_XX e as chaves fixadas dos dois lados. O HAProxy só deixa passar os IPs dos relays da lista.
- **Conta nova no relay mais rápido** (0.9.69): ao criar a conta, a app mede quanto tempo cada relay demora a responder e fica no mais rápido que aceite contas novas. As contas que já existem não mudam de relay.
- **Sem registos dos pedidos:** a informação "esta conta está no relay X" fica só em memória (até 24 horas), e os relays só contam quantas mensagens trocaram.

O desenho aceita mais relays. O protocolo entre relays está na secção 25 de [`docs/protocol-spec.md`](docs/protocol-spec.md) e os limites em [`docs/known-limitations.md`](docs/known-limitations.md) (14).

## Estado e próximos passos

**Testado:**

- Todo o núcleo em Rust (criptografia, transporte, servidor, armazenamento e ponte para as apps), com a suite de testes a passar.
- Dois relays em federação na AWS: `wss://relay.sealerapp.com` (Estocolmo) e `wss://relay-es.sealerapp.com` (Espanha), cada um com as contas no disco e o Redis só em `127.0.0.1`, protegido por ACL.
- Contas e mensagens à espera cifradas no disco dos relays (SQLCipher), com lugar para cerca de 750 mil contas nos dois (discos de 30 GB).
- App Android *release* assinada, em três Samsung e no emulador.
- **Em telemóveis reais, Android e iPhone, ao longo das versões até à 1.0.0 (e na 1.1.0, na 1.1.2, na 1.2.0 e na 1.3.0 no Android):** contactos (adicionar, apagar, código QR, partilhar o ID), mensagens de texto e de voz, GIFs, ficheiros, bloquear contactos, apagar conversas, chamadas de voz entre Androids, entre Android e iPhone e entre iPhones, chamadas de grupo, bloqueio da app, recuperação da conta com as 12 palavras e as dez línguas, árabe incluído. A app iPhone é compilada e testada num Mac.
- Teste de campo com cinco aparelhos em três plataformas e envios contínuos: nenhuma mensagem perdida ([`docs/field-tests.md`](docs/field-tests.md)).

**A seguir:**

- Distribuição pela Google Play e pela App Store (por agora, a app chega por convite). Já preparado: [`docs/google-play.md`](docs/google-play.md).
- Mais pessoas ao mesmo tempo em cada relay: a seguir, o próprio relay a tratar do TLS.

**Etapas:** *testes fechados* (0.9.x) → *acesso antecipado* por convite, desde a 1.0.0 (agora, na 1.4.0) → Google Play e App Store. O plano completo está em [`ROADMAP.md`](ROADMAP.md).

## Arquitetura

<!-- Gerado por site/scripts/architecture_diagram.py (ver site/README.md, secção 14). -->
![Arquitetura da SEALER: as apps de Android e iPhone usam o mesmo núcleo QT em Rust e trocam envelopes cifrados através de dois relays em federação na AWS, em Estocolmo e em Espanha (HAProxy, relay em Rust, contas em SQLCipher e Redis em cada um). O site sealerapp.com está à parte, na Cloudflare.](docs/arquitetura.svg)

As duas apps usam o **mesmo núcleo em Rust** através do UniFFI. Toda a criptografia vive no Rust; Kotlin e Swift só fazem o ecrã.

| Peça | O que faz |
|---|---|
| `core/` | Começar a sessão (X3DH e PQXDH) e cifrar cada mensagem (Double Ratchet, Sealed Sender) |
| `transport/` | Proteção da ligação (Noise Protocol sobre WebSocket) |
| `server/` | O "carteiro": entrega mensagens sem as ler nem guardar quem as enviou, também de relay para relay (federação). Inclui o relay das chamadas (UDP, salas anónimas) |
| `call/` | Motor das chamadas: Opus 1.6 com DRED e PLC neural, jitter buffer adaptativo |
| `storage/` | Identidade e conversas no disco, cifradas (SQLCipher) |
| `ffi/` | A ponte para Kotlin, Swift e Python: histórico, fila de saída, anexos, grupos, chamadas |
| `android/` | App Android (Kotlin + Compose) |
| `ios/` | App iPhone (SwiftUI) |
| `cli/` | Mensageiro no terminal, com o mesmo núcleo e servidor das apps |
| `deploy/` | Instalação do servidor numa EC2 (Redis com ACL, systemd isolado, TLS automático) |

## Números

**Dois relays em federação** (26/12/2026, simulados num PC à velocidade das máquinas da AWS, com TLS): 55 575 pessoas em simultâneo no último teste, com metade das mensagens a passar de um relay para o outro, cerca de 1 480 mensagens, áudios, reações e recibos por segundo e nenhuma falha. Medidos da mesma maneira, um servidor sozinho aguentou 28 847 e quatro aguentaram 89 637. A 25/12, com os discos dos relays simulados, couberam 1 366 652 contas até encher; para planear contam-se 750 mil.

**Servidor sozinho** (15/10/2026, máquina de 2 vCPU, sem TLS nem rede real): 10 000 ligações abertas sem falhas, cerca de 14 KB por ligação, ~3 300 pedidos por segundo e 0 % de CPU com as ligações paradas. Com mensagens sempre a circular, ~16 900 mensagens de 200 B por segundo. Com o HAProxy e TLS: 8 000 ligações sem falhas, cerca de 40 KB por ligação. Desde a 0.9.45 cada app abre uma só ligação ao relay (antes eram três). Detalhes em [`docs/performance.md`](docs/performance.md).

**Entre telemóveis reais** (três Samsung em Portugal, servidor em Estocolmo, 19/10/2026):

| | Mensagem típica (mediana) |
|---|---|
| Do telemóvel até ao servidor | **42 ms** |
| Do servidor até ao outro telemóvel | **141 ms** |

Se o telemóvel de quem recebe estiver a dormir, a notificação acorda-o e a mensagem chega quando a app abre.

**Chamadas:** cerca de 64 ms de rede num sentido entre Portugal e Estocolmo, e cerca de 35 MB por hora em cada sentido. Num teste com 15 % dos pacotes perdidos, o DRED reconstruiu todos. A passagem do Wi-Fi para os dados móveis não corta a chamada, e há uma reserva por `wss://relay.sealerapp.com/call` para redes que bloqueiam UDP. Formatos na secção 18 de [`docs/protocol-spec.md`](docs/protocol-spec.md).

## Para programadores

### Experimentar

```bash
cargo run -p qt_cli --bin messenger_demo     # uma conversa cifrada completa, passo a passo
```

### Compilar e testar

```bash
sudo apt install redis-server libsqlcipher-dev cmake
redis-server --daemonize yes
cargo test --workspace                       # tudo (precisa do Redis)
cargo test -p qt_core --features pq          # só o núcleo criptográfico
```

Rust 1.89 ou mais recente, via [rustup](https://rustup.rs). O `cmake` compila o Opus das chamadas. O teste `server/tests/redis_acl.rs` arranca um Redis com a lista de comandos de produção e é saltado sem `redis-server`.

### Duas pessoas pelo servidor, no PC

```bash
head -c 32 /dev/urandom > contas-chave                      # a chave das contas deste servidor (não vai para o git)
RELAY_DB_KEY_FILE=contas-chave cargo run --release -p qt_server --bin relay_server &   # servidor local em 127.0.0.1:9443
cargo run -p qt_server --example peer -- --relay ws://127.0.0.1:9443 --db alice.db
cargo run -p qt_server --example peer -- --relay ws://127.0.0.1:9443 --db bob.db
# em cada um: /id mostra o Public ID; /add <ID do outro>; depois escreve mensagens
```

O `peer` usa o mesmo protocolo das apps. `ws://` só é aceite para `localhost` em builds de debug.

### Mensageiro no terminal (fala com os telemóveis)

```bash
cargo build --release -p qt_cli --bin messenger
export QT_RELAY_URL=wss://<o-teu-relay>  QT_RELAY_PIN=<chave publica Noise do relay>
M=./target/release/messenger
$M identity --db eu.sqlite                 # cria a identidade e mostra o QT Public ID
$M add --db eu.sqlite Ana qt1:...          # guarda um contacto
$M send --db eu.sqlite --to Ana            # a mensagem é pedida no terminal
$M listen --db eu.sqlite                   # fica a receber (Ctrl+C para sair)
$M history --db eu.sqlite Ana              # histórico, guardado cifrado
$M remove --db eu.sqlite Ana               # apaga o contacto, as mensagens e as chaves
```

A passphrase é sempre pedida escondida (ou por `--passphrase-stdin`). Dela saem, por Argon2id, as chaves da base de dados e da lista de contactos.

### Ouvir uma chamada no PC (eco)

```bash
sudo apt install cmake libasound2-dev
cd tools/call-demo
cargo run --release -- eco              # microfone -> servidor -> auscultadores
cargo run --release -- eco --perda 15   # perde 15% dos pacotes: ouve o DRED a reconstruir
cargo run --release -- eco --ws         # usa a reserva por WebSocket
```

Usa auscultadores (no PC não há cancelamento de eco).

### App Android

```bash
export ANDROID_NDK_HOME=$HOME/Android/Sdk/ndk/<versao>
ABIS="arm64-v8a armeabi-v7a" ./scripts/build-android.sh   # libqt_ffi.so (16 KB) + bindings Kotlin
cd android && ./sync-native.sh                                    # copia para a app
# depois: abrir a pasta android/ no Android Studio
```

A build *release* precisa de uma keystore própria e do servidor de produção (`qtRelayUrl` / `qtRelayPin` em `android/gradle.properties`). Usa o NDK 27 ou mais recente. Passo a passo em [`android/README.md`](android/README.md) e [`docs/android-integration.md`](docs/android-integration.md); API em [`docs/ffi-api.md`](docs/ffi-api.md).

### App iPhone

Precisa de um Mac com Xcode (o script instala o Rust, o [XcodeGen](https://github.com/yonaskolb/XcodeGen) e o cmake se faltarem):

```bash
bash compilar-iphone.sh         # núcleo Rust para iPhone e simulador, projeto Xcode e abre-o
```

Passo a passo em [`ios/README.md`](ios/README.md).

### Servidor na AWS

Numa EC2 nova com Ubuntu 24.04 (Security Group com 22, 80 e 443 TCP, e 443 UDP para as chamadas):

```bash
curl -fsSLO https://raw.githubusercontent.com/moral666/QT/main/deploy/aws/setup-ec2.sh
sudo bash setup-ec2.sh
```

Instala o Redis (só `127.0.0.1`, ACL mínima), o servidor e o relay das chamadas como serviços systemd isolados e o HAProxy com certificado TLS (certbot), e mostra o URL `wss://` e a chave de pinning para as apps. Para atualizar, corre o mesmo script: mantém a chave Noise, a chave das contas e a password do Redis. Guarda uma cópia de `/etc/qt/contas-chave` fora do relay: sem ela, as contas não se abrem. A compilação é feita na instância e precisa de espaço (os servidores atuais têm 30 GB). Detalhes em [`docs/deploy-wss.md`](docs/deploy-wss.md). Para juntar o relay à federação: `/etc/qt/federacao.json` nos dois relays (secção 25 de [`docs/protocol-spec.md`](docs/protocol-spec.md)).

### Painel do operador e o Robot

<p align="center"><img src="docs/img/robot-painel.png" width="360" alt="O Robot e o painel Assistente, com perguntas sobre o estado dos relays"></p>

Quem opera a rede usa um painel próprio que mostra o estado dos dois relays, o site, os alarmes e o custo na AWS. Inclui o **Robot**, um assistente de apoio técnico: pede-se por escrito ou por voz («Robot, estado dos relays») e ele responde só com resumos do estado dos servidores. Só lê e navega, não altera nada nos servidores. Quando não percebe o pedido, responde uma IA local (Ollama), que corre no nosso hardware. O painel é uma ferramenta da equipa e não faz parte deste repositório. Os dados do print são de exemplo.

## Documentação

O índice completo, com o que há em inglês, está em [`docs/`](docs/README.md).

- [`docs/protocol-spec.md`](docs/protocol-spec.md): como cada peça funciona por dentro, byte a byte.
- [`docs/threat-model.md`](docs/threat-model.md): contra quem isto protege e contra quem não protege.
- [`docs/known-limitations.md`](docs/known-limitations.md): limitações conhecidas, por ordem de impacto.
- [`docs/field-tests.md`](docs/field-tests.md) e [`docs/performance.md`](docs/performance.md): testes com aparelhos reais e medições.
- [`ROADMAP.md`](ROADMAP.md): o que vem a seguir. [`CHANGELOG.md`](CHANGELOG.md): o que já mudou.

## Licença

Licença dual:

- **Open source:** GNU Affero General Public License, versão 3 ou posterior (AGPL-3.0-or-later). Ver [`LICENSE`](LICENSE).
- **Comercial:** para quem precise de termos diferentes da AGPL, por acordo escrito com o autor. Ver [`LICENSE-COMMERCIAL.md`](LICENSE-COMMERCIAL.md).

Os componentes de terceiros mantêm as suas licenças.

## Contribuir ou reportar um problema

- [`CONTRIBUTING.md`](CONTRIBUTING.md): como ajudar (reportar problemas e sugerir ideias; não se aceitam pull requests com código) e as regras para o código de criptografia.
- [`SECURITY.md`](SECURITY.md): como reportar uma vulnerabilidade em privado (não abras uma issue pública).
