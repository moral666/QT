#!/usr/bin/env python3
"""Textos da app iPhone a partir dos da app Android (as mesmas chaves, nas dez linguas).

    python3 scripts/strings-ios.py

Le android/app/src/main/res/values*/strings.xml e escreve
ios/SealerMessenger/Resources/<lingua>.lproj/Localizable.strings e InfoPlist.strings.
Correr sempre que mudar um texto no Android (ou os textos so do iPhone, em EXTRA, abaixo).
Os ficheiros gerados vao para o git (o Mac nao precisa de Python para compilar).
"""
import os
import re
import sys
import xml.etree.ElementTree as ET

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RES = os.path.join(ROOT, "android", "app", "src", "main", "res")
OUT = os.path.join(ROOT, "ios", "SealerMessenger", "Resources")

# Lingua do Android -> pasta .lproj do iPhone (PT e a base, como no Android).
LANGS = {"": "pt-PT", "-en": "en", "-fr": "fr", "-es": "es", "-de": "de", "-it": "it",
         "-ja": "ja", "-zh-rCN": "zh-Hans", "-hi": "hi", "-ar": "ar"}

# Textos so do iPhone (nao existem no Android). Ordem: pt, en, fr, es, de, it (ja, zh-Hans e hi
# mais abaixo, em EXTRA_JA_ZH_HI).
EXTRA = {
    # Notificacao das mensagens: a Apple so recebe esta chave, o texto e traduzido no iPhone.
    "push_new": ("Tens mensagens novas", "You have new messages", "Vous avez de nouveaux messages",
                 "Tienes mensajes nuevos", "Du hast neue Nachrichten", "Hai nuovi messaggi"),
    "ios_open_settings": ("Abrir Definições", "Open Settings", "Ouvrir Réglages", "Abrir Ajustes",
                          "Einstellungen öffnen", "Apri Impostazioni"),
    "ios_paste_image": ("Colar imagem ou GIF", "Paste image or GIF", "Coller une image ou un GIF",
                        "Pegar imagen o GIF", "Bild oder GIF einfügen", "Incolla immagine o GIF"),
    "ios_no_image_to_paste": ("Não há nenhuma imagem copiada.", "There is no copied image.",
                              "Aucune image copiée.", "No hay ninguna imagen copiada.",
                              "Es wurde kein Bild kopiert.", "Nessuna immagine copiata."),
    "ios_no_image_to_paste_hint": (
        "No teclado de GIFs, toca no GIF para o copiar e depois escolhe Colar imagem ou GIF.",
        "In the GIF keyboard, tap a GIF to copy it, then choose Paste image or GIF.",
        "Dans le clavier de GIF, touchez un GIF pour le copier, puis choisissez Coller une image ou un GIF.",
        "En el teclado de GIF, toca un GIF para copiarlo y luego elige Pegar imagen o GIF.",
        "Tippe in der GIF-Tastatur auf ein GIF, um es zu kopieren, und wähle dann Bild oder GIF einfügen.",
        "Nella tastiera GIF, tocca una GIF per copiarla e poi scegli Incolla immagine o GIF."),
    # Ficheiros que nao se abrem na app (HTML, SVG, webarchive), 1.2.0.
    "ios_no_preview": (
        "Este tipo de ficheiro não se abre dentro da app. Podes guardá-lo.",
        "This type of file does not open inside the app. You can save it.",
        "Ce type de fichier ne s'ouvre pas dans l'app. Vous pouvez l'enregistrer.",
        "Este tipo de archivo no se abre dentro de la app. Puedes guardarlo.",
        "Dieser Dateityp wird nicht in der App geöffnet. Du kannst die Datei sichern.",
        "Questo tipo di file non si apre nell'app. Puoi salvarlo."),
    "ios_record_voice": ("Gravar mensagem de voz", "Record voice message", "Enregistrer un message vocal",
                         "Grabar mensaje de voz", "Sprachnachricht aufnehmen", "Registra messaggio vocale"),
    "ios_quick_unlock": ("Face ID, Touch ID ou código do iPhone", "Face ID, Touch ID or iPhone passcode",
                         "Face ID, Touch ID ou code de l'iPhone", "Face ID, Touch ID o código del iPhone",
                         "Face ID, Touch ID oder iPhone-Code", "Face ID, Touch ID o codice dell'iPhone"),
    "ios_quick_unlock_hint": ("Para desbloquear sem escrever o código da app.", "To unlock without typing the app code.",
                              "Pour déverrouiller sans saisir le code de l'app.", "Para desbloquear sin escribir el código de la app.",
                              "Zum Entsperren ohne den App-Code einzugeben.", "Per sbloccare senza digitare il codice dell'app."),
    "ios_bio_unavailable": ("Indisponível: este iPhone não tem código de bloqueio.",
                            "Unavailable: this iPhone has no passcode.",
                            "Indisponible : cet iPhone n'a pas de code.",
                            "No disponible: este iPhone no tiene código.",
                            "Nicht verfügbar: Dieses iPhone hat keinen Code.",
                            "Non disponibile: questo iPhone non ha un codice."),
    "ios_mic_denied_call": (
        "Sem acesso ao microfone não é possível fazer chamadas. Podes ativá-lo nas Definições do iPhone.",
        "Without microphone access you cannot make calls. You can turn it on in the iPhone Settings.",
        "Sans accès au micro, impossible de passer des appels. Vous pouvez l'activer dans les Réglages de l'iPhone.",
        "Sin acceso al micrófono no se pueden hacer llamadas. Puedes activarlo en los Ajustes del iPhone.",
        "Ohne Mikrofonzugriff sind keine Anrufe möglich. Du kannst ihn in den iPhone-Einstellungen aktivieren.",
        "Senza accesso al microfono non è possibile chiamare. Puoi attivarlo nelle Impostazioni dell'iPhone."),
    "ios_bio_confirm": (
        "Confirma com o teu código. A seguir, o iPhone pede o Face ID, o Touch ID ou o código do iPhone.",
        "Confirm with your code. Next, the iPhone asks for Face ID, Touch ID or the iPhone passcode.",
        "Confirmez avec votre code. Ensuite, l'iPhone demande Face ID, Touch ID ou le code de l'iPhone.",
        "Confirma con tu código. Después, el iPhone pide Face ID, Touch ID o el código del iPhone.",
        "Bestätige mit deinem Code. Danach fragt das iPhone nach Face ID, Touch ID oder dem iPhone-Code.",
        "Conferma con il tuo codice. Poi l'iPhone chiede Face ID, Touch ID o il codice dell'iPhone."),
    "ios_bio_changed": (
        "O Face ID, o Touch ID ou o código do iPhone mudaram. Usa o código da app e volta a ativar o desbloqueio rápido.",
        "Face ID, Touch ID or the iPhone passcode changed. Use the app code and turn quick unlock on again.",
        "Face ID, Touch ID ou le code de l'iPhone ont changé. Utilisez le code de l'app et réactivez le déverrouillage rapide.",
        "Face ID, Touch ID o el código del iPhone han cambiado. Usa el código de la app y vuelve a activar el desbloqueo rápido.",
        "Face ID, Touch ID oder der iPhone-Code haben sich geändert. Nutze den App-Code und aktiviere die Schnellentsperrung erneut.",
        "Face ID, Touch ID o il codice dell'iPhone sono cambiati. Usa il codice dell'app e riattiva lo sblocco rapido."),
    "ios_use_face_id": ("Usar Face ID", "Use Face ID", "Utiliser Face ID", "Usar Face ID", "Face ID verwenden", "Usa Face ID"),
    "ios_use_touch_id": ("Usar Touch ID", "Use Touch ID", "Utiliser Touch ID", "Usar Touch ID", "Touch ID verwenden", "Usa Touch ID"),
    "ios_use_passcode": ("Usar o código do iPhone", "Use the iPhone passcode", "Utiliser le code de l'iPhone",
                         "Usar el código del iPhone", "iPhone-Code verwenden", "Usa il codice dell'iPhone"),
    # Videochamadas (0.9.37): o video_camera_denied do Android fala das definicoes do Android.
    "ios_camera_denied_video": (
        "Sem acesso à câmara não é possível ligar o vídeo. Podes ativá-la nas Definições do iPhone.",
        "Without access to the camera, video can't be turned on. You can allow it in the iPhone Settings.",
        "Sans accès à la caméra, impossible d'activer la vidéo. Vous pouvez l'autoriser dans les Réglages de l'iPhone.",
        "Sin acceso a la cámara no se puede activar el vídeo. Puedes permitirlo en los Ajustes del iPhone.",
        "Ohne Zugriff auf die Kamera kann kein Video eingeschaltet werden. Du kannst ihn in den iPhone-Einstellungen erlauben.",
        "Senza accesso alla fotocamera non è possibile attivare il video. Puoi consentirlo nelle Impostazioni dell'iPhone."),
}

