/**
 * Worker "sealer" da Cloudflare.
 *
 * Quase tudo são ficheiros estáticos (pasta dist/), servidos pela Cloudflare sem passar
 * por aqui. Só as páginas e os pedidos a /api/* correm este código (ver run_worker_first em
 * wrangler.jsonc).
 *
 * Páginas
 *   Para o Google não ver cópias: www.sealerapp.com passa para sealerapp.com, e cada página sai
 *   já com o seu endereço oficial (canonical) no HTML, conforme o ?lang= (ver src/enderecos.js).
 *
 * GET /api/estado
 *   Diz se o serviço da SEALER na AWS (o relay) está a funcionar. O worker tenta abrir uma
 *   ligação WebSocket ao relay, como faria a app, e fecha-a logo a seguir. O resultado fica
 *   guardado durante CACHE_SECONDS, por isso o relay recebe no máximo uma verificação por
 *   esse intervalo e por centro de dados da Cloudflare, por mais visitantes que haja.
 *   O navegador do visitante nunca fala com a AWS: só com o próprio site.
 *
 *   Também lê https://<relay>/estado.json (escrito pelo relay a cada minuto, ver
 *   server/src/latency.rs): o tempo de envio (do telemóvel de quem envia até ao servidor) e
 *   o tempo de entrega (do servidor até o destinatário confirmar), na última hora: média e
 *   mediana. O site mostra a mediana (a mensagem típica), que umas poucas mensagens lentas
 *   (telemóvel a dormir até chegar a notificação) quase não mexem.
 *
 *   Desde 29/10/2026 há dois relays em federação (RELAYS em wrangler.jsonc). O worker verifica
 *   cada um e diz o estado de cada um ("relays"). Os tempos vêm só de um deles (RELAY_TEMPO,
 *   hoje "espanha"); se esse ainda não tiver nenhuma medição, vêm do primeiro que tiver.
 *
 *   Ping (31/10/2026): o worker abre também uma ligação TCP à porta 443 de cada relay e mede o
 *   tempo até ela abrir (uma ida e volta, como um ping), duas vezes, e fica com a menor (a
 *   primeira inclui o DNS). Mede-se a partir do centro de dados da Cloudflare que atende o
 *   visitante (para quem está em Portugal, Lisboa): "medido_em" é o código desse centro.
 *   O navegador continua a falar só com o site, nunca com os relays.
 *
 *   Resposta: {
 *     "estado": "on" | "partial" | "off",  (todos a funcionar | só alguns | nenhum)
 *     "relays": [{ "nome": "estocolmo", "estado": "on" | "off", "ping_ms": número | null }, ...],
 *     "medido_em": "LIS" | null,           (centro de dados da Cloudflare de onde veio o ping)
 *     "tempo_relay": "espanha" | null,     (de que relay vêm os tempos)
 *     "verificado": "<data ISO>",
 *     "envio_media_ms": número | null,     (telemóvel -> servidor; null: sem mensagens recentes)
 *     "envios": número,                    (mensagens medidas)
 *     "ultimo_envio_ms": número | null,    (última média conhecida, mesmo antiga: o site mostra-a sempre)
 *     "ultimo_envio_medicao": número | null,  (quando foi medida, segundos desde 1970)
 *     "entrega_media_ms": número | null,   (servidor -> destinatário confirmar)
 *     "mensagens": número, "janela_minutos": número,
 *     "ultima_media_ms": número | null, "ultima_medicao": número | null  (última entrega conhecida)
 *     "envio_mediana_ms", "entrega_mediana_ms": número | null  (medianas da última hora)
 *     "ultimo_envio_mediana_ms", "ultima_mediana_ms": número | null  (últimas medianas conhecidas;
 *       null com um relay anterior a 19/10/2026, que só publicava a média)
 *   }
 */

import { connect } from 'cloudflare:sockets';
import { SITE, officialUrl } from '../src/enderecos.js';

const CACHE_SECONDS = 30;
/** Tentativas do ping (fica a menor) e espera máxima de cada uma. */
const PING_TRIES = 2;
const PING_TIMEOUT_MS = 3000;
const TIMEOUT_MS = 5000;
/** O estado.json é reescrito a cada minuto; mais velho do que isto, já não vale. */
const STATUS_MAX_AGE_S = 180;
/** Quem espera pela verificação de outro pedido desiste ao fim disto e faz a sua. */
const SHARED_WAIT_MS = 12000;

/** Verificação em curso (promessa) e última resposta, partilhadas por todos os pedidos. */
let running = null;
let last = null;

export default {
  async fetch(request, env, ctx) {
    const url = new URL(request.url);
    if (url.pathname === '/api/estado') return estado(request, env, ctx);
    if (url.pathname.startsWith('/api/')) return json({ erro: 'não encontrado' }, 404, 'no-store');
    if (url.hostname === 'www.sealerapp.com') {
      return Response.redirect(SITE + url.pathname + url.search, 301);
    }
    return page(url, await env.ASSETS.fetch(request));
  },
};

