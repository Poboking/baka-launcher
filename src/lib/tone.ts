/** 实例色标：同一台游戏永远是同一个色，换实例一眼能分。色值只从 token 取。 */
import type { InstanceDto } from '../api/types';

const TONES = [
  'var(--color-accent)',
  'var(--color-success)',
  'var(--color-warning)',
  'var(--color-danger)',
  'color-mix(in srgb, var(--color-accent) 55%, var(--color-warning))',
];

export function toneOf(item: Pick<InstanceDto, 'name' | 'gameId'>): string {
  let hash = 0;
  for (const char of `${item.name}${item.gameId}`) {
    hash = (hash * 31 + (char.codePointAt(0) ?? 0)) % 9973;
  }
  return TONES[hash % TONES.length];
}
