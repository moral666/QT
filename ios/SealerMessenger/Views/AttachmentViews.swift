import ImageIO
import SwiftUI
import UIKit
import UniformTypeIdentifiers

// ======================================================================== preparar

/// Tira os metadados de um PNG, WebP ou GIF sem voltar a gravar a imagem (fica igual, com a
/// transparencia e a animacao). So passam os blocos precisos para a mostrar. Igual ao `MetaStrip`
/// do Android.
enum MetaStrip {
    // So passa o que e preciso para mostrar a imagem. Tudo o resto sai, conhecido ou nao: textos,
    // datas, EXIF, XMP, a origem e as edicoes (C2PA) e o perfil de cor, que pode trazer o modelo e
    // o numero de serie do ecra onde a imagem foi feita.
    private static let pngKeep: Set<String> = [
        "IHDR", "PLTE", "IDAT", "IEND", "tRNS", "gAMA", "cHRM", "sRGB", "cICP", "mDCV", "cLLI", "acTL", "fcTL", "fdAT",
    ]
    private static let webpKeep: Set<String> = ["VP8 ", "VP8L", "VP8X", "ALPH", "ANIM", "ANMF"]
    private static let frameKeep: Set<String> = ["VP8 ", "VP8L", "ALPH"]

    /// As marcas do VP8X que ficam: animada (0x02) e com transparencia (0x10).
    private static let vp8xKeep: UInt8 = 0x12

    /// A mesma imagem sem os metadados, ou `nil` se estiver estragada.
    static func strip(_ d: Data, mime: String) -> Data? {
        let b = [UInt8](d)
        switch mime {
        case "image/png": return png(b)
        case "image/webp": return webp(b)
        case "image/gif": return gif(b)
        default: return d
        }
    }

    /// Imagem parada com perfil de cor: sem ele as cores mudavam, e por isso volta a gravar-se.
    /// Nas animadas o perfil sai.
    static func needsReencode(_ d: Data, mime: String) -> Bool {
        let b = [UInt8](d)
        var types: Set<String> = []
        switch mime {
        case "image/png":
            _ = pngChunks(b) { type, _ in types.insert(type) }
            return types.contains("iCCP") && !types.contains("acTL")
        case "image/webp":
            _ = riffChunks(b, from: 12, to: b.count) { type, _ in types.insert(type) }
            return types.contains("ICCP") && !types.contains("ANIM")
        default:
            return false
        }
    }

    private static func tag(_ b: [UInt8], _ i: Int) -> String {
        String(decoding: b[i..<(i + 4)], as: UTF8.self)
    }

    private static func le32(_ b: [UInt8], _ i: Int) -> Int {
        Int(b[i]) | Int(b[i + 1]) << 8 | Int(b[i + 2]) << 16 | Int(b[i + 3]) << 24
    }

    private static func le32Bytes(_ n: Int) -> [UInt8] {
        [UInt8(n & 0xFF), UInt8(n >> 8 & 0xFF), UInt8(n >> 16 & 0xFF), UInt8(n >> 24 & 0xFF)]
    }

    /// Chama `each` com o tipo e o lugar de cada bloco, ate ao IEND. `false`: nao chega la.
    private static func pngChunks(_ b: [UInt8], each: (String, Range<Int>) -> Void) -> Bool {
        var i = 8
        while i + 12 <= b.count {
            let len = Int(b[i]) << 24 | Int(b[i + 1]) << 16 | Int(b[i + 2]) << 8 | Int(b[i + 3])
            let end = i + 12 + len
            guard end <= b.count else { return false }
            let type = tag(b, i + 4)
            each(type, i..<end)
            if type == "IEND" { return true }
            i = end
        }
        return false
    }

    private static func png(_ b: [UInt8]) -> Data? {
        guard b.count >= 8 else { return nil }
        var out = Data(b[0..<8])
        let whole = pngChunks(b) { type, r in
            if pngKeep.contains(type) { out.append(contentsOf: b[r]) }
        }
        return whole ? out : nil
    }

