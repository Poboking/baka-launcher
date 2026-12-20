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

/** 口上资源只收录 eraTW（含蛇版）；与宿主 `engine/koujou.rs::instance_supports_koujou` 同口径。 */
export function supportsKoujou(gameId: string): boolean {
  return gameId === ERA_GAME_ID;
}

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
 * 探测结果的相对路径可能带一层包装目录（解压时多套了一层），exe 也可能在游戏根
 * 的子目录里（`Emuera/Emuera.exe`）：拆出真正的游戏根与该根下的 exe。
 * sav/ERB/CSV 都相对游戏根，不能留在外层目录、也不能错位到 exe 所在子目录。
 *
 * 宿主回传 `rootRelativePath` 时以它为准；旧宿主没有这个字段，退回按"exe 的父目录"
 * 拆（只对根层/包装目录布局成立）。
 */
export function resolveCandidateRoot(
  dir: string,
  relativePath: string,
  rootRelativePath?: string,
): { root: string; exe: string } {
  const segments = (value: string) =>
    value
      .replace(/\\/g, '/')
      .split('/')
      .filter((part) => part !== '' && part !== '.' && part !== '..');
  const relParts = segments(relativePath);
  const declaredRoot = typeof rootRelativePath === 'string' ? segments(rootRelativePath) : null;
  let rootParts = declaredRoot ?? relParts.slice(0, -1);
  if (rootParts.length >= relParts.length) rootParts = relParts.slice(0, -1);
  const exe = relParts.slice(rootParts.length).join('/');
  if (rootParts.length === 0) return { root: dir, exe };

  const sep = dir.includes('\\') ? '\\' : '/';
  const base = dir.replace(/[\\/]+$/, '');
  const prefix = base === '' ? sep : `${base}${sep}`;
  return { root: `${prefix}${rootParts.join(sep)}`, exe };
}
