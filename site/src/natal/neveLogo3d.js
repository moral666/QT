/**
 * Neve em cima do logótipo 3D.
 *
 * É uma peça 3D com a espessura do objeto (SCENE.depth), pousada na aresta
 * de cima do contorno (silhouette.json), dentro do mesmo grupo que roda: por
 * isso flutua, inclina-se e roda com o logótipo. Quando o logótipo roda (volta
 * de apresentação, toque ou arrasto), a neve sai toda de uma vez, atirada pela
 * rotação. Quando ele pára de frente, volta a acumular floco a floco: montinhos
 * soltos que crescem e se juntam até a neve ficar cheia outra vez.
 *
 * Não muda nada no código do 3D: liga-se por fora, ao objeto que a página já
 * expõe (window.__sealerLogo, com o renderer e o movimento), embrulhando o
 * renderer.render da própria instância para conhecer a cena e a câmara.
 */
import { BufferAttribute, BufferGeometry, DoubleSide, Mesh, MeshStandardMaterial, Vector3 } from 'three';
import silhouette from '../assets/logo/silhouette.json';
import { SCENE } from '../scene/config.js';

const COLUNAS = 160;
const ANEL = 18;
const ALTURA = 0.052; // altura máxima da neve, em unidades da imagem (o logótipo tem 0,71 de largura)
const SOBRA = 0.008; // quanto a neve passa da face da frente e da de trás
const VOLTA = 1.1; // rad/s a partir dos quais a neve sai
const PAUSA = 0.5; // segundos parado de frente até a neve voltar a pousar
const POUSAR = 7; // montinhos por segundo, além dos flocos da página que caem em cima dele
const FLOCO = 0.09; // quanto cada um acrescenta no centro (1 = neve cheia)
const LARGO = 6; // largura média de um montinho, em colunas
const TAU = Math.PI * 2;

