// 实例详情页的文案：`detail` / `content` / `saves` 三段。
//
// 它们只在懒加载的详情视图里用，所以单独成文件——留在 `zh-CN.json` 就会被塞进首屏主包。
// 仍然只有一份文案源（这个 JSON），`pnpm copy:export` 会把两份合并导出。
import zhCN from "./zh-CN.detail.json";

export const detailCopy = zhCN.detail;
export const contentCopy = zhCN.content;
export const savesCopy = zhCN.saves;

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