    /// O mesmo para os blocos de um RIFF, entre `from` e `to`. O ultimo pode vir sem o byte de acerto.
    private static func riffChunks(_ b: [UInt8], from: Int, to: Int, each: (String, Range<Int>) -> Void) -> Bool {
        var i = from
        while i + 8 <= to {
            let len = le32(b, i + 4)
            guard i + 8 + len <= to else { return false }
            let end = min(to, i + 8 + len + (len & 1))
            each(tag(b, i), i..<end)
            i = end
        }
        return true
    }

    private static func webp(_ b: [UInt8]) -> Data? {
        guard b.count >= 12 else { return nil }
        var body: [UInt8] = []
        var frames = true
        let whole = riffChunks(b, from: 12, to: b.count) { type, r in
            guard webpKeep.contains(type) else { return }
            if type == "VP8X", r.count > 8 {
                var chunk = Array(b[r])
                chunk[8] &= vp8xKeep
                body.append(contentsOf: chunk)
            } else if type == "ANMF", r.count >= 24 {
                // Cada imagem de uma animacao tem 16 bytes de posicao e tempo, e blocos la dentro.
                let inner = r.lowerBound + 24
                var frame = Array(b[(r.lowerBound + 8)..<inner])
                let end = r.lowerBound + 8 + le32(b, r.lowerBound + 4)
                let ok = riffChunks(b, from: inner, to: end) { t, f in
                    if frameKeep.contains(t) { frame.append(contentsOf: b[f]) }
                }
                if !ok { frames = false }
                body.append(contentsOf: Array("ANMF".utf8) + le32Bytes(frame.count) + frame)
                if frame.count & 1 == 1 { body.append(0) }
            } else {
                body.append(contentsOf: b[r])
            }
        }
        guard whole, frames else { return nil }
        var out = Data("RIFF".utf8)
        out.append(contentsOf: le32Bytes(body.count + 4))
        out.append(contentsOf: Array("WEBP".utf8))
        out.append(contentsOf: body)
        return out
    }

    /// GIF: ficam as imagens, os tempos e o numero de repeticoes. Saem os comentarios, o XMP e tudo o
    /// que os programas la poem. Muitos GIFs da Internet acabam a meio: com pelo menos uma imagem
    /// inteira, servem.
    private static func gif(_ b: [UInt8]) -> Data? {
        guard b.count >= 13, tag(b, 0) == "GIF8" else { return nil }
        func table(_ flags: UInt8) -> Int { flags & 0x80 == 0 ? 0 : 3 * (2 << Int(flags & 7)) }
        /// O fim dos sub-blocos que comecam em `i`, ou `nil` se o ficheiro acabar antes.
        func blocksEnd(_ i: Int) -> Int? {
            var p = i
            while p < b.count {
                let n = Int(b[p])
                p += n + 1
                if n == 0 { return p }
            }
            return nil
        }
        var i = 13 + table(b[10])
        guard i <= b.count else { return nil }
        var out = Data(b[0..<i])
        var images = 0
        while i < b.count {
            let image = b[i] == 0x2C
            var keep = image
            var data = 0
            if image {
                guard i + 11 <= b.count else { break }
                data = i + 11 + table(b[i + 9])
            } else if b[i] == 0x21, i + 3 < b.count {
                let loop = b[i + 1] == 0xFF && b[i + 2] == 11 && i + 14 < b.count
                    && ["NETSCAPE2.0", "ANIMEXTS1.0"].contains(String(decoding: b[(i + 3)..<(i + 14)], as: UTF8.self))
                keep = b[i + 1] == 0xF9 || loop
                data = i + 2
            } else {
                break   // O fim (0x3B), ou lixo: o que vier a seguir nao faz parte da imagem.
            }
            guard let end = blocksEnd(data) else { break }
            if keep { out.append(contentsOf: b[i..<end]) }
            if image { images += 1 }
            i = end
        }
        guard images > 0 else { return nil }
        out.append(0x3B)
        return out
    }
}