export function ligarNeveLogo3D(cena, { lancar, ligada }) {
  const { renderer, motion } = cena;
  const canvas = renderer.domElement;

  // ----- Forma: topo do contorno e altura da neve em cada ponto -----
  const { xs, ys } = topoDoContorno(silhouette.points, silhouette.bbox, COLUNAS);
  const alt = new Float32Array(COLUNAS);
  for (let i = 0; i < COLUNAS; i++) {
    const a = Math.max(i - 2, 0), z = Math.min(i + 2, COLUNAS - 1);
    const incl = Math.abs((ys[z] - ys[a]) / (xs[z] - xs[a]));
    const plano = Math.max(0, 1 - incl / 2.2);
    const u = (i / (COLUNAS - 1)) * 2 - 1;
    const ponta = Math.sqrt(Math.max(0, 1 - Math.pow(Math.abs(u), 5)));
    const x = xs[i];
    const onda = 1 + 0.16 * Math.sin(x * 13 + 1.3) + 0.08 * Math.sin(x * 29 + 0.4) + 0.03 * Math.sin(x * 61 + 2.1);
    alt[i] = ALTURA * Math.pow(plano, 0.7) * ponta * onda;
  }

  // ----- Malha: um "pão" de neve ao longo da aresta, de trás para a frente -----
  const zr = SCENE.depth / 2 + SOBRA;
  const n = COLUNAS * (ANEL + 1);
  const pos = new Float32Array(n * 3);
  const y0 = new Float32Array(n);
  const dh = new Float32Array(n);
  const z0 = new Float32Array(n);
  for (let i = 0; i < COLUNAS; i++) {
    for (let k = 0; k <= ANEL; k++) {
      const v = i * (ANEL + 1) + k;
      const a = (Math.PI * k) / ANEL;
      const cupula = Math.pow(Math.sin(a), 0.55);
      pos[v * 3] = xs[i];
      z0[v] = zr * Math.cos(a);
      pos[v * 3 + 2] = z0[v];
      y0[v] = ys[i] - 0.0015;
      dh[v] = alt[i] * cupula;
      pos[v * 3 + 1] = y0[v] + dh[v];
    }
  }
  const indices = [];
  for (let i = 0; i < COLUNAS - 1; i++) {
    for (let k = 0; k < ANEL; k++) {
      const a = i * (ANEL + 1) + k, b = a + 1, c = a + ANEL + 1, d = c + 1;
      indices.push(a, b, c, b, d, c);
    }
  }
  const geometry = new BufferGeometry();
  // BufferAttribute usa este mesmo array; Float32BufferAttribute fazia uma cópia e a
  // neve nunca mudava de forma: depois de sacudida, reaparecia logo cheia.
  const posAttr = new BufferAttribute(pos, 3);
  geometry.setAttribute('position', posAttr);
  geometry.setIndex(indices);
  geometry.computeVertexNormals();
  const material = new MeshStandardMaterial({
    color: 0xf3f5fc,
    emissive: 0x2c3046,
    roughness: 0.92,
    metalness: 0,
    envMapIntensity: 0.55,
    side: DoubleSide,
  });
  const mesh = new Mesh(geometry, material);
  mesh.renderOrder = 0;

  // ----- Ligação à cena existente, sem mexer no código dela -----
  let grupo = null;
  let camara = null;
  // Quantidade de neve em cada coluna: 0 = nada, 1 = cheia. Um montinho pequeno
  // é baixo e estreito; só a neve cheia ocupa a espessura toda do logótipo.
  const nivel = new Float32Array(COLUNAS).fill(1);
  let media = 1;
  let porPousar = 0;
  let mostrar = ligada();
  let anguloAntes = motion.spin;
  let antes = 0;
  let quieto = 0;
  const original = renderer.render;

  renderer.render = function (scene, camera) {
    if (!grupo) {
      // O grupo que roda é o pai das paredes (o único material físico da cena).
      scene.traverse((o) => {
        if (!grupo && o.isMesh && o.material?.isMeshPhysicalMaterial) grupo = o.parent;
      });
      if (grupo) grupo.add(mesh);
    }
    camara = camera;
    if (grupo) porFotograma(performance.now());
    return original.call(renderer, scene, camera);
  };

  function aplicar() {
    let soma = 0, maior = 0;
    for (let i = 0; i < COLUNAS; i++) {
      const h = nivel[i], largura = Math.sqrt(h);
      soma += h;
      if (h > maior) maior = h;
      for (let k = 0, v = i * (ANEL + 1); k <= ANEL; k++, v++) {
        pos[v * 3 + 1] = y0[v] + dh[v] * h;
        pos[v * 3 + 2] = z0[v] * largura;
      }
    }
    media = soma / COLUNAS;
    posAttr.needsUpdate = true;
    geometry.computeVertexNormals();
    mesh.visible = mostrar && maior > 0.01;
  }

  // Um montinho na coluna c; os montinhos crescem e juntam-se até à neve cheia.
  function cair(c) {
    if (nivel[c] >= 1 || alt[c] < 0.002) return false;
    const q = FLOCO * (0.5 + Math.random());
    const largo = LARGO * (0.6 + Math.random() * 0.8);
    const r = Math.ceil(largo * 2.5);
    for (let j = Math.max(0, c - r); j <= Math.min(COLUNAS - 1, c + r); j++) {
      const d = (j - c) / largo;
      nivel[j] = Math.min(1, nivel[j] + q * Math.exp(-d * d));
    }
    return true;
  }

  function porFotograma(agora) {
    const dt = antes ? Math.min((agora - antes) / 1000, 1 / 15) : 0;
    antes = agora;
    if (dt <= 0) return;
    const angulo = motion.spin;
    const omega = (angulo - anguloAntes) / dt;
    anguloAntes = angulo;
    if (mostrar && media > 0.04 && Math.abs(omega) > VOLTA) sacudir(omega);
    const frente = Math.round(angulo / TAU) * TAU;
    quieto = Math.abs(omega) < 0.25 && Math.abs(angulo - frente) < 0.06 ? quieto + dt : 0;
    if (quieto > PAUSA && media < 1) {
      porPousar += POUSAR * dt;
      let pousou = false;
      for (; porPousar >= 1; porPousar--) pousou = cair(Math.floor(Math.random() * COLUNAS)) || pousou;
      if (pousou) aplicar();
    } else {
      porPousar = 0;
    }
  }

  // A neve sai toda de uma vez: cada bocado parte com a velocidade da rotação,
  // mais um salto para cima e para fora, e cai no ecrã por cima da página.
  const p = new Vector3();
  const q = new Vector3();
  const centro = new Vector3();
  function sacudir(omega) {
    grupo.updateWorldMatrix(true, false);
    const r = canvas.getBoundingClientRect();
    centro.set(0, 0, 0);
    grupo.localToWorld(centro);
    const total = Math.round(340 * media);
    for (let s = 0; s < total; s++) {
      const i = Math.floor(Math.random() * COLUNAS);
      const h = nivel[i];
      if (alt[i] * h < 0.003) continue;
      const a = Math.random() * Math.PI;
      p.set(xs[i], ys[i] + alt[i] * h * Math.pow(Math.sin(a), 0.55) * Math.random(), zr * Math.sqrt(h) * Math.cos(a));
      grupo.localToWorld(p);
      const rx = p.x - centro.x, rz = p.z - centro.z;
      const fora = 0.5 + Math.random() * 0.9;
      q.set(omega * rz + rx * fora, 0.45 + Math.random() * 0.95, -omega * rx + rz * fora).multiplyScalar(0.02).add(p);
      const a0 = projetar(p, r), a1 = projetar(q, r);
      lancar(a0.x, a0.y, (a1.x - a0.x) / 0.02, (a1.y - a0.y) / 0.02, 1.2 + Math.random() * 2.3);
    }
    nivel.fill(0);
    quieto = 0;
    aplicar();
  }

  const ndc = new Vector3();
  function projetar(v, r) {
    ndc.copy(v).project(camara);
    return { x: r.left + scrollX + ((ndc.x + 1) / 2) * r.width, y: r.top + scrollY + ((1 - ndc.y) / 2) * r.height };
  }

  // Topo da neve em coordenadas da página, medido no máximo uma vez por fotograma.
  const topoX = new Float32Array(COLUNAS);
  const topoY = new Float32Array(COLUNAS);
  let medido = 0;
  function medirTopo() {
    if (medido === antes) return;
    medido = antes;
    grupo.updateWorldMatrix(true, false);
    const r = canvas.getBoundingClientRect();
    for (let i = 0; i < COLUNAS; i++) {
      const e = projetar(grupo.localToWorld(p.set(xs[i], ys[i] + alt[i] * nivel[i], 0)), r);
      topoX[i] = e.x;
      topoY[i] = e.y;
    }
  }

  return {
    /** Um floco da página que desce de ya para yb em x. Devolve true se pousou no logótipo. */
    apanhar(x, ya, yb) {
      if (!mostrar || !grupo || quieto < PAUSA) return false;
      medirTopo();
      const i = Math.round(((x - topoX[0]) / (topoX[COLUNAS - 1] - topoX[0])) * (COLUNAS - 1));
      if (!(i >= 0 && i < COLUNAS) || alt[i] < 0.002 || ya > topoY[i] + 1 || yb < topoY[i]) return false;
      if (cair(i)) aplicar();
      return true;
    },
    mostrar(valor) {
      mostrar = valor;
      aplicar();
    },
    dispose() {
      renderer.render = original;
      grupo?.remove(mesh);
      geometry.dispose();
      material.dispose();
    },
  };
}

/** Para cada coluna, o ponto mais alto do contorno (unidades da imagem, y para cima). */
function topoDoContorno(points, bbox, colunas) {
  const xs = new Float32Array(colunas);
  const ys = new Float32Array(colunas).fill(-Infinity);
  for (let i = 0; i < colunas; i++) xs[i] = bbox.minX + ((bbox.maxX - bbox.minX) * (i + 0.5)) / colunas;
  for (let e = 0; e < points.length; e++) {
    const [ax, ay] = points[e];
    const [bx, by] = points[(e + 1) % points.length];
    if (Math.abs(bx - ax) < 1e-9) continue;
    const lo = Math.min(ax, bx), hi = Math.max(ax, bx);
    for (let i = 0; i < colunas; i++) {
      const x = xs[i];
      if (x < lo || x > hi) continue;
      const y = ay + ((by - ay) * (x - ax)) / (bx - ax);
      if (y > ys[i]) ys[i] = y;
    }
  }
  return { xs, ys };
}
