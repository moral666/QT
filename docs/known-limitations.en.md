# Known limitations

[Ler em português →](known-limitations.md)

Ordered by impact. The Portuguese version is the reference if the two ever differ. The adversary model is in
`threat-model.en.md`. **No item here was closed just because "the test passes".** The numbers are the same as in
the Portuguese version, so they are not always in sequence.

## Security / cryptography
1. **Early access (1.x).** The protocol and the apps can still change. For now, do not use it as the only
   protection for people at risk.
2. **Authentication and Sealed Sender are classical** (Ed25519/X25519). Only the initial secret is hybrid
   post-quantum. The Noise transport is classical.
3. ~~**PQXDH HKDF without transcript binding**~~ (solved in 0.9.3): PQXDH v2 with the transcript, the 0xFF
   prefix and a salt of zeros, as in Signal's specification. Sessions started earlier stay on v1 until they are
   reset.
4. ~~**Ratchet without `pn` in the header**~~ (solved): the header carries `PN`, and late messages from the
   previous DH chain are decrypted with the skipped keys (`fora_de_ordem_entre_cadeias_dh_recupera_com_pn`).
5. **Skipped message keys** stay in the state until used (stealing the state at that moment exposes them); at
   most 1000 per chain and 2000 in total (the oldest are dropped).
6. ~~**No one-time prekeys served by the relay**~~ (solved in 0.9.3): daily batches of 100, one per request. They
   can run out if someone asks for many bundles (there is a per-account limit).
7. ~~**Bundles without expiry or rotation**~~ (solved in 0.9.3): the signed pre-key and the ML-KEM prekey rotate
   every 7 days; the bundle carries a signed date and is refused when older than 90 days.
8. **Rollback of the SQLCipher file** is not detected (no monotonic counter).
9. **Incomplete zeroisation** of keys in dependencies (`snow`, SQLite), in the JVM and on iOS. In QT's own code,
   identity, prekey and session keys, and the 12 words, are wiped.
10. **Incomplete session reset.** *Safety numbers* exist, and so does automatic adoption of a new, authentic
    session (crossed sessions, a contact who deleted and wrote again). One case is missing: when the person who
    deleted the contact receives first, those messages are discarded today (see `field-tests.md`). Reinstalling
    the app creates a new identity.
11. **No constant-time or side-channel verification** of the dependencies.

## Relay / network
12. **No contact consent**; queue ≤ 1000 messages and 2 MB. Since 0.9.3: 300 envelopes per minute and 60 bundle
    requests per minute per account, and a proof of work (Argon2id, a few seconds) to create an account. Newer
    apps add a light proof that the relay checks first; the ones that do not send it (up to 1.1.x) have a
    smaller quota of their own, so with many people creating accounts at once they may have to try more often.
    Since 29 December 2026 there are 10 more new accounts per minute for whoever does a bigger proof, which the
    apps do since 1.3.0. An attacker with many machines can still create accounts. Since 19 October 2026 there
    are connection limits (100 per IP at HAProxy, 2,000 unauthenticated and 8 per account at the relay), but
    creating accounts is cheap, so per-account limits can be worked around with new accounts. Since 22 October
    2026 only registered accounts (with a bundle) write to the relay, and only to registered accounts. The queues
    of all accounts together have a limit (1 GB per relay, `RELAY_QUEUE_MAX_TOTAL_MB`). Since 29 December 2026,
    with more than 25% in use, an account less than 7 days old keeps only 200 KB waiting (about 470 short
    messages), of which senders less than 7 days old use up to 160 KB (about 380). When a queue, or the total, is
    full, the sender gets "queue full" and the app tries again later. For attachments, accounts less than 7 days
    old send up to 20 MB per day: during those days a larger file is refused.
13. **Metadata visible to the relay:** recipient, time, IP and rounded size (since 0.9.3 text is padded to 256,
    1024, 4096 or 10,240 bytes). There is still no random delay (*jitter*).
