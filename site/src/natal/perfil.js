/**
 * Altura da neve em cima do logótipo, em unidades da imagem (1 = lado da imagem).
 *
 * A imagem parada e o 3D usam esta mesma conta: quando um substitui o outro, a
 * neve fica igual e a troca não se nota.
 *   x: posição a partir do centro; incl: inclinação do topo nesse ponto;
 *   u: -1 na ponta esquerda, 1 na direita.
 */
const ALTURA = 0.052;

export function alturaNeve(x, incl, u) {
  const plano = Math.max(0, 1 - incl / 2.2);
  const ponta = Math.sqrt(Math.max(0, 1 - Math.pow(Math.abs(u), 5)));
  const onda = 1 + 0.16 * Math.sin(x * 13 + 1.3) + 0.08 * Math.sin(x * 29 + 0.4) + 0.03 * Math.sin(x * 61 + 2.1);
  return ALTURA * Math.pow(plano, 0.7) * ponta * onda;
}
