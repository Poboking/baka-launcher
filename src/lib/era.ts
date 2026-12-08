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

let cached: Promise<GameDefinition> | null = null;

/** 定义只取一次；失败不缓存，下次重试。 */
export function eraDefinition(): Promise<GameDefinition> {
  if (!cached) {
    cached = games.define(ERA_GAME_ID).catch((error) => {
      cached = null;
      throw error;
    });
  }
  return cached;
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
): CreateInstanceRequest {
  return {
    name,
    sourceRoot,
    adapterId: ERA_GAME_ID,
    gameId: ERA_GAME_ID,
    candidateId,
    isolation: 'overlay',
    includeSaves: false,
    runtimeId,
  };
}

/** 目录里只有一个候选时用它；多候选由 UI 让玩家选。 */
export function recommendedCandidate(def: GameDefinition) {
  return def.executables.find((item) => item.recommended) ?? def.executables[0] ?? null;
}