/** Acrescenta o canonical ao <head> da página. O que não for uma página HTML passa sem mudar. */
function page(url, response) {
  if (response.status !== 200 || !response.headers.get('content-type')?.startsWith('text/html')) return response;
  const href = officialUrl(url.pathname, url.searchParams.get('lang')).replaceAll('&', '&amp;').replaceAll('"', '&quot;');
  return new HTMLRewriter()
    .on('head', {
      element(head) {
        head.append(`<link rel="canonical" href="${href}" />`, { html: true });
      },
    })
    .transform(response);
}

async function estado(request, env, ctx) {
  if (request.method !== 'GET' && request.method !== 'HEAD') {
    return json({ erro: 'método não permitido' }, 405, 'no-store');
  }

  // A cache da Cloudflare não funciona em *.workers.dev; lá, cada pedido verifica o relay.
  const cache = caches.default;
  const key = new Request(new URL('/api/estado', request.url).toString(), { method: 'GET' });
  const cached = await cache.match(key);
  if (cached) return cached;

  const response = json(await sharedCheck(request, env, ctx), 200, `public, max-age=${CACHE_SECONDS}`);
  ctx.waitUntil(cache.put(key, response.clone()));
  return response;
}

/**
 * Uma verificação de cada vez. Com um relay em baixo cada uma demora segundos, e a cache só se
 * enche no fim: sem isto, todas as visitas desse intervalo verificavam os relays outra vez.
 */
async function sharedCheck(request, env, ctx) {
  if (last && Date.now() - last.at < CACHE_SECONDS * 1000) return last.body;
  if (running) {
    const body = await Promise.race([
      running.catch(() => null),
      new Promise((resolve) => setTimeout(() => resolve(null), SHARED_WAIT_MS)),
    ]);
    if (body) return body;
  }
  const mine = checkRelays(request, env).then((body) => {
    last = { at: Date.now(), body };
    return body;
  });
  running = mine;
  const done = mine
    .catch(() => null)
    .then(() => {
      if (running === mine) running = null;
    });
  // Continua mesmo que este visitante feche a página: outros podem estar à espera dela.
  ctx.waitUntil(done);
  return mine;
}

/** Verifica todos os relays e monta a resposta de /api/estado. */
async function checkRelays(request, env) {
  const relays = relayList(env);
  const checks = await Promise.all(
    relays.map(async (r) => {
      // Ao mesmo tempo: com um relay em baixo, a resposta não espera pelas esperas somadas.
      const [ping, on, delivery] = await Promise.all([relayPing(r.url), relayOnline(r.url), relayDelivery(r.url)]);
      return { nome: r.nome, on, delivery, ping };
    }),
  );
  const upCount = checks.filter((c) => c.on).length;
  const timing = pickTiming(checks, env.RELAY_TEMPO);
  const on = timing ? timing.on : false;
  const delivery = timing ? timing.delivery : null;
  return {
    estado: upCount === checks.length && upCount > 0 ? 'on' : upCount > 0 ? 'partial' : 'off',
    relays: checks.map((c) => ({ nome: c.nome, estado: c.on ? 'on' : 'off', ping_ms: c.on ? c.ping : null })),
    medido_em: typeof request.cf?.colo === 'string' ? request.cf.colo : null,
    tempo_relay: timing ? timing.nome : null,
    verificado: new Date().toISOString(),
    envio_media_ms: on && delivery ? delivery.idaAvg : null,
    envios: on && delivery ? delivery.idaCount : 0,
    ultimo_envio_ms: delivery ? delivery.lastIda : null,
    ultimo_envio_medicao: delivery ? delivery.lastIdaAt : null,
    entrega_media_ms: on && delivery ? delivery.avg : null,
    mensagens: on && delivery ? delivery.count : 0,
    janela_minutos: on && delivery ? delivery.minutes : 0,
    ultima_media_ms: delivery ? delivery.lastAvg : null,
    ultima_medicao: delivery ? delivery.lastAt : null,
    envio_mediana_ms: on && delivery ? delivery.idaMedian : null,
    entrega_mediana_ms: on && delivery ? delivery.median : null,
    ultimo_envio_mediana_ms: delivery ? delivery.lastIdaMedian : null,
    ultima_mediana_ms: delivery ? delivery.lastMedian : null,
  };
}

/**
 * Os relays a verificar: RELAYS (lista de { nome, url }) ou, numa configuração antiga, só
 * RELAY_URL (com o nome "relay").
 */