# Textos dos pedidos de permissao do iOS (Info.plist).
PLIST = {
    "NSCameraUsageDescription": (
        "Para ler o código QR de outra pessoa e para as videochamadas.",
        "To scan another person's QR code and for video calls.",
        "Pour scanner le code QR d'une autre personne et pour les appels vidéo.",
        "Para leer el código QR de otra persona y para las videollamadas.",
        "Um den QR-Code einer anderen Person zu scannen und für Videoanrufe.",
        "Per leggere il codice QR di un'altra persona e per le videochiamate."),
    "NSMicrophoneUsageDescription": (
        "Para as chamadas de voz e as mensagens de voz.",
        "For voice calls and voice messages.",
        "Pour les appels vocaux et les messages vocaux.",
        "Para las llamadas de voz y los mensajes de voz.",
        "Für Sprachanrufe und Sprachnachrichten.",
        "Per le chiamate vocali e i messaggi vocali."),
    "NSFaceIDUsageDescription": (
        "Para desbloquear a SEALER sem escrever o código.",
        "To unlock SEALER without typing the code.",
        "Pour déverrouiller SEALER sans saisir le code.",
        "Para desbloquear SEALER sin escribir el código.",
        "Um SEALER ohne Code-Eingabe zu entsperren.",
        "Per sbloccare SEALER senza digitare il codice."),
    "NSLocalNetworkUsageDescription": (
        "Para as chamadas terem melhor qualidade quando estás na mesma rede Wi-Fi.",
        "For better call quality when you are on the same Wi-Fi network.",
        "Pour une meilleure qualité d'appel lorsque vous êtes sur le même réseau Wi-Fi.",
        "Para que las llamadas tengan mejor calidad cuando estás en la misma red wifi.",
        "Für eine bessere Anrufqualität, wenn du im selben WLAN bist.",
        "Per una migliore qualità delle chiamate quando sei sulla stessa rete Wi-Fi."),
}