enum ImagePrepError: Error {
    case tooBig
    case unreadable
}

/// Ficheiro temporario pronto a cifrar pelo Rust (apagar depois de `attachmentCreate`).
struct PreparedImage: Sendable {
    let url: URL
    let mime: String
    let width: UInt32
    let height: UInt32
}

/// Prepara uma imagem para enviar, tudo no iPhone (mesmas regras que a app Android):
///  - GIF: as mesmas imagens (para continuar animado), sem os metadados;
///  - fotos: reduzidas para 1600 px no lado maior e JPEG 80 (~300 KB), ou, com
///    "qualidade original", ate 4096 px e JPEG 92;
///  - PNG/WebP colados ou em qualidade original: a mesma imagem, sem os metadados (`MetaStrip`,
///    desde a 0.9.23; antes iam tal como estavam). Com perfil de cor, um PNG novo em sRGB.
/// Voltar a gravar a foto apaga os metadados (incluindo a localizacao GPS).
enum ImagePrep {
    static let maxBytes = 25 * 1024 * 1024

    /// O tipo verdadeiro, pelos primeiros bytes.
    static func sniffMime(_ d: Data) -> String? {
        let h = [UInt8](d.prefix(16))
        guard h.count >= 12 else { return nil }
        func at(_ i: Int, _ s: String) -> Bool { Array(s.utf8).enumerated().allSatisfy { h[i + $0.offset] == $0.element } }
        if at(0, "GIF87a") || at(0, "GIF89a") { return "image/gif" }
        if h[0] == 0x89 && at(1, "PNG") { return "image/png" }
        if h[0] == 0xFF && h[1] == 0xD8 && h[2] == 0xFF { return "image/jpeg" }
        if at(0, "RIFF") && at(8, "WEBP") { return "image/webp" }
        if at(4, "ftyp") { return "image/heic" }   // HEIC/HEIF: convertido para JPEG
        return nil
    }

    static func prepare(_ data: Data, original: Bool, keepAsIs: Bool) throws -> PreparedImage {
        guard let mime = sniffMime(data) else { throw ImagePrepError.unreadable }
        let asIs = mime == "image/gif" || ((original || keepAsIs) && (mime == "image/png" || mime == "image/webp"))
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("envio-\(UUID().uuidString)")
        if asIs {
            guard data.count <= maxBytes else { throw ImagePrepError.tooBig }
            let recolor = MetaStrip.needsReencode(data, mime: mime)
            let type = recolor ? "image/png" : mime
            let image: Data? = try recolor ? UIImage(cgImage: redraw(scaled(data, maxPixel: 4096), opaque: false)).pngData() : data
            // Data, aparelho e as vezes a localizacao: fora. Sem perfil de cor, a imagem fica igual, bit a bit.
            guard let image, let clean = MetaStrip.strip(image, mime: type) else { throw ImagePrepError.unreadable }
            guard clean.count <= maxBytes else { throw ImagePrepError.tooBig }
            try clean.write(to: url, options: [.atomic, .completeFileProtection])
            let (w, h) = pixelSize(clean)
            return PreparedImage(url: url, mime: type, width: w, height: h)
        }
        let flat = try flatten(scaled(data, maxPixel: original ? 4096 : 1600))
        guard let jpeg = UIImage(cgImage: flat).jpegData(compressionQuality: original ? 0.92 : 0.8) else {
            throw ImagePrepError.unreadable
        }
        guard jpeg.count <= maxBytes else { throw ImagePrepError.tooBig }
        try jpeg.write(to: url, options: [.atomic, .completeFileProtection])
        return PreparedImage(url: url, mime: "image/jpeg", width: UInt32(flat.width), height: UInt32(flat.height))
    }