function relayList(env) {
  let list = env.RELAYS;
  if (typeof list === 'string') {
    try {
      list = JSON.parse(list);
    } catch {
      list = null;
    }
  }
  if (Array.isArray(list)) {
    const ok = list.filter((r) => r && typeof r.nome === 'string' && typeof r.url === 'string');
    if (ok.length > 0) return ok;
  }
  return env.RELAY_URL ? [{ nome: 'relay', url: env.RELAY_URL }] : [];
}

/** Tem alguma medição (da última hora ou a última conhecida)? */
function hasTiming(d) {
  if (!d) return false;
  return [d.idaAvg, d.idaMedian, d.lastIda, d.lastIdaMedian, d.avg, d.median, d.lastAvg, d.lastMedian].some(
    (v) => v != null,
  );
}

/** O relay de onde vêm os tempos: o preferido (RELAY_TEMPO) se tiver medições, senão o primeiro que tiver. */
function pickTiming(checks, preferred) {
  const pref = checks.find((c) => c.nome === preferred);
  if (pref && hasTiming(pref.delivery)) return pref;
  return checks.find((c) => hasTiming(c.delivery)) ?? pref ?? checks[0] ?? null;
}

/**
 * Tempo de ida e volta até ao relay, em ms: o que demora a abrir uma ligação TCP à porta 443
 * (fecha-se logo, sem TLS nem pedidos). A menor de PING_TRIES; null se nenhuma abrir.
 */
async function relayPing(relayUrl) {
  if (!relayUrl) return null;
  let hostname;
  try {
    hostname = new URL(relayUrl).hostname;
  } catch {
    return null;
  }
  let best = null;
  for (let i = 0; i < PING_TRIES; i++) {
    let socket;
    try {
      const start = Date.now();
      socket = connect({ hostname, port: 443 });
      await Promise.race([
        socket.opened,
        new Promise((_, reject) => setTimeout(() => reject(new Error('timeout')), PING_TIMEOUT_MS)),
      ]);
      const ms = Date.now() - start;
      best = best == null ? ms : Math.min(best, ms);
    } catch {
      // Sem resposta: não vale a pena esperar outra vez.
      break;
    } finally {
      try {
        socket?.close();
      } catch {
        // Já fechada.
      }
    }
  }
  return best;
}

/** Tenta abrir uma ligação WebSocket ao relay (pelo HAProxy, com TLS) e fecha-a logo. */
async function relayOnline(relayUrl) {
  if (!relayUrl) return false;
  try {
    const res = await fetch(relayUrl, {
      headers: { Upgrade: 'websocket' },
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
    const socket = res.webSocket;
    if (res.status !== 101 || !socket) return false;
    socket.accept();
    socket.close(1000, 'verificacao de estado');
    return true;
  } catch {
    return false;
  }
}

/** Lê os tempos (médias e medianas) publicados pelo relay (envio e entrega, atuais e últimas medições); null se não conseguir. */
async function relayDelivery(relayUrl) {
  if (!relayUrl) return null;
  try {
    const res = await fetch(new URL('/estado.json', relayUrl), {
      headers: { Accept: 'application/json' },
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
    if (!res.ok) return null;
    const d = await res.json();
    const num = (v) => (Number.isFinite(v) && v >= 0 ? Math.round(v) : null);
    // A última medição vale sempre (é a última conhecida); a média atual só se o ficheiro for recente.
    const lastAvg = num(d.ultima_media_ms);
    const lastAt = lastAvg == null ? null : num(d.ultima_medicao);
    const fresh = typeof d.atualizado === 'number' && Date.now() / 1000 - d.atualizado < STATUS_MAX_AGE_S;
    const lastIda = num(d.ultima_ida_ms);
    return {
      idaAvg: fresh ? num(d.ida_media_ms) : null,
      idaCount: fresh ? num(d.ida_amostras) ?? 0 : 0,
      lastIda,
      lastIdaAt: lastIda == null ? null : num(d.ultima_ida_medicao),
      avg: fresh ? num(d.entrega_media_ms) : null,
      count: fresh ? num(d.mensagens) ?? 0 : 0,
      minutes: fresh ? num(d.janela_minutos) ?? 0 : 0,
      lastAvg,
      lastAt,
      idaMedian: fresh ? num(d.ida_mediana_ms) : null,
      median: fresh ? num(d.entrega_mediana_ms) : null,
      lastIdaMedian: lastIda == null ? null : num(d.ultima_ida_mediana_ms),
      lastMedian: lastAvg == null ? null : num(d.ultima_mediana_ms),
    };
  } catch {
    return null;
  }
}

function json(body, status, cacheControl) {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      'Content-Type': 'application/json; charset=utf-8',
      'Cache-Control': cacheControl,
      'X-Content-Type-Options': 'nosniff',
      'Strict-Transport-Security': 'max-age=31536000',
    },
  });
}