14. **Small, closed federation (since 29 October 2026):** two relays (Stockholm and Spain) deliver messages to
    each other, but each account lives on only one. With its home relay down, an account does not receive or
    renew its registration until the relay is back (what others send stays in the sender's outbox). Since 1.1.0,
    whoever has the recovery key can recover the account with the 12 words on the other relay; when the home
    relay returns, the account goes back. Both relays belong to the same operator, so legal pressure still falls
    on a single place.
    Each relay learns that someone on the other is looking for one of its accounts (not who) and when a message
    arrives from the other relay. An account registered while a peer was down and later released (because the
    other relay already had it) loses the messages queued on the relay that released it. Since 0.9.69 new
    accounts stay on the relay that answers fastest (see 48).
    Deleting the account, or only the backup, on the other relay with the home relay down (since 24 December 2026)
    also takes effect on the home relay when it returns, if the request carries the account's signature. Apps up
    to 1.1.x do not send it (1.2.0 does): the account and the backup stay on the home relay until they expire (90
    days). The same happens when the phone's clock is off by more than 10 minutes.
    Operator orders need the right time on the operator's PC and all relays up to date; if one is missing, the
    tool says which.
15. **`ws://` in tests.** Production: `wss://` plus pinning of the Noise key.
16. **The relay's static Noise key is in a file** (0600), without an HSM.
17. **Relay accounts and queues on disk (since 25 December 2026):**
    - Their key is on the same machine: this protects a file that leaves it, not against someone with root on the
      relay (`threat-model.en.md`, §4). Without the key there are no accounts: keep a copy outside the relay
      (`deploy-wss.md`).
    - The two files do not shrink: space freed by deletions is reused, not returned to the disk.
    - Only `contas.db` has a copy, one per day and on the same disk. Restoring it loses whatever changed since. If
      `filas.db` is damaged, the waiting messages are lost.
    - A send waits for the disk or, under heavy load, up to 0.4 s for the recipient's confirmation
      (`performance.md`). If the disk fails or fills up, the relay answers with an error and the app tries again.
    - Redis, which holds what is shared or short-lived, listens only on `127.0.0.1`, with the `default` user
      disabled and one user limited to the minimum set of commands; no TLS (it never leaves the machine).
18. **Text messages ≤ 10,000 bytes** (JSON inside a 64 KiB Noise frame). Images and GIFs up to 25 MiB take another
    path (see 36).

<!-- -->

46. **Two-person call video over the direct connection only (since 0.9.53).** There is video only between mutual
    contacts and when both phones can connect directly. On networks that do not allow it (some mobile carriers,
    company or public networks that block UDP), or with someone who is not a mutual contact, the call continues as
    voice only through the relay and video is paused, with no notice on screen. There is no server fallback for
    video (no TURN either).

<!-- -->

48. **New account on the fastest relay (since 0.9.69): recovery does not always measure.** When recovering with the
    12 words, the app starts with the saved relay (on a new phone, the main one) and only measures the relays when
    that one answers "no new accounts". The relay answers the same way for an account that exists and for one
    created at that moment, so if the main relay accepts new accounts, a recovered account that no longer exists
    is created there without measuring. This can happen now that the main relay (Stockholm) accepts new accounts
    again.

## Android / app
19. ~~**`build-android.sh` has not been run**~~ (solved): it is the script used for the APKs tested on real phones.
20. **The storage key passes through JVM memory** at startup.
21. ~~**Plaintext history for the UI is not managed by Rust**~~ (solved): history lives in Rust's SQLCipher database
    and images are encrypted on disk. In the clear, the apps hold in memory what they show and, while sending an
    image, a temporary file with the already compressed image, deleted right after. This depends on the apps not
    writing anything else in the clear.
22. ~~**Kotlin reconnect/ack logic still to be written**~~ (solved): written in `RelayLink.kt` / `RelayLink.swift`
    and in `MainViewModel` / `AppModel`, without automated UI tests; the tested reference is still in Rust
    (`RelayClient`).
23. **No backup or restore** between devices (by design: `allowBackup=false`).
24. **Compromised device, root, malware, debugging** are out of scope.

## Code
25. **Demos** (`messenger_demo`) use `expect`/`unwrap`: they are demonstration tools, not production ones.
    `messenger` asks for the passphrase hidden in the terminal (never as an argument). Text passed in `--message`
    is visible to other users of the machine: use `--message-file` (a file, or `-` for stdin).
26. **`legacy-api`** (old FFI) exposes private keys; for tests only.
27. `cargo audit` runs in CI (known vulnerabilities); `cargo deny` does not, and dependencies have not been reviewed
    by hand.
28. The relay tests need a local Redis at `127.0.0.1:6379`. Their accounts and queues live in temporary folders.

## Android and iPhone apps (`android/`, `ios/`)
29. ~~**Crossed sessions**~~ (solved): when both people send their first message at the same time, a deterministic
    tie-break keeps one of the sessions and the messages encrypted with the other are sent again (test
    `sessoes_cruzadas_nao_perdem_mensagens`; no messages lost in the 30-minute long-running test).
30. **To reply to someone who wrote first** you need that person's QT Public ID (Sealed Sender only reveals the
    identity key, not the mailbox on the relay).
