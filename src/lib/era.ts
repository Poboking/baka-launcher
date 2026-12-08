/**
 * eraTW 的适配输入（adapter 在 TS 侧编译，宿主不认识内容语义）。
 *
 * 内容根是 X-2 的关键：没有声明 `ERB` / `CSV`，内容包计划会被宿主按
 * 「目标根不在实例已声明的内容根内」直接拒绝（fail-closed，正确行为）。
 * `accepts` 是每根的类型白名单：未知 kind 直接拒绝，已知 kind 才落盘。
 */
import type { CreateInstanceRequest, LaunchProfile } from '../api/types';

/** era 系内容包的已知类型（P5-0 冻结前的宽松集合：ERB / CSV / 资源 / 补丁 / 插件）。 */
const ERA_PACK_KINDS = ['script', 'mod', 'patch', 'data', 'resource', 'plugin'];

export function eraProfile(relativePath: string): LaunchProfile {
  return {
    candidateId: 'eratw',
    executable: {
      relativePath,
      args: [],
      env: {},
      windowMode: 'auto',
      sha256: null,
    },
    cwdRelative: '.',
    saveRoots: [
      {
        id: 'saves',
        label: 'sav',
        relativePath: 'sav',
      },
    ],
    contentRoots: [
      {
        id: 'erb',
        label: 'ERB',
        relativePath: 'ERB',
        accepts: ERA_PACK_KINDS,
      },
      {
        id: 'csv',
        label: 'CSV',
        relativePath: 'CSV',
        accepts: ERA_PACK_KINDS,
      },
    ],
    warnings: [],
  };
}

export function eraRequest(name: string, sourceRoot: string): CreateInstanceRequest {
  return {
    name,
    sourceRoot,
    adapterId: 'eratw',
    gameId: 'eratw',
    candidateId: 'eratw',
    isolation: 'overlay',
    includeSaves: false,
  };
}