    /// A imagem com a rotacao da camara aplicada e, no maximo, `maxPixel` no lado maior.
    private static func scaled(_ data: Data, maxPixel: Int) throws -> CGImage {
        let opts: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixel,
            kCGImageSourceShouldCacheImmediately: true,
        ]
        guard let src = CGImageSourceCreateWithData(data as CFData, nil),
              let cg = CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary) else { throw ImagePrepError.unreadable }
        return cg
    }

    private static func pixelSize(_ data: Data) -> (UInt32, UInt32) {
        guard let src = CGImageSourceCreateWithData(data as CFData, nil),
              let p = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any] else { return (1, 1) }
        let w = (p[kCGImagePropertyPixelWidth] as? Int) ?? 1
        let h = (p[kCGImagePropertyPixelHeight] as? Int) ?? 1
        return (UInt32(max(w, 1)), UInt32(max(h, 1)))
    }

    /// Pronta para JPEG, que nao tem transparencia. Dos perfis de cor so ficam os do sistema, iguais em
    /// todos os iPhones: outro qualquer pode trazer o modelo e o numero de serie de um ecra.
    private static func flatten(_ cg: CGImage) throws -> CGImage {
        let solid: [CGImageAlphaInfo] = [.none, .noneSkipFirst, .noneSkipLast]
        let known = [CGColorSpace.sRGB as String, CGColorSpace.displayP3 as String]
        if solid.contains(cg.alphaInfo), let name = cg.colorSpace?.name as String?, known.contains(name) { return cg }
        return try redraw(cg, opaque: true)
    }

    /// A mesma imagem desenhada de novo, em sRGB. `opaque`: fundo branco em vez de transparente.
    private static func redraw(_ cg: CGImage, opaque: Bool) throws -> CGImage {
        let size = CGSize(width: cg.width, height: cg.height)
        let fmt = UIGraphicsImageRendererFormat()
        fmt.scale = 1
        fmt.opaque = opaque
        fmt.preferredRange = .standard
        let img = UIGraphicsImageRenderer(size: size, format: fmt).image { ctx in
            if opaque {
                UIColor.white.setFill()
                ctx.fill(CGRect(origin: .zero, size: size))
            }
            UIImage(cgImage: cg).draw(in: CGRect(origin: .zero, size: size))
        }
        guard let out = img.cgImage else { throw ImagePrepError.unreadable }
        return out
    }
}

// ========================================================================== mostrar

/// As contas das imagens recebidas, antes de as abrir (1.2.0). Um ficheiro com poucos KB pode ter
/// dezenas de milhares de pixeis de lado, ou muitas imagens grandes la dentro.
enum ImageLimits {
    /// Memoria maxima para os fotogramas de uma animacao, ja reduzidos.
    static let maxAnimationBytes = 48 * 1024 * 1024
    /// Pixeis de cada imagem do ficheiro (as que as apps enviam tem no maximo 4096 x 4096).
    static let maxSourcePixels = 64_000_000
    /// So estes formatos (o tipo que o iOS encontrou no ficheiro, nao o que quem enviou diz).
    static let types: Set<String> = ["public.jpeg", "public.png", "com.compuserve.gif", "org.webmproject.webp",
                                     "public.heic", "public.heif"]

    /// Uma imagem do ficheiro com estas dimensoes pode abrir-se?
    static func allowed(width: Int, height: Int) -> Bool {
        guard width > 0, height > 0 else { return false }
        let (pixels, overflow) = width.multipliedReportingOverflow(by: height)
        return !overflow && pixels <= maxSourcePixels
    }

    /// Bytes em memoria depois de reduzida a `maxPixel` no lado maior.
    static func shownBytes(width: Int, height: Int, maxPixel: Int) -> Int {
        let k = min(1, Double(maxPixel) / Double(max(width, height, 1)))
        return max(1, Int((Double(width) * k).rounded(.up))) * max(1, Int((Double(height) * k).rounded(.up))) * 4
    }

    /// De quantos em quantos fotogramas mostrar, somando o tamanho de cada um (podem ser diferentes).
    static func step(frameBytes: [Int]) -> Int {
        let total = frameBytes.reduce(0.0) { $0 + Double($1) }
        return max(1, Int((total / Double(maxAnimationBytes)).rounded(.up)))
    }
}