31. ~~**History only in memory**~~ (solved): history is stored in SQLCipher, in the same transaction that advances the
    ratchet.
32. ~~**Unsent messages only in memory**~~ (solved): the outbox is stored in SQLCipher and survives an app restart.
33. ~~**Polling every 3 s** instead of *push*~~ (solved with the app open, 16 October 2026): immediate delivery with
    `WaitMessages` (the relay answers the moment the message arrives; see `docs/protocol-spec.md`). With the app
    closed, a generic notice arrives (see 41); the "Notifications" switch in the menu also turns the notice off on
    the server (the app sends an empty token and deletes the token at Google). Android (since 0.7.0): 30 s after the
    app leaves the screen, it closes its connections to the relay (before, they stayed open, with a ping and a wait
    request every 25 s, using battery without showing anything); on return it reconnects and fetches what arrived.
    Until then, the sender sees only ✓.
34. No `x86_64` ABI with NDK r26d (the bundled OpenSSL does not build the x86 assembly for SM3/SM4). It builds with
    NDK 30 (30.0.16248370): `ABIS="arm64-v8a armeabi-v7a x86_64"`. Without x86_64 the app closes at once in the
    Android Studio emulator (it cannot find `libqt_ffi.so`).
35. **App lock (Android):** the code has digits only (minimum 6). Outside the phone it is useless, because the
    encrypted key also depends on the device's Keystore. But on a rooted phone, someone able to run code as the app
    can try codes through that Keystore: each attempt costs about 0.5 to 1 s (Argon2id, 64 MiB), so a 6-digit code
    holds for days, not years. Longer codes protect more. On Android, the Keystore only requires the phone to be
    unlocked from Android 15 on (since 1.2.0): on earlier versions the system could delete that key when the screen
    lock was removed, and everything was lost. The growing wait after 5 errors only slows attempts through the
    interface (since 0.9.22 it counts by the clock since the phone was switched on, so changing the time does not
    skip it, and it starts over in full after a restart). With fingerprint unlock enabled, whoever knows the phone's
    PIN also opens the app (this is the user's choice). On iPhone (since 0.9.13) it works the same way, with the
    Secure Enclave in place of the Keystore and Face ID / Touch ID / the iPhone passcode.
36. **Images and GIFs (attachments).** The content and the key are end-to-end encrypted, but the relay sees: the
    rounded size (Padme, which reveals about half of the size's bits), the time of upload and download and, while the
    connection is open, which user uploaded and which user downloaded each file. Correlating this links who talks to
    whom, which Sealed Sender hides for text messages. The relay does not store this link (not even in logs), but a
    malicious relay could. Whoever has the `blob_id` can read (encrypted) and delete the file. An attachment not
    downloaded within 24 hours is lost. There is no thumbnail before the download yet, no videos, and the iPhone app
    only receives GIFs from the keyboard by pasting them.
    The image's size and dimensions travel inside the encrypted message. The photo's location is removed when it is
    recompressed. Images sent without recompressing (PNG, WebP and GIF) keep only the blocks needed to display them:
    texts, dates, EXIF, XMP and the image's origin are removed.
37. **Groups (since 0.8.0).** Text, reactions and, since 0.9.0, photos, GIFs, voice and files. No delivered or read
    receipts. Group attachments stay on the relay (encrypted) for up to 24 hours, even after everyone has downloaded
    them: recipients do not delete them, because other members may still be downloading. Writing to the group needs a
    session with each member: whoever has not yet published their keys on the relay misses that message (and does not
    receive it later). Each message goes out once per member (up to 9 envelopes), so it uses more data than a
    two-person conversation. Members see each other's Public IDs (they are in the group's encrypted info). Someone
    holding an old member list only notices when a message arrives from a member whose app sends the list's version,
    and needs an administrator to answer. Groups created up to 1.1.x are not bound to their creator. Whoever left a
    group and is added again has to accept the invite, which appears at the top of the chats since 1.2.0 (apps up to
    1.1.x do not show it). Declining does not notify whoever invited.
    For a member who is not in the contacts, the app only knows the Public ID that comes in the group's list, and
    keeps the first one the relay confirms. Since 1.3.0, for a contact the ID the person saved always counts; to have
    that certainty about a member, add them as a contact using the ID they gave you.
    Messages from a group the phone does not know yet wait 7 days, or 30 with the invite unanswered.
38. **iPhone app (since 0.9.13; 0.9.15 was tested with Android 0.9.16 on 20 October 2026, without errors):** the same
    features as Android. Differences: with the app closed it does not send delivery receipts (only when opened); with
    the app lock on, a call that was cancelled, or that comes from someone blocked or not in the contacts, rings for up
    to 45 s or until the code is entered (iOS does not allow a VoIP push without a new call, and without the code the
    app does not know who is calling); without the lock, it stops as soon as the app confirms with the relay that there
    is no valid call; HTML, SVG and webarchive files can only be saved, not opened from the app; without Apple's paid
    account there are no notifications or calls with the app closed; CallKit is not accepted on the App Store in
    mainland China.
39. **Online / offline.** Only with the app open (a closed app says nothing). If the app dies or the phone loses its
    network, contacts keep seeing "online" for up to 5 minutes. Locking the app (code) does not send "offline": it
    changes to offline after those 5 minutes. The relay does not know what it is, but it sees that, when the app opens,
    one envelope goes out to each contact (like a burst of small messages). Only "online" is shown: there is no "last
    seen".
40. **Files (since 0.9.0).** PDFs, documents and other files up to 25 MB are sent as they are (no compression or
    metadata cleaning, unlike photos): a photo sent this way keeps its date and place, if the camera saved them. The
    app says so before sending. The name and type travel inside the encrypted message. The app never displays a
    file: it opens it in another app, which reads it from SEALER's memory (no decrypted copy on disk, for up to 10
    minutes or until the app locks), or saves it where the user chooses. In both cases, from then on the copy is
    outside SEALER and the other app can keep it. Versions 0.8 and earlier show "update the app" in place of a file.
