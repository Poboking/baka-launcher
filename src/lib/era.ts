/**
 * era 系适配输入：**目录布局一律来自宿主定义**（`launcher_game_define`）。
 *
 * 这里只保留"era 系"这一件事的判断（默认隔离模式、`sav/` 的含义），
 * 不再写死 `ERB` / `CSV` / `sav` 这些路径——它们属于 `games/eratw.json`。
 * 换第二个 era 游戏时，前端一行都不用改。
 */
import { games } from '../api/client';
import type { CreateInstanceRequest, GameDefinition, LaunchProfile } from '../api/types';

export const ERA_GAME_ID = 'eratw';

const cached = new Map<string, Promise<GameDefinition>>();

/** 按游戏定义 id 取一次；失败不缓存，下次重试。 */
export function eraDefinition(gameId: string = ERA_GAME_ID): Promise<GameDefinition> {
  const key = gameId || ERA_GAME_ID;
  let pending = cached.get(key);
  if (!pending) {
    pending = games.define(key).catch((error) => {
      cached.delete(key);
      throw error;
    });
    cached.set(key, pending);
  }
  return pending;
}

export function eraProfile(
  def: GameDefinition,
  candidateId: string,
  relativePath: string,
): LaunchProfile {
  return {
    candidateId,
    executable: {
      relativePath,
      args: [],
      env: {},
      windowMode: 'auto',
      sha256: null,
    },
    cwdRelative: '.',
    saveRoots: def.saveRoots,
    contentRoots: def.contentRoots,
    warnings: [],
  };
}

export function eraRequest(
  name: string,
  sourceRoot: string,
  candidateId: string,
  runtimeId?: string,
  gameId: string = ERA_GAME_ID,
): CreateInstanceRequest {
  const resolvedGame = gameId || ERA_GAME_ID;
  return {
    name,
    sourceRoot,
    adapterId: resolvedGame,
    gameId: resolvedGame,
    candidateId,
    isolation: 'overlay',
    includeSaves: true,
    runtimeId,
  };
}

/** 目录里只有一个候选时用它；多候选由 UI 让玩家选。 */
export function recommendedCandidate(def: GameDefinition) {
  return def.executables.find((item) => item.recommended) ?? def.executables[0] ?? null;
}

/**
 * 探测结果的相对路径可能带一层包装目录（解压时多套了一层）：
 * 拆出真正的游戏根与该根下的 exe。sav/ERB/CSV 都相对游戏根，不能留在外层目录上。
 */
export function resolveCandidateRoot(
  dir: string,
  relativePath: string,
): { root: string; exe: string } {
  const normalized = relativePath.replace(/\\/g, '/');
  const cut = normalized.lastIndexOf('/');
  if (cut < 0) return { root: dir, exe: normalized };
  const wrapper = normalized.slice(0, cut).split('/').join('\\');
  const base = dir.replace(/[\\/]+$/, '');
  return { root: `${base}\\${wrapper}`, exe: normalized.slice(cut + 1) };
}