/// Descodifica para o ecra, reduzida a `maxPixel` (e animada, se for um GIF).
/// As imagens em claro so existem em memoria.
enum ImageDecode {
    /// So os formatos conhecidos, com o tamanho de cada imagem visto antes de a abrir (1.2.0).
    /// `mine`: escolhida neste iPhone (as fotos das camaras atuais podem passar do limite).
    static func image(_ data: Data, maxPixel: Int, mine: Bool = false) -> UIImage? {
        guard ImagePrep.sniffMime(data) != nil, let src = CGImageSourceCreateWithData(data as CFData, nil),
              let type = CGImageSourceGetType(src) as String?, ImageLimits.types.contains(type) else { return nil }
        /// Memoria do fotograma `i` ja reduzido; `nil` se nao se puder abrir.
        func shownBytes(_ i: Int) -> Int? {
            guard let p = CGImageSourceCopyPropertiesAtIndex(src, i, nil) as? [CFString: Any],
                  let w = p[kCGImagePropertyPixelWidth] as? Int, let h = p[kCGImagePropertyPixelHeight] as? Int,
                  mine || ImageLimits.allowed(width: w, height: h) else { return nil }
            return ImageLimits.shownBytes(width: w, height: h, maxPixel: maxPixel)
        }
        guard shownBytes(0) != nil else { return nil }
        let opts: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixel,
            kCGImageSourceShouldCacheImmediately: true,
        ]
        let count = CGImageSourceGetCount(src)
        guard count > 1 else {
            guard let cg = CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary) else { return nil }
            return UIImage(cgImage: cg)
        }
        // O tamanho de cada fotograma, e nao so o do primeiro (0 = nao se abre).
        let sizes = (0..<count).map { shownBytes($0) ?? 0 }
        let step = ImageLimits.step(frameBytes: sizes)
        var frames: [UIImage] = []
        var used = 0
        var duration = 0.0
        var i = 0
        while i < count {
            if sizes[i] > 0, used + sizes[i] <= ImageLimits.maxAnimationBytes,
               let cg = CGImageSourceCreateThumbnailAtIndex(src, i, opts as CFDictionary) {
                used += cg.bytesPerRow * cg.height   // o que gasta mesmo
                frames.append(UIImage(cgImage: cg))
            }
            for j in i..<min(i + step, count) { duration += frameDelay(src, j) }
            i += step
        }
        guard !frames.isEmpty else { return nil }
        return UIImage.animatedImage(with: frames, duration: duration > 0 ? duration : Double(frames.count) * 0.1)
    }

    private static func frameDelay(_ src: CGImageSource, _ i: Int) -> Double {
        guard let p = CGImageSourceCopyPropertiesAtIndex(src, i, nil) as? [CFString: Any] else { return 0.1 }
        let gif = p[kCGImagePropertyGIFDictionary] as? [CFString: Any]
        let webp = p[kCGImagePropertyWebPDictionary] as? [CFString: Any]
        let d = (gif?[kCGImagePropertyGIFUnclampedDelayTime] as? Double)
            ?? (gif?[kCGImagePropertyGIFDelayTime] as? Double)
            ?? (webp?[kCGImagePropertyWebPUnclampedDelayTime] as? Double)
            ?? (webp?[kCGImagePropertyWebPDelayTime] as? Double)
            ?? 0.1
        return d < 0.02 ? 0.1 : d   // como os navegadores: atrasos quase nulos passam a 0,1 s
    }

    /// UIImage e imutavel; o involucro so serve para atravessar a tarefa em segundo plano.
    private struct Decoded: @unchecked Sendable { let image: UIImage? }

    static func decode(_ data: Data, maxPixel: Int, mine: Bool = false) async -> UIImage? {
        await Task.detached(priority: .userInitiated) { Decoded(image: image(data, maxPixel: maxPixel, mine: mine)) }.value.image
    }
}

/// UIImageView dentro do SwiftUI: e o que faz os GIFs mexerem (o Image do SwiftUI so
/// mostra o primeiro fotograma).
struct AnimatedImageView: UIViewRepresentable {
    let image: UIImage
    var contentMode: UIView.ContentMode = .scaleAspectFill

