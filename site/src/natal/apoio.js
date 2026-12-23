/**
 * Natal: Operação Nariz Vermelho, até 5 de janeiro de 2027.
 *
 * Carregado por neve.js, mas não depende da neve: aparece também com
 * "reduzir movimento" e com a neve desligada. A frase está sempre à vista:
 *   - em ecrãs grandes, no topo da página, é uma janela por baixo do botão da
 *     neve, com um botão vermelho;
 *   - ao descer, ao explorar a grelha, depois do × e em ecrãs pequenos, é uma
 *     pílula ao lado do botão da neve, que não tapa o logótipo nem o texto.
 * Não guarda nada no navegador.
 */
import './apoio.css';
import { L } from '../i18n.js';
import LOGO from './nariz-vermelho.png'; // logótipo da Operação Nariz Vermelho, versão para fundo escuro

const ATE = new Date(2027, 0, 6);
// Com false, em vez do logótipo deles fica um nariz vermelho desenhado aqui.
const COM_LOGO = true;
const URL_APOIO = 'https://narizvermelho.pt/';
const root = document.documentElement;

if (new Date() < ATE) mostrar();

function el(tag, classe, texto) {
  const e = document.createElement(tag);
  e.className = classe;
  if (texto) e.textContent = texto;
  return e;
}

function logo(classe, alt) {
  const i = el('img', classe);
  i.src = LOGO;
  i.alt = alt;
  i.width = 258;
  i.height = 93;
  i.decoding = 'async';
  return i;
}

function ligacao(classe, texto) {
  const a = el('a', classe, texto);
  a.href = URL_APOIO;
  a.target = '_blank';
  a.rel = 'noopener';
  return a;
}

function nariz() {
  const n = el('span', 'apoio-natal__nariz');
  n.setAttribute('aria-hidden', 'true');
  return n;
}

function seta() {
  const s = el('span', 'apoio-natal__seta', '↗');
  s.setAttribute('aria-hidden', 'true');
  return s;
}

function mostrar() {
  const titulo = L({ pt: 'Apoia uma criança este Natal', en: 'Support a child this Christmas', fr: 'Soutiens un enfant ce Noël', es: 'Apoya a un niño esta Navidad', de: 'Hilf einem Kind zu Weihnachten', it: 'Aiuta un bambino questo Natale', ja: 'このクリスマス、子どもを支援しよう', zh: '这个圣诞节，帮助一个孩子', hi: 'इस क्रिसमस एक बच्चे की मदद करें', ar: 'ادعم طفلًا في عيد الميلاد هذا' });
  const etiqueta = L({ pt: 'Natal solidário', en: 'Christmas giving', fr: 'Noël solidaire', es: 'Navidad solidaria', de: 'Weihnachten mit Herz', it: 'Natale solidale', ja: 'クリスマス・チャリティ', zh: '圣诞公益', hi: 'क्रिसमस दान', ar: 'عيد ميلاد تضامني' });

  const caixa = el('aside', 'apoio-natal');
  caixa.setAttribute('aria-label', etiqueta);
  // Com "reduzir movimento" não há neve nem botão ❄: fica no lugar dele.
  if (matchMedia('(prefers-reduced-motion: reduce)').matches) caixa.classList.add('apoio-natal--sem-neve');

  // Janela (ecrãs grandes, no topo da página).
  const fechar = el('button', 'apoio-natal__fechar', '×');
  fechar.type = 'button';
  const tFechar = L({ pt: 'Fechar', en: 'Close', fr: 'Fermer', es: 'Cerrar', de: 'Schließen', it: 'Chiudi', ja: '閉じる', zh: '关闭', hi: 'बंद करें', ar: 'إغلاق' });
  fechar.title = tFechar;
  fechar.setAttribute('aria-label', tFechar);

  const topo = el('div', 'apoio-natal__topo');
  if (COM_LOGO) topo.append(logo('apoio-natal__logo', 'Operação Nariz Vermelho'), fechar);
  else topo.append(nariz(), el('span', 'apoio-natal__etiqueta', etiqueta), fechar);

  const acao = ligacao('apoio-natal__acao', L({ pt: 'Apoiar em narizvermelho.pt', en: 'Give at narizvermelho.pt', fr: 'Soutenir sur narizvermelho.pt', es: 'Apoyar en narizvermelho.pt', de: 'Unterstützen auf narizvermelho.pt', it: 'Sostieni su narizvermelho.pt', ja: 'narizvermelho.pt で支援する', zh: '前往 narizvermelho.pt 支持', hi: 'narizvermelho.pt पर मदद करें', ar: 'ادعم عبر narizvermelho.pt' }));
  acao.append(seta());

  const janela = el('div', 'apoio-natal__janela');
  janela.append(
    topo,
    el('strong', 'apoio-natal__titulo', titulo),
    el('span', 'apoio-natal__texto', L({ pt: 'A Operação Nariz Vermelho leva alegria às crianças nos hospitais.', en: 'Operação Nariz Vermelho brings joy to children in hospital.', fr: 'L’Operação Nariz Vermelho apporte de la joie aux enfants hospitalisés.', es: 'La Operação Nariz Vermelho lleva alegría a los niños en los hospitales.', de: 'Operação Nariz Vermelho bringt Kindern im Krankenhaus Freude.', it: 'L’Operação Nariz Vermelho porta gioia ai bambini in ospedale.', ja: 'Operação Nariz Vermelho は入院中の子どもたちに笑顔を届けています。', zh: 'Operação Nariz Vermelho 为住院儿童带去欢乐。', hi: 'Operação Nariz Vermelho अस्पताल में भर्ती बच्चों तक खुशी पहुँचाता है।', ar: 'تُدخل Operação Nariz Vermelho البهجة إلى قلوب الأطفال في المستشفيات.' })),
    acao,
  );

  // Pílula: só uma linha, ao lado do botão da neve, com o símbolo do logótipo.
  const pilula = ligacao('apoio-natal__pilula');
  pilula.setAttribute('aria-label', `${titulo}: Operação Nariz Vermelho`);
  pilula.append(COM_LOGO ? logo('apoio-natal__simbolo', '') : nariz(), el('span', 'apoio-natal__pilula-texto', titulo), seta());

  caixa.append(janela, pilula);

  let fechada = false;
  const noTopo = () => !fechada && scrollY <= 80 && !root.classList.contains('is-exploring');
  const decidir = () => caixa.classList.toggle('is-topo', noTopo());

  fechar.addEventListener('click', () => {
    fechada = true;
    decidir();
    pilula.focus();
  });
  addEventListener('scroll', decidir, { passive: true });
  new MutationObserver(decidir).observe(root, { attributes: true, attributeFilter: ['class'] });
  decidir();
  document.body.append(caixa);
}
