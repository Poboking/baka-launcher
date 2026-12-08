/**
 * eraTW 的适配输入（adapter 在 TS 侧编译，宿主不认识内容语义）。
 *
 * 内容根是 X-2 的关键：没有声明 `ERB` / `CSV`，内容包计划会被宿主按
 * 「目标根不在实例已声明的内容根内」直接拒绝（fail-closed，正确行为）。
 */
import type { CreateInstanceRequest, LaunchProfile } from '../api/types';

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
      },
      {
        id: 'csv',
        label: 'CSV',
        relativePath: 'CSV',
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