    func makeUIView(context: Context) -> UIImageView {
        let v = UIImageView()
        v.clipsToBounds = true
        for axis in [NSLayoutConstraint.Axis.horizontal, .vertical] {
            v.setContentCompressionResistancePriority(.defaultLow, for: axis)
            v.setContentHuggingPriority(.defaultLow, for: axis)
        }
        return v
    }

    func updateUIView(_ v: UIImageView, context: Context) {
        v.contentMode = contentMode
        if v.image !== image { v.image = image }
    }
}

/// Conteudo de uma bolha com imagem/GIF: a imagem, ou o estado da descarga.
struct AttachmentContent: View {
    let m: ChatMessage
    let att: AttachmentInfo
    let progress: Double?
    let load: (ChatMessage) async -> Data?
    let onOpen: () -> Void
    @State private var image: UIImage?

    private var ready: Bool { m.outgoing || att.state == .ready }

    var body: some View {
        // Proporcao limitada: nem bolhas gigantes nem tiras finas.
        let ratio = att.width > 0 && att.height > 0 ? min(max(Double(att.width) / Double(att.height), 0.5), 2) : 1
        ZStack {
            Color.black.opacity(0.08)
            if let image {
                AnimatedImageView(image: image)
            }
            if att.state == .uploading || att.state == .downloading {
                ZStack {
                    Circle().fill(Color.black.opacity(0.45)).frame(width: 56, height: 56)
                    if let progress, progress > 0 {
                        Circle().stroke(Color.white.opacity(0.3), lineWidth: 4).frame(width: 40, height: 40)
                        Circle().trim(from: 0, to: progress)
                            .stroke(Color.white, style: StrokeStyle(lineWidth: 4, lineCap: .round))
                            .rotationEffect(.degrees(-90))
                            .frame(width: 40, height: 40)
                    } else {
                        ProgressView().tint(.white)
                    }
                }
            }
            if let problem {
                VStack {
                    if image != nil { Spacer() }
                    Text(problem)
                        .font(.system(size: 13)).foregroundStyle(.white).multilineTextAlignment(.center)
                        .padding(8).frame(maxWidth: .infinity)
                        .background(Color.black.opacity(0.55))
                }
            }
        }
        .frame(width: 240, height: 240 / ratio)
        .clipShape(RoundedRectangle(cornerRadius: 12))
        .contentShape(Rectangle())
        .onTapGesture { if image != nil { onOpen() } }
        .accessibilityLabel(att.mime == "image/gif" ? "GIF" : s("t_imagem"))
        .task(id: "\(m.messageId)-\(ready)") {
            guard ready, image == nil, let d = await load(m) else { return }
            image = await ImageDecode.decode(d, maxPixel: 720)
        }
    }

    private var problem: String? {
        switch att.state {
        case .expired: return s("t_a_imagem_ja_nao_esta_disponivel")
        case .failed: return m.outgoing ? s("t_nao_foi_possivel_enviar") : s("t_nao_foi_possivel_receber_a_imagem")
        default: return nil
        }
    }
}

/// Imagem em ecra inteiro (toque para fechar).
struct AttachmentViewer: View {
    let m: ChatMessage
    let load: (ChatMessage) async -> Data?
    @Environment(\.dismiss) private var dismiss
    @State private var image: UIImage?

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if let image {
                AnimatedImageView(image: image, contentMode: .scaleAspectFit).ignoresSafeArea()
            } else {
                ProgressView().tint(.white)
            }
        }
        .contentShape(Rectangle())
        .onTapGesture { dismiss() }
        .task {
            guard let d = await load(m) else { return }
            image = await ImageDecode.decode(d, maxPixel: 2048)
        }
    }
}

/// Imagem escolhida (galeria ou colada) a espera de confirmacao.
struct PickedImage: Identifiable {
    let id = UUID()
    let data: Data
    /// Colada (ex.: GIF/autocolante de um teclado): PNG/WebP vao como estao.
    let pasted: Bool
}

