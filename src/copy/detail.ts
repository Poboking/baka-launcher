// 实例详情页的文案：`detail` / `content` / `saves` 三段，按当前语言读取。
import { getBundle, type DetailDoc } from './locale';

function section<K extends keyof DetailDoc>(key: K): DetailDoc[K] {
  return new Proxy({} as DetailDoc[K], {
    get(_target, prop: string) {
      return (getBundle().detail[key] as Record<string, unknown>)[prop];
    },
  });
}

export const detailCopy = section('detail');
export const contentCopy = section('content');
export const savesCopy = section('saves');

/** 隔离方式与 overlay 模式：`overlay · hardlink` 这种内部词不上界面。 */
export function isolationText(isolation: string): string {
  return isolation in detailCopy.isolation
    ? detailCopy.isolation[isolation as keyof typeof detailCopy.isolation]
    : isolation;
}

export function overlayModeText(mode: string): string {
  return mode in detailCopy.overlayMode
    ? detailCopy.overlayMode[mode as keyof typeof detailCopy.overlayMode]
    : mode;
}

/** 冲突种类：后端用短横线，文案表用驼峰，映射不到就照原样（不吞掉信息）。 */
export function conflictKindText(kind: string): string {
  const key = kind.replace(/-([a-z])/g, (_, char: string) => char.toUpperCase());
  return key in detailCopy.conflictKind
    ? detailCopy.conflictKind[key as keyof typeof detailCopy.conflictKind]
    : kind;
}

/** 备份来源：手动 / 自动 / 恢复前 / 装包前 / 启动前。 */
export function backupReasonText(reason: string): string {
  const key = reason.replace(/-([a-z])/g, (_, char: string) => char.toUpperCase());
  return key in detailCopy.backupReason
    ? detailCopy.backupReason[key as keyof typeof detailCopy.backupReason]
    : reason;
}