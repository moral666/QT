/**
 * Neve de Natal, até 5 de janeiro de 2027.
 *
 * Fica toda nesta pasta e liga-se por fora ao que a página já tem, sem mudar
 * nada: a neve cai, acumula-se em cima do nome, dos botões e no fundo do
 * ecrã, e varre-se com o rato ou com o dedo. No logótipo:
 *   - com o 3D, a neve é uma peça 3D em cima da aresta (neveLogo3d.js) e sai
 *     toda de uma vez quando o logótipo roda;
 *   - com a imagem estática, é desenhada aqui em cima do contorno da imagem.
 * O botão do floco desliga-a. Com "reduzir movimento" não aparece.
 */
import './neve.css';
import { L } from '../i18n.js';

const ATE = new Date(2027, 0, 6);
const RAIO = 26; // tamanho do "pincel" do rato, em px
const GRAV = 1100; // px/s²
const VOL = 12; // neve levada por cada bola atirada pelo rato
const MAX_BOLAS = 1200;
const PESO = [0.1, 0.2, 0.4, 0.2, 0.1];

const root = document.documentElement;
const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)');

if (new Date() < ATE && !reducedMotion.matches) iniciar();

function iniciar() {
  const cv = document.createElement('canvas');
  cv.className = 'neve';
  cv.setAttribute('aria-hidden', 'true');
  const ctx = cv.getContext('2d');

  let W = 0, H = 0, dpr = 1, antes = 0;
  let sup = [], flocos = [], bolas = [];
  let ligada = true, aCorrer = false, acum = 0, ultimo = null;
  let logo2d = null, logo3d = null;

  const RU = Array.from({ length: 512 }, () => Math.random());
  const ruido = (x) => {
    const i = Math.floor(x), f = x - i, u = f * f * (3 - 2 * f);
    return RU[i & 511] * (1 - u) + RU[(i + 1) & 511] * u;
  };

  /* ---------- onde a neve pousa ---------- */

  function topos(w, h, d, top, limiar) {
    const base = new Float32Array(w).fill(NaN);
    for (let x = 0; x < w; x++) {
      for (let y = 0; y < h; y++) {
        if (d[(y * w + x) * 4 + 3] > limiar) { base[x] = top + y; break; }
      }
    }
    return base;
  }

  function contornoImagem(img) {
    const r = img.getBoundingClientRect();
    const w = Math.round(r.width), h = Math.round(r.height);
    if (w < 10 || h < 10 || !img.naturalWidth) return null;
    const oc = document.createElement('canvas');
    oc.width = w; oc.height = h;
    const o = oc.getContext('2d', { willReadFrequently: true });
    o.drawImage(img, 0, 0, w, h);
    let d;
    try { d = o.getImageData(0, 0, w, h).data; } catch { return null; }
    return { x0: r.left + scrollX, base: topos(w, h, d, r.top + scrollY, 140), top: r.top + scrollY };
  }

  function contornoTexto(el) {
    const rg = document.createRange();
    rg.selectNodeContents(el);
    const r = rg.getBoundingClientRect();
    const cs = getComputedStyle(el);
    const w = Math.ceil(r.width) + 4, h = Math.ceil(r.height) + 4;
    if (w < 10 || h < 10) return null;
    const oc = document.createElement('canvas');
    oc.width = w; oc.height = h;
    const o = oc.getContext('2d', { willReadFrequently: true });
    o.font = `${cs.fontStyle} ${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;
    o.letterSpacing = cs.letterSpacing;
    const m = o.measureText(el.textContent);
    o.fillText(el.textContent, 0, m.fontBoundingBoxAscent);
    const base = topos(w, h, o.getImageData(0, 0, w, h).data, r.top + scrollY, 110);
    // Só os topos das letras: nada no pé do L nem nas curvas de baixo.
    let alto = Infinity;
    for (const v of base) if (v < alto) alto = v;
    const lim = alto + 0.22 * parseFloat(cs.fontSize);
    for (let x = 0; x < w; x++) if (base[x] > lim) base[x] = NaN;
    return { x0: r.left + scrollX, base };
  }

  function contornoPilula(el) {
    const r = el.getBoundingClientRect();
    const w = Math.round(r.width);
    if (w < 10) return null;
    const rad = Math.min(r.height / 2, parseFloat(getComputedStyle(el).borderTopLeftRadius) || 0);
    const base = new Float32Array(w);
    for (let x = 0; x < w; x++) {
      const c = x + 0.5, e = Math.max(rad - c, c - (w - rad), 0);
      base[x] = r.top + scrollY + (e > 0 ? rad - Math.sqrt(Math.max(0, rad * rad - e * e)) : 0);
    }
    return { x0: r.left + scrollX, base };
  }

  const nova = (c, max) => ({ x0: Math.round(c.x0), base: c.base, h: new Float32Array(c.base.length), max, fixa: false, dy: 0 });

  // Neve inicial: mais alta onde a superfície é plana, arredondada nas pontas.
  function encher(s, alt, ondas, semente) {
    const b = s.base, n = b.length;
    let i = 0;
    while (i < n) {
      if (isNaN(b[i])) { i++; continue; }
      let j = i;
      while (j + 1 < n && !isNaN(b[j + 1]) && Math.abs(b[j + 1] - b[j]) <= 3) j++;
      const len = j - i + 1;
      for (let k = i; k <= j; k++) {
        const u = len > 1 ? ((k - i) / (len - 1)) * 2 - 1 : 0;
        const ponta = Math.sqrt(Math.max(0, 1 - Math.pow(Math.abs(u), 4)));
        const a = Math.max(k - 2, i), z = Math.min(k + 2, j);
        const incl = z > a ? Math.abs((b[z] - b[a]) / (z - a)) : 0;
        const plano = Math.max(0, 1 - incl / 3);
        const onda = 1 + ondas * (ruido(k * 0.014 + semente) - 0.5) * 2;
        s.h[k] = alt * ponta * plano * onda * Math.min(1, len / (alt * 2.2));
      }
      i = j + 1;
    }
  }

  // Montes de neve nos cantos de baixo, só onde não tapam texto nem botões.
  function chao() {
    const s = { x0: 0, base: new Float32Array(W).fill(H), h: new Float32Array(W), max: H * 0.3, fixa: true, dy: 0 };
    const livre = new Float32Array(W).fill(1);
    const tapar = [...document.querySelectorAll('.hero h1, .hero p, .hero .lang, .hero .stage, .list .group')];
    for (const el of tapar) {
      const r = el.getBoundingClientRect();
      if (!r.width || r.top > H || r.bottom < H * 0.55) continue; // só o que está na parte de baixo do ecrã
      const a = Math.floor(r.left - 24), z = Math.ceil(r.right + 24);
      for (let x = Math.max(0, a - 60); x < Math.min(W, z + 60); x++) {
        const d = x < a ? a - x : x > z ? x - z : 0;
        livre[x] = Math.min(livre[x], d / 60);
      }
    }
    const escala = Math.min(1, W / 900);
    for (let x = 0; x < W; x++) {
      const u = x / (W - 1);
      const lado = Math.pow(Math.max(0, 1 - u / 0.3), 1.6) * 0.19 + Math.pow(Math.max(0, (u - 0.72) / 0.28), 1.7) * 0.16;
      s.h[x] = (H * lado * escala * (0.85 + 0.3 * ruido(x * 0.006 + 40)) + 4 + 4 * ruido(x * 0.02 + 7)) * livre[x];
    }
    return s;
  }

  function novoFloco(f, emCima) {
    f.x = Math.random() * W;
    f.y = emCima ? -5 - Math.random() * 40 : Math.random() * H;
    f.r = 0.5 + Math.random() * Math.random() * 1.6;
    f.v = 18 + f.r * 22 + Math.random() * 10;
    f.a = 0.35 + Math.random() * 0.55;
    f.f = Math.random() * 6.28;
    return f;
  }

  // O nome, os botões e o logótipo só têm neve quando o início está à vista.
  const inicioVisivel = () => !root.classList.contains('is-exploring');
  const com3d = () => root.dataset.logoMode === '3d';

  function construir() {
    dpr = Math.min(matchMedia('(pointer: coarse)').matches ? 1.5 : 2, devicePixelRatio || 1);
    // Medidas da própria tela: innerWidth inclui a barra de deslocamento e, com ela à vista,
    // a neve ficava encolhida e desviada para a esquerda.
    const caixa = cv.getBoundingClientRect();
    W = Math.round(caixa.width) || document.documentElement.clientWidth;
    H = Math.round(caixa.height) || document.documentElement.clientHeight;
    cv.width = Math.round(W * dpr); cv.height = Math.round(H * dpr);
    sup = []; acum = 0; ultimo = null; logo2d = null;
    if (inicioVisivel()) {
      const img = document.getElementById('logo-img');
      const c1 = !com3d() && img && contornoImagem(img);
      if (c1) {
        const s = nova(c1, 64);
        encher(s, 34, 0.55, 3);
        s.img = img; s.top0 = c1.top;
        logo2d = s;
        sup.push(s);
      }
      const titulo = document.getElementById('hero-title');
      const c2 = titulo && contornoTexto(titulo);
      if (c2) { const s = nova(c2, 18); encher(s, 11, 0.35, 11); sup.push(s); }
      document.querySelectorAll('.hero .more__link').forEach((el, k) => {
        const c = contornoPilula(el);
        if (c) { const s = nova(c, 14); encher(s, 8, 0.4, 20 + k * 5); sup.push(s); }
      });
    }
    sup.push(chao());
    if (!flocos.length) flocos = Array.from({ length: Math.round((W * H) / 6500) }, () => novoFloco({}, false));
  }

  /* ---------- física ---------- */

  // O chão acompanha o fundo do ecrã; na lista, some quando se desce a página.
  const chaoAtivo = (s) => !s.fixa || scrollY < 200;
  const baseEm = (s, i) => (s.fixa ? s.base[i] + scrollY : s.base[i] + s.dy);

  function lancar(x, y, vx, vy, r, vida) {
    if (bolas.length >= MAX_BOLAS) return;
    bolas.push({ x, y, vx, vy, r, vida });
  }

  function lancarVarrida(x, y, vx, vy) {
    lancar(
      x, y,
      vx * (0.35 + Math.random() * 0.5) + (Math.random() - 0.5) * 120,
      Math.min(vy * 0.4, 0) - 60 - Math.random() * 220,
      1.3 + Math.random() * 1.9,
      0.6 + Math.random() * 0.7,
    );
  }

  function varrer(px, py, vx, vy) {
    for (const s of sup) {
      if (!chaoAtivo(s)) continue;
      const n = s.h.length;
      const i0 = Math.max(0, Math.floor(px - RAIO - s.x0)), i1 = Math.min(n - 1, Math.ceil(px + RAIO - s.x0));
      for (let i = i0; i <= i1; i++) {
        const b = baseEm(s, i);
        if (isNaN(b) || s.h[i] <= 0) continue;
        const dx = s.x0 + i + 0.5 - px, q = RAIO * RAIO - dx * dx;
        if (q <= 0) continue;
        const dy = Math.sqrt(q), topo = b - s.h[i];
        if (py - dy > b || py + dy < topo) continue;
        const novo = Math.max(0, Math.min(s.h[i], b - (py + dy)));
        const m = s.h[i] - novo;
        if (m <= 0) continue;
        s.h[i] = novo;
        acum += m;
        while (acum > VOL) { acum -= VOL; lancarVarrida(s.x0 + i, topo + Math.random() * m, vx, vy); }
      }
    }
  }

  function mexer(x, y, t) {
    if (ultimo && t - ultimo.t > 150) ultimo = null;
    if (ultimo) {
      const dt = Math.max(8, t - ultimo.t) / 1000;
      const vx = (x - ultimo.x) / dt, vy = (y - ultimo.y) / dt;
      const p = Math.min(40, Math.ceil(Math.hypot(x - ultimo.x, y - ultimo.y) / (RAIO * 0.4)));
      for (let k = 1; k <= p; k++) varrer(ultimo.x + ((x - ultimo.x) * k) / p, ultimo.y + ((y - ultimo.y) * k) / p, vx, vy);
    } else varrer(x, y, 0, 0);
    ultimo = { x, y, t };
  }

  // Põe neve onde caiu um floco ou uma bola. Devolve true se pousou.
  function pousar(x, ya, yb, vol) {
    for (const s of sup) {
      if (!chaoAtivo(s)) continue;
      const i = Math.round(x - s.x0);
      if (i < 0 || i >= s.h.length) continue;
      const b = baseEm(s, i);
      if (isNaN(b)) continue;
      const topo = b - s.h[i];
      if (ya <= topo + 1 && yb >= topo) {
        if (s.h[i] < s.max) {
          for (let k = -2; k <= 2; k++) {
            const j = i + k;
            if (j >= 0 && j < s.h.length && !isNaN(s.base[j])) s.h[j] += vol * PESO[k + 2];
          }
        }
        return true;
      }
    }
    return false;
  }

  // Degraus bruscos na neve desfazem-se; o que passa das pontas cai.
  function assentar(s) {
    const b = s.base, h = s.h, n = h.length, K = 1.5;
    for (let i = 0; i < n - 1; i++) {
      if (isNaN(b[i]) || isNaN(b[i + 1]) || Math.abs(b[i + 1] - b[i]) > 3) continue;
      const d = h[i] - h[i + 1];
      if (d > K) { const m = (d - K) * 0.3; h[i] -= m; h[i + 1] += m; }
      else if (d < -K) { const m = (-d - K) * 0.3; h[i + 1] -= m; h[i] += m; }
    }
    if (s.fixa) return;
    for (let i = 0; i < n; i++) {
      if (isNaN(b[i]) || h[i] < 5) continue;
      const fimE = i === 0 || isNaN(b[i - 1]), fimD = i === n - 1 || isNaN(b[i + 1]);
      if (fimE || fimD) { h[i] -= 3; lancar(s.x0 + i + (fimD ? 1 : -1), b[i] + s.dy - h[i], fimD ? 50 : -50, 0, 1.6, 1.2); }
    }
  }

  function passo(dt) {
    // A imagem estática flutua em CSS: a neve dela acompanha-a.
    if (logo2d) logo2d.dy = logo2d.img.getBoundingClientRect().top + scrollY - logo2d.top0;
    for (const f of flocos) {
      const y0 = f.y + scrollY;
      f.y += f.v * dt;
      f.x += Math.sin(f.y * 0.01 + f.f) * 12 * dt;
      if (pousar(f.x, y0, f.y + scrollY, 0.6) || f.y > H + 5) novoFloco(f, true);
    }
    for (let k = bolas.length - 1; k >= 0; k--) {
      const p = bolas[k], y0 = p.y;
      p.vy += GRAV * dt;
      p.vx *= Math.max(0, 1 - 1.2 * dt);
      p.x += p.vx * dt; p.y += p.vy * dt;
      p.vida -= dt;
      // A neve atirada desfaz-se no ar; só um pouco volta a pousar.
      const fora = p.vida <= 0 || p.y > scrollY + H + 40 || p.x < -40 || p.x > W + 40;
      if (fora || (p.vy > 0 && pousar(p.x, y0, p.y, 1.5))) { bolas[k] = bolas[bolas.length - 1]; bolas.pop(); }
    }
    for (const s of sup) assentar(s);
  }

  /* ---------- desenho ---------- */

  function monte(s) {
    if (!chaoAtivo(s)) return;
    const n = s.h.length, b = s.base, h = s.h, oy = s.fixa ? 0 : s.dy - scrollY;
    const hs = (k) => (h[Math.max(k - 2, 0)] + 2 * h[Math.max(k - 1, 0)] + 3 * h[k] + 2 * h[Math.min(k + 1, n - 1)] + h[Math.min(k + 2, n - 1)]) / 9;
    let i = 0;
    while (i < n) {
      while (i < n && (isNaN(b[i]) || h[i] < 0.3)) i++;
      if (i >= n) break;
      let j = i;
      while (j + 1 < n && !isNaN(b[j + 1]) && h[j + 1] >= 0.3) j++;
      let alto = Infinity, baixo = -Infinity;
      ctx.beginPath();
      ctx.moveTo(s.x0 + i, b[i] + oy + 1);
      for (let k = i; k <= j; k++) {
        const y = b[k] - hs(k) + oy;
        ctx.lineTo(s.x0 + k + 0.5, y);
        if (y < alto) alto = y;
        if (b[k] + oy > baixo) baixo = b[k] + oy;
      }
      ctx.lineTo(s.x0 + j + 1, b[j] + oy + 1);
      for (let k = j; k >= i; k--) ctx.lineTo(s.x0 + k + 0.5, b[k] + oy + 1.5);
      ctx.closePath();
      if (baixo >= -20 && alto <= H + 20) {
        const g = ctx.createLinearGradient(0, alto, 0, baixo + 1);
        g.addColorStop(0, '#f6f7fc');
        g.addColorStop(1, '#d3d7e8');
        ctx.fillStyle = g;
        ctx.fill();
      }
      i = j + 1;
    }
  }

  function desenhar() {
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, W, H);
    ctx.save();
    ctx.shadowColor = 'rgba(8, 6, 24, 0.45)';
    ctx.shadowBlur = 6;
    ctx.shadowOffsetY = 2;
    for (const s of sup) monte(s);
    ctx.restore();
    ctx.fillStyle = '#fff';
    for (const f of flocos) {
      ctx.globalAlpha = f.a;
      ctx.beginPath();
      ctx.arc(f.x, f.y, f.r, 0, 6.2832);
      ctx.fill();
    }
    ctx.fillStyle = '#eef0f8';
    for (const p of bolas) {
      ctx.globalAlpha = Math.min(0.95, p.vida / 0.3);
      ctx.beginPath();
      ctx.arc(p.x, p.y - scrollY, p.r, 0, 6.2832);
      ctx.fill();
    }
    ctx.globalAlpha = 1;
  }

  function ciclo(t) {
    if (!ligada) {
      aCorrer = false;
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.clearRect(0, 0, cv.width, cv.height);
      return;
    }
    const dt = Math.min(0.033, (t - antes) / 1000);
    antes = t;
    passo(dt);
    desenhar();
    requestAnimationFrame(ciclo);
  }

  function arrancar() {
    if (aCorrer) return;
    aCorrer = true;
    antes = performance.now();
    requestAnimationFrame(ciclo);
  }

  /* ---------- logótipo 3D ---------- */

  // O 3D é carregado pela página depois do load; quando estiver no ecrã, a
  // neve do logótipo passa a ser uma peça 3D (o Three.js já está carregado).
  async function ligar3d() {
    if (logo3d || !com3d() || !window.__sealerLogo) return;
    try {
      const { ligarNeveLogo3D } = await import('./neveLogo3d.js');
      if (logo3d || !com3d()) return;
      logo3d = ligarNeveLogo3D(window.__sealerLogo, {
        lancar: (x, y, vx, vy, r) => lancar(x, y, vx, vy, r, 0.9 + Math.random() * 0.9),
        ligada: () => ligada,
      });
      construir();
    } catch (error) {
      console.info(`[SEALER] Neve no logótipo 3D desligada (${error.message}).`);
    }
  }

  function largar3d() {
    logo3d?.dispose();
    logo3d = null;
  }

  /* ---------- botão ---------- */

  function botao() {
    const bt = document.createElement('button');
    bt.type = 'button';
    bt.className = 'neve-botao';
    bt.textContent = '❄';
    const marcar = () => {
      const t = ligada
        ? L({ pt: 'Desligar a neve', en: 'Turn off the snow', fr: 'Désactiver la neige', es: 'Desactivar la nieve', de: 'Schnee ausschalten', it: 'Disattiva la neve', ja: '雪をオフにする', zh: '关闭雪花', hi: 'बर्फ़ बंद करें', ar: 'إيقاف الثلج' })
        : L({ pt: 'Ligar a neve', en: 'Turn on the snow', fr: 'Activer la neige', es: 'Activar la nieve', de: 'Schnee einschalten', it: 'Attiva la neve', ja: '雪をオンにする', zh: '开启雪花', hi: 'बर्फ़ चालू करें', ar: 'تشغيل الثلج' });
      bt.title = t;
      bt.setAttribute('aria-label', t);
      bt.setAttribute('aria-pressed', String(ligada));
    };
    bt.addEventListener('click', () => {
      ligada = !ligada;
      marcar();
      logo3d?.mostrar(ligada);
      if (ligada) { construir(); arrancar(); }
    });
    marcar();
    document.body.append(bt);
  }

  /* ---------- arranque ---------- */

  async function comecar() {
    document.body.append(cv);
    try { await document.fonts.ready; } catch { /* segue sem esperar */ }
    construir();
    botao();
    addEventListener('pointermove', (e) => { if (ligada) mexer(e.pageX, e.pageY, performance.now()); }, { passive: true });
    addEventListener('touchmove', (e) => { const t = e.touches[0]; if (t && ligada) mexer(t.pageX, t.pageY, performance.now()); }, { passive: true });
    addEventListener('touchend', () => { ultimo = null; });
    let tm;
    const refazer = (atraso) => { clearTimeout(tm); tm = setTimeout(construir, atraso); };
    addEventListener('resize', () => refazer(200));
    // Mudanças de modo (grelha, explorar, lista) e o 3D a entrar ou a sair.
    let explorar = !inicioVisivel();
    new MutationObserver(() => {
      if (com3d()) ligar3d();
      else if (logo3d) largar3d();
      // Ao sair do início, a neve do nome e dos botões sai logo; ao voltar, espera pelas transições.
      if (explorar !== !inicioVisivel()) { explorar = !inicioVisivel(); construir(); }
      refazer(900);
    }).observe(root, { attributes: true, attributeFilter: ['class', 'data-logo-mode'] });
    reducedMotion.addEventListener('change', () => {
      if (!reducedMotion.matches) return;
      ligada = false;
      logo3d?.mostrar(false);
    });
    ligar3d();
    arrancar();
  }

  comecar();
}