/// Pre-visualizacao antes de enviar, com a opcao de qualidade original.
struct SendImageSheet: View {
    let picked: PickedImage
    let onSend: (Bool) -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.chat) private var c
    @State private var original = false
    @State private var preview: UIImage?

    private var isGif: Bool { ImagePrep.sniffMime(picked.data) == "image/gif" }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(isGif ? s("t_enviar_gif") : s("t_enviar_imagem")).font(Jakarta.font(22, .bold))
            Group {
                if let preview {
                    AnimatedImageView(image: preview, contentMode: .scaleAspectFit)
                } else {
                    ProgressView()
                }
            }
            .frame(maxWidth: .infinity).frame(height: 300)
            .clipShape(RoundedRectangle(cornerRadius: 12))
            if !isGif {
                Toggle(isOn: $original) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(s("t_qualidade_original"))
                        Text(original ? s("t_mais_nitida_mas_gasta_mais_dados") : s("t_comprimida_envia_mais_depressa_e_gasta"))
                            .font(.sBodySmall).foregroundStyle(c.onSurfaceVariant)
                    }
                }
                .tint(c.primary)
            }
            Text(s("t_cifrada_no_teu_telemovel_antes_de"))
                .font(.footnote).foregroundStyle(c.onSurfaceVariant)
            HStack {
                Spacer()
                Button(s("t_cancelar")) { dismiss() }
                Button(s("t_enviar")) {
                    onSend(original)
                    dismiss()
                }
                .padding(.leading, 16)
            }
            .font(Jakarta.font(15, .semibold))
        }
        .padding(24)
        .presentationDetents([.large])
        .presentationBackground(c.surface)
        .task { preview = await ImageDecode.decode(picked.data, maxPixel: 1200, mine: true) }
    }
}


// ========================================================================= ficheiros

/// Bolha de um ficheiro: icone com a extensao, nome, tamanho e estado. Tocar abre as opcoes.
struct FileContent: View {
    let m: ChatMessage
    let att: AttachmentInfo
    let progress: Double?
    let onOpen: () -> Void
    @Environment(\.chat) private var c

