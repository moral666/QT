/**
 * Desenhos dos flocos, feitos uma vez por visita e reutilizados em cada fotograma.
 *
 * A neve verdadeira quase nunca é uma bola: ao longe são pontos, a meia distância
 * são cristais partidos e colados uns aos outros, e só de perto se veem os seis
 * braços. Cada desenho sai ao acaso, por isso não há duas visitas com os mesmos.
 */
const LADO = 72;
const MEIO = LADO / 2;
const entre = (a, b) => a + Math.random() * (b - a);

function tela(desenha) {
  const c = document.createElement('canvas');
  c.width = c.height = LADO;
  const g = c.getContext('2d');
  g.translate(MEIO, MEIO);
  g.lineCap = 'round';
  g.lineJoin = 'round';
  desenha(g);
  return c;
}

function brilho(g, raio, forca) {
  const l = g.createRadialGradient(0, 0, 0, 0, 0, raio);
  l.addColorStop(0, `rgba(255, 255, 255, ${forca})`);
  l.addColorStop(0.5, `rgba(240, 243, 255, ${forca * 0.45})`);
  l.addColorStop(1, 'rgba(232, 236, 255, 0)');
  g.fillStyle = l;
  g.fillRect(-MEIO, -MEIO, LADO, LADO);
}

/** Cristal de seis braços: os seis partilham o desenho, com pequenas falhas em cada um. */
function cristal(g) {
  const raio = MEIO - 5;
  const ramos = Array.from({ length: 2 + Math.floor(Math.random() * 3) }, (_, k, n = 5) => ({
    onde: 0.28 + (k * 0.68) / n + entre(-0.04, 0.04),
    tamanho: entre(0.2, 0.42) * (1 - k * 0.14),
  }));
  const abertura = entre(0.85, 1.15);
  brilho(g, raio, 0.42);
  g.strokeStyle = '#fbfcff';
  for (let b = 0; b < 6; b++) {
    g.save();
    g.rotate((b * Math.PI) / 3 + entre(-0.03, 0.03));
    const comprido = raio * entre(0.88, 1);
    g.lineWidth = 5.4;
    g.beginPath();
    g.moveTo(0, 0);
    g.lineTo(comprido, 0);
    g.stroke();
    g.lineWidth = 4;
    for (const r of ramos) {
      for (const lado of [-1, 1]) {
        if (Math.random() < 0.08) continue; // um raminho partido
        const x = comprido * r.onde, t = raio * r.tamanho * entre(0.85, 1.1);
        g.beginPath();
        g.moveTo(x, 0);
        g.lineTo(x + Math.cos(abertura) * t, lado * Math.sin(abertura) * t);
        g.stroke();
      }
    }
    g.restore();
  }
}

/** Floco comum: pedaços de cristais colados, sem simetria. */
function agregado(g) {
  brilho(g, MEIO * 0.95, 0.85);
  const pedacos = 6 + Math.floor(Math.random() * 5);
  for (let k = 0; k < pedacos; k++) {
    const a = Math.random() * Math.PI * 2, d = MEIO * 0.5 * Math.sqrt(Math.random());
    g.save();
    g.translate(Math.cos(a) * d, Math.sin(a) * d * 0.8);
    g.rotate(Math.random() * Math.PI);
    g.strokeStyle = `rgba(250, 251, 255, ${entre(0.6, 1)})`;
    g.lineWidth = entre(4, 7);
    const t = MEIO * entre(0.2, 0.42), bracos = 2 + Math.floor(Math.random() * 2);
    for (let b = 0; b < bracos; b++) {
      g.rotate(Math.PI / 3);
      g.beginPath();
      g.moveTo(-t, 0);
      g.lineTo(t * entre(0.5, 1), 0);
      g.stroke();
    }
    g.restore();
  }
}

/** Torrão de neve solta, para a que é varrida ou sacudida. */
function torrao(g) {
  const n = 9, raios = Array.from({ length: n }, () => (MEIO - 6) * entre(0.55, 1));
  const ponto = (k) => {
    const a = (k / n) * Math.PI * 2, r = raios[k % n];
    return [Math.cos(a) * r, Math.sin(a) * r];
  };
  g.beginPath();
  for (let k = 0; k <= n; k++) {
    const [x, y] = ponto(k), [u, v] = ponto(k + 1);
    if (k === 0) g.moveTo((x + u) / 2, (y + v) / 2);
    else g.quadraticCurveTo(x, y, (x + u) / 2, (y + v) / 2);
  }
  g.closePath();
  const l = g.createLinearGradient(-10, -MEIO, 12, MEIO);
  l.addColorStop(0, '#ffffff');
  l.addColorStop(0.55, '#eceffa');
  l.addColorStop(1, '#b9c0dc');
  g.fillStyle = l;
  g.shadowColor = 'rgba(240, 243, 255, 0.7)';
  g.shadowBlur = 6;
  g.fill();
}

const varios = (n, desenha) => Array.from({ length: n }, () => tela(desenha));
const algum = (lista) => lista[Math.floor(Math.random() * lista.length)];

export function criarFlocos() {
  const pontos = [tela((g) => brilho(g, MEIO, 1))];
  const agregados = varios(10, agregado);
  const cristais = varios(10, cristal);
  const torroes = varios(8, torrao);

  return {
    /** Escolhe a distância do floco: quase todos longe, poucos perto. */
    sortear(f) {
      const u = Math.random();
      if (u < 0.6) {
        f.r = entre(1, 2.2); f.img = pontos[0]; f.v = entre(16, 30); f.a = entre(0.3, 0.75);
      } else if (u < 0.92) {
        f.r = entre(2.2, 4.8); f.img = algum(agregados); f.v = entre(30, 52); f.a = entre(0.6, 0.95);
      } else {
        f.r = entre(5.5, 10.5); f.img = algum(Math.random() < 0.65 ? cristais : agregados); f.v = entre(50, 80); f.a = entre(0.65, 0.95);
      }
      f.rot = Math.random() * 6.28; f.vr = entre(-0.7, 0.7);
      f.tomba = Math.random() * 6.28; f.vt = entre(0.5, 1.8);
      f.balanco = entre(6, 16); f.ritmo = entre(0.5, 1.3); f.fase = Math.random() * 6.28;
    },
    torrao: () => algum(torroes),
    /** Desenha com rotação; achata = 1 visto de frente, perto de 0 visto de lado. */
    pintar(c, img, x, y, raio, rot, achata, dpr) {
      const k = (raio / MEIO) * dpr, co = Math.cos(rot) * k, se = Math.sin(rot) * k;
      c.setTransform(co, se, -se * achata, co * achata, x * dpr, y * dpr);
      c.drawImage(img, -MEIO, -MEIO);
    },
  };
}