41. **Notifications (since 0.9.0).** They use Google's Firebase Cloud Messaging: Google learns that a given phone
    received a notice and when (not the content, the sender or the ID). The relay stores each user's FCM token, which
    links the ID to a phone identifier issued by Google. The notification is always generic ("You have new messages"):
    you have to open the app to see who wrote. Phones without Google services (recent Huawei models, for example) get
    no notices with the app closed.
42. **Badges (since 0.9.14).** The certificate has no expiry: removing a badge means issuing a newer certificate with
    "none" and, since 24 December 2026, putting the old one on the list of withdrawn badges, which the apps fetch from
    the relay. It takes effect once the list is published and the app receives it (since 1.2.0, at most one request per
    day); apps up to 1.1.x do not ask for it and keep showing the old badge. The list comes from the tool's register: a
    certificate that is neither in the register nor in a Community submission does not get in. It holds 1200.
43. **Reports (since 0.9.18).** The reporter chooses which messages to send, and the text carries no proof of who wrote
    it: a modified app can make messages up. The SEALER team reads the report but cannot confirm the content. The
    reported ID is confirmed with its bundle, so it is not possible to report someone who no longer has an account on
    the relay. Attachments are not included. A ban refuses that ID, but without a phone number the person can create a
    new one (with the proof of work). The report is encrypted with X25519 to the team's key: it is not post-quantum, and
    the same goes for the photo and badge sent to the Community.