# Japones, chines simplificado e hindi (22/10/2026): mesma ordem de chaves, acrescentados
# no fim de cada tuplo. Glossario fora do repo (Apple na China: 面容 ID e 触控 ID).
EXTRA_JA_ZH_HI = {
    "push_new": ("新しいメッセージがあります", "你有新消息", "आपके लिए नए मैसेज हैं"),
    "ios_open_settings": ("設定を開く", "打开设置", "सेटिंग्ज़ खोलें"),
    "ios_paste_image": ("画像またはGIFをペースト", "粘贴图片或GIF", "इमेज या GIF पेस्ट करें"),
    "ios_no_image_to_paste": ("コピーされた画像がありません。", "没有已复制的图片。", "कोई कॉपी की गई इमेज नहीं है।"),
    "ios_no_image_to_paste_hint": (
        "GIFキーボードでGIFをタップしてコピーし、「画像またはGIFをペースト」を選んでください。",
        "在GIF键盘中点击GIF进行复制，然后选择“粘贴图片或GIF”。",
        "GIF कीबोर्ड में किसी GIF पर टैप करके उसे कॉपी करें, फिर \"इमेज या GIF पेस्ट करें\" चुनें।"),
    "ios_no_preview": (
        "この種類のファイルはアプリ内では開けません。保存することはできます。",
        "此类文件无法在应用内打开，但可以保存。",
        "इस तरह की फ़ाइल ऐप के अंदर नहीं खुलती। आप इसे सेव कर सकते हैं।"),
    "ios_record_voice": ("ボイスメッセージを録音", "录制语音消息", "वॉइस मैसेज रिकॉर्ड करें"),
    "ios_quick_unlock": ("Face ID、Touch ID、またはiPhoneのパスコード", "面容 ID、触控 ID或iPhone密码",
                         "Face ID, Touch ID या iPhone पासकोड"),
    "ios_quick_unlock_hint": ("アプリのパスコードを入力せずにロックを解除できます。", "无需输入应用密码即可解锁。",
                              "ऐप का पासकोड टाइप किए बिना अनलॉक करने के लिए।"),
    "ios_bio_unavailable": ("利用できません：このiPhoneにはパスコードが設定されていません。", "不可用：此iPhone未设置密码。",
                            "उपलब्ध नहीं: इस iPhone में पासकोड सेट नहीं है।"),
    "ios_mic_denied_call": (
        "マイクへのアクセスがないと通話できません。iPhoneの設定でオンにできます。",
        "没有麦克风权限，无法进行通话。你可以在iPhone设置中开启。",
        "माइक्रोफ़ोन की अनुमति के बिना कॉल नहीं की जा सकती। आप इसे iPhone की सेटिंग्ज़ में चालू कर सकते हैं।"),
    "ios_bio_confirm": (
        "アプリのパスコードで確認してください。次に、iPhoneがFace ID、Touch ID、またはiPhoneのパスコードを求めます。",
        "请输入应用密码确认。接下来，iPhone会要求验证面容 ID、触控 ID或iPhone密码。",
        "ऐप के पासकोड से पुष्टि करें। इसके बाद iPhone आपसे Face ID, Touch ID या iPhone पासकोड मांगेगा।"),
    "ios_bio_changed": (
        "Face ID、Touch ID、またはiPhoneのパスコードが変更されました。アプリのパスコードを使って、クイックロック解除をもう一度オンにしてください。",
        "面容 ID、触控 ID或iPhone密码已更改。请使用应用密码，并重新开启快速解锁。",
        "Face ID, Touch ID या iPhone पासकोड बदल गया है। ऐप का पासकोड इस्तेमाल करें और क्विक अनलॉक फिर से चालू करें।"),
    "ios_use_face_id": ("Face IDを使用", "使用面容 ID", "Face ID इस्तेमाल करें"),
    "ios_use_touch_id": ("Touch IDを使用", "使用触控 ID", "Touch ID इस्तेमाल करें"),
    "ios_use_passcode": ("iPhoneのパスコードを使用", "使用iPhone密码", "iPhone पासकोड इस्तेमाल करें"),
    "ios_camera_denied_video": (
        "カメラへのアクセスがないとビデオをオンにできません。iPhoneの設定で許可できます。",
        "没有摄像头权限，无法打开视频。你可以在iPhone设置中允许。",
        "कैमरे की अनुमति के बिना वीडियो चालू नहीं हो सकता। आप इसे iPhone की सेटिंग्ज़ में चालू कर सकते हैं।"),
}
PLIST_JA_ZH_HI = {
    "NSCameraUsageDescription": (
        "相手のQRコードを読み取るため、およびビデオ通話に使用します。",
        "用于扫描他人的二维码以及视频通话。",
        "किसी दूसरे व्यक्ति का QR कोड स्कैन करने और वीडियो कॉल के लिए।"),
    "NSMicrophoneUsageDescription": (
        "音声通話とボイスメッセージに使用します。",
        "用于语音通话和语音消息。",
        "वॉइस कॉल और वॉइस मैसेज के लिए।"),
    "NSLocalNetworkUsageDescription": (
        "同じWi-Fiネットワークにいるときの通話品質を高めるために使用します。",
        "用于在同一 Wi-Fi 网络中提升通话质量。",
        "एक ही वाई-फ़ाई नेटवर्क पर होने पर कॉल की गुणवत्ता बेहतर करने के लिए।"),
    "NSFaceIDUsageDescription": (
        "パスコードを入力せずにSEALERのロックを解除するために使用します。",
        "使用面容 ID 解锁SEALER，无需输入密码。",
        "पासकोड टाइप किए बिना SEALER अनलॉक करने के लिए।"),
}
for _k, _v in EXTRA_JA_ZH_HI.items():
    EXTRA[_k] = EXTRA[_k] + _v
