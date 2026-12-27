/**
 * Endereços oficiais das páginas, para os motores de pesquisa. Usado em três sítios, para darem
 * sempre o mesmo: o Worker (worker/index.js), a página (src/i18n.js) e o sitemap (vite.config.js).
 *
 * Cada língua tem o seu endereço (?lang=), menos o inglês: um motor de pesquisa que abre a página
 * sem ?lang= vê-a em inglês, por isso /pagina e /pagina?lang=en eram duas cópias da mesma. A versão
 * oficial em inglês é /pagina. Para quem visita nada muda: sem ?lang=, a página continua a seguir
 * a língua do navegador.
 */
export const SITE = 'https://sealerapp.com';
export const SUPPORTED = ['pt', 'en', 'fr', 'es', 'de', 'it', 'ja', 'zh', 'hi', 'ar'];

/** Endereço oficial da página `pathname` na língua `lang` (null ou desconhecida: sem ?lang=). */
export function officialUrl(pathname, lang) {
  const url = new URL(SITE);
  url.pathname = pathname.replace(/\.html$/, '').replace(/\/index$/, '/');
  if (lang !== 'en' && SUPPORTED.includes(lang)) url.searchParams.set('lang', lang);
  return url.href;
}