44. **Recovery key (since 0.9.19).** Whoever has the 12 words recovers the account on another phone and starts receiving
    its messages (an account only works on one phone at a time). The words have 128 bits and go through Argon2id (64
    MiB), so guessing them is not feasible, but a photograph or a lost piece of paper is enough. The relay keeps the
    encrypted backup linked to the ID, and whoever asks for a backup with the right identifier receives it (encrypted).
    It does not include history or groups; messages sent to the old phone before the recovery are lost.
45. **Translations (since 0.9.24).** The app and the website are in ten languages. The translations were made with AI,
    reviewed and tested in the app (23 October 2026). In case of doubt, the Portuguese version prevails for the legal
    texts. Translation errors: Settings → "Report a translation error", or the link at the bottom of the translated
    website pages. Arabic is the only right-to-left language; the screens were adapted.

<!-- -->

47. **Group calls (since 0.9.62).** Whoever is without a network for 60 s leaves the call (and can rejoin while it lasts).
    If two people join at the same moment when there are already 4 in the call, both get in and some people do not hear
    each other. It is rare. With the app lock on, people cannot be added during a call (it would mean showing the
    contact list). A signal to someone on the list who is not a contact only goes out after their ID has been confirmed
    with the relay.
49. **What the bundle shows.** Anyone who has an account's Public ID can ask the relay for its bundle. They see the day
    on which this week's key was created and its number, that is, that the app was opened on that day and roughly how
    many weeks old the account is. Since 1.4.0 they do not see the time, nor how many one-time prekeys have been used.
50. **Unanswered requests (since 1.4.0).** There is room for 200 conversations opened by people who are not contacts
    and have not had a reply yet. When that space is full, someone writing for the first time does not appear, and the
    user is not told, until they accept, answer, block or delete a request. Contacts and group members do not count.
51. **The keyboard is another app.** What is typed goes through it before reaching Sealer. On Android, since 1.4.0, the
    app asks it not to learn from that text, but cannot force it. On iPhone, a third-party keyboard with full access can
    send out what is typed; Apple's keyboard is the safest choice.
52. **Ratchet headers visible to the relay (up to 1.3.0).** Before 1.4.0, the Double Ratchet headers were visible to
    the relay, although the connection to it was already encrypted. An operator, or someone with access to the relay,
    could link messages of the same conversation through the DH public key and the counters, without being able to
    decrypt the content. Since 1.4.0, the whole envelope, with those headers, is sealed to the recipient. This only
    applies when both sides have a compatible version; between group members who are not contacts, it may only start
    with a new session. The seal uses X25519 and the recipient's identity key: it is not post-quantum and does not
    protect if that private key is obtained later. Whoever kept the envelopes and obtains it can open the seal and
    recover the sender's identity, the headers and the Double Ratchet ciphertext. The content is still protected by the
    Double Ratchet keys. The relay still knows the recipient, the IP of the connection, the size of the envelope and
    the time of transmission, so some statistical analysis and timing correlation of the traffic remain possible.