for _k, _v in PLIST_JA_ZH_HI.items():
    PLIST[_k] = PLIST[_k] + _v
# Arabe (22/10/2026): neutro sempre que possivel (يُرجى + nome, «يمكنك»), algarismos 0-9.
EXTRA_AR = {
    "push_new": "لديك رسائل جديدة",
    "ios_open_settings": "فتح الإعدادات",
    "ios_paste_image": "لصق صورة أو GIF",
    "ios_no_image_to_paste": "لا توجد صورة منسوخة.",
    "ios_no_image_to_paste_hint": "في لوحة مفاتيح GIF، يمكنك النقر على صورة GIF لنسخها، ثم اختيار «لصق صورة أو GIF».",
    "ios_no_preview": "لا يُفتح هذا النوع من الملفات داخل التطبيق. يمكنك حفظه.",
    "ios_record_voice": "تسجيل رسالة صوتية",
    "ios_quick_unlock": "بصمة الوجه أو بصمة الإصبع أو رمز دخول iPhone",
    "ios_quick_unlock_hint": "لفتح القفل دون كتابة رمز مرور التطبيق.",
    "ios_bio_unavailable": "غير متاح: لم يُعيَّن رمز دخول على جهاز iPhone هذا.",
    "ios_mic_denied_call": "لا يمكن إجراء المكالمات دون إذن الوصول إلى الميكروفون. يمكنك تفعيله من إعدادات iPhone.",
    "ios_bio_confirm": "يُرجى التأكيد برمز مرور التطبيق. بعد ذلك، سيطلب iPhone بصمة الوجه أو بصمة الإصبع أو رمز الدخول.",
    "ios_bio_changed": "تغيّرت بصمة الوجه أو بصمة الإصبع أو رمز دخول iPhone. يُرجى استخدام رمز مرور التطبيق ثم إعادة تفعيل فتح القفل السريع.",
    "ios_use_face_id": "استخدام بصمة الوجه",
    "ios_use_touch_id": "استخدام بصمة الإصبع",
    "ios_use_passcode": "استخدام رمز دخول iPhone",
    "ios_camera_denied_video": "لا يمكن تشغيل الفيديو دون إذن الوصول إلى الكاميرا. يمكنك السماح بذلك من إعدادات iPhone.",
}
PLIST_AR = {
    "NSCameraUsageDescription": "لمسح رمز QR الخاص بشخص آخر ولمكالمات الفيديو.",
    "NSMicrophoneUsageDescription": "للمكالمات الصوتية والرسائل الصوتية.",
    "NSFaceIDUsageDescription": "لفتح قفل تطبيق SEALER دون كتابة رمز المرور.",
    "NSLocalNetworkUsageDescription": "لتحسين جودة المكالمات عندما تكون على شبكة Wi-Fi نفسها.",
}
for _k, _v in EXTRA_AR.items():
    EXTRA[_k] = EXTRA[_k] + (_v,)