    var body: some View {
        let name = att.fileName ?? "ficheiro"
        let ready = m.outgoing || att.state == .ready
        let busy = att.state == .uploading || att.state == .downloading
        let ext = fileExtension(name)
        let size = formatSize(Int64(att.size))
        let subtitle: String = {
            switch att.state {
            case .expired: return s("t_ja_nao_esta_disponivel_passaram_mais")
            case .failed: return m.outgoing ? s("t_nao_foi_possivel_enviar") : s("t_nao_foi_possivel_receber")
            case .uploading, .downloading: return "… " + size
            default: return ext.isEmpty ? size : "\(size) · \(ext)"
            }
        }()
        Button { if ready { onOpen() } } label: {
            HStack(spacing: 10) {
                ZStack {
                    RoundedRectangle(cornerRadius: 10).fill(c.primary.opacity(0.15))
                    if busy {
                        if let progress, progress > 0 {
                            ProgressView(value: progress).progressViewStyle(.circular).tint(c.primary)
                        } else {
                            ProgressView().tint(c.primary)
                        }
                    } else {
                        Text(ext.isEmpty ? "📄" : ext).font(Jakarta.font(ext.isEmpty ? 20 : 11, .bold)).foregroundStyle(c.primary).lineLimit(1)
                    }
                }
                .frame(width: 44, height: 44)
                VStack(alignment: .leading, spacing: 2) {
                    Text(name).font(.sBodyMedium).foregroundStyle(c.bubbleText).lineLimit(2).multilineTextAlignment(.leading)
                    Text(subtitle).font(.system(size: 12)).foregroundStyle(c.bubbleMeta).lineLimit(2)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(10)
            .frame(width: 250)
            .background(RoundedRectangle(cornerRadius: 12).fill(Color.black.opacity(0.06)))
        }
        .buttonStyle(.plain)
    }
}

/// Opcoes de um ficheiro: ver dentro da app (Quick Look) ou guardar onde o utilizador escolher.
/// As paginas web, SVG e webarchive so se guardam (`FilePreview.canShow`).
struct FileActionsView: View {
    let m: ChatMessage
    let load: (ChatMessage) async -> Data?
    @State private var url: URL?
    @State private var failed = false
    @State private var canShow = true
    @State private var exporting = false
    @State private var saved: Bool?
    @Environment(\.dismiss) private var dismiss
    @Environment(\.chat) private var c

    var body: some View {
        let name = m.attachment?.fileName ?? "ficheiro"
        NavigationStack {
            Group {
                if let url, canShow {
                    QuickLookView(url: url).ignoresSafeArea(edges: .bottom)
                } else if url != nil {
                    Text(s("ios_no_preview")).font(.sBodyMedium).multilineTextAlignment(.center).padding()
                } else if failed {
                    Text(s("t_nao_foi_possivel_abrir_o_ficheiro")).font(.sBodyMedium).padding()
                } else {
                    ProgressView()
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .navigationTitle(name)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(s("t_fechar")) { dismiss() } }
                ToolbarItem(placement: .primaryAction) { Button(s("t_guardar")) { exporting = true }.disabled(url == nil) }
            }
        }
        .sheet(isPresented: $exporting) {
            if let url { ExportPicker(url: url) { ok in exporting = false; saved = ok ? true : nil }.ignoresSafeArea() }
        }
        .alert(s("t_ficheiro_guardado"), isPresented: Binding(get: { saved == true }, set: { if !$0 { saved = nil } })) {
            Button("OK", role: .cancel) {}
        }
        .task {
            guard url == nil, let data = await load(m) else { failed = url == nil; return }
            canShow = FilePreview.canShow(data, name: name)
            do { url = try FilePreview.write(data, name: name) } catch { failed = true }
        }
        .onDisappear { if let u = url { FilePreview.remove(u) } }
    }
}

// ============================================================================== voz

/// Mensagem de voz na conversa: tocar / pausar, progresso e duracao.
struct VoiceContent: View {
    let m: ChatMessage
    let att: AttachmentInfo
    let progress: Double?
    let load: (ChatMessage) async -> Data?
    @StateObject private var player = VoicePlayer()
    @State private var data: Data?
    @Environment(\.chat) private var c

    var body: some View {
        let ready = m.outgoing || att.state == .ready
        let total = Int64(att.width)   // duracao em ms (ver o Rust)
        let busy = att.state == .uploading || att.state == .downloading
        let problem: String? = {
            switch att.state {
            case .expired: return s("t_ja_nao_esta_disponivel_passaram_mais")
            case .failed: return m.outgoing ? s("t_nao_foi_possivel_enviar") : s("t_nao_foi_possivel_receber")
            default: return nil
            }
        }()
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 10) {
                Button { if let data { player.toggle(data) } } label: {
                    ZStack {
                        Circle().fill(c.primary)
                        if busy && data == nil {
                            ProgressView().tint(.white)
                        } else {
                            Image(systemName: player.playing ? "pause.fill" : "play.fill").foregroundStyle(.white)
                        }
                    }
                    .frame(width: 40, height: 40)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(s("t_ouvir"))
                VStack(alignment: .leading, spacing: 4) {
                    ProgressView(value: total > 0 ? min(1, Double(player.positionMs) / Double(total)) : 0).tint(c.primary)
                    Text(player.playing || player.positionMs > 0 ? formatVoice(player.positionMs) : formatVoice(total))
                        .font(.sLabelSmall).foregroundStyle(c.bubbleMeta)
                }
            }
            if let problem { Text(problem).font(.sLabelSmall).foregroundStyle(c.error) }
        }
        .padding(6)
        .frame(width: 230)
        .task(id: "\(m.messageId)-\(ready)") {
            guard ready, data == nil else { return }
            data = await load(m)
        }
        .onDisappear { player.stop() }
    }
}