for _k, _v in PLIST_AR.items():
    PLIST[_k] = PLIST[_k] + (_v,)
assert all(len(v) == 10 for v in EXTRA.values()) and all(len(v) == 10 for v in PLIST.values())

ORDER = ["pt-PT", "en", "fr", "es", "de", "it", "ja", "zh-Hans", "hi", "ar"]


def android_text(raw: str) -> str:
    """Tira os escapes do Android (\\' \\" \\n \\@ \\?)."""
    out, i = [], 0
    while i < len(raw):
        ch = raw[i]
        if ch == "\\" and i + 1 < len(raw):
            nxt = raw[i + 1]
            out.append({"n": "\n", "t": "\t"}.get(nxt, nxt))
            i += 2
            continue
        out.append(ch)
        i += 1
    s = "".join(out)
    if len(s) >= 2 and s[0] == '"' and s[-1] == '"':
        s = s[1:-1]
    return s


def ios_format(s: str) -> str:
    # %1$s -> %1$@ (texto). %s -> %@. %d mantem-se. %% mantem-se.
    s = re.sub(r"%(\d+\$)?s", lambda m: "%" + (m.group(1) or "") + "@", s)
    return s


def strings_escape(s: str) -> str:
    return s.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n").replace("\t", "\\t")


def read_android(suffix: str) -> dict:
    path = os.path.join(RES, "values" + suffix, "strings.xml")
    tree = ET.parse(path)
    out = {}
    for el in tree.getroot().findall("string"):
        if el.get("translatable") == "false":
            continue
        text = "".join(el.itertext())
        out[el.get("name")] = ios_format(android_text(text))
    return out


def main() -> int:
    base = read_android("")
    for suffix, lproj in LANGS.items():
        values = dict(base)               # o que faltar numa lingua fica em portugues
        values.update(read_android(suffix) if suffix else {})
        idx = ORDER.index(lproj)
        for k, v in EXTRA.items():
            values[k] = v[idx]
        d = os.path.join(OUT, lproj + ".lproj")
        os.makedirs(d, exist_ok=True)
        with open(os.path.join(d, "Localizable.strings"), "w", encoding="utf-8") as f:
            f.write("/* Gerado por scripts/strings-ios.py a partir do Android. Nao editar a mao. */\n")
            for k in sorted(values):
                f.write(f'"{k}" = "{strings_escape(values[k])}";\n')
        with open(os.path.join(d, "InfoPlist.strings"), "w", encoding="utf-8") as f:
            f.write("/* Gerado por scripts/strings-ios.py. Nao editar a mao. */\n")
            for k, v in PLIST.items():
                f.write(f'"{k}" = "{strings_escape(v[idx])}";\n')
        print(f"{lproj}: {len(values)} textos")
    return 0


if __name__ == "__main__":
    sys.exit(main())
