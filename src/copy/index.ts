import { getBundle, type MainCopy } from "./locale";

/**
 * 玩家可见文案的当前语言视图；文案源在 `src/copy/<locale>*.json`，
 * 组件不直接依赖具体语言文件。
 */
export const copy = new Proxy({} as MainCopy, {
  get(_target, key: string) {
    return (getBundle().main as Record<string, unknown>)[key];
  },
});

/** `启动 {count} 次` → `启动 3 次`。缺变量时保留占位符，便于导出时发现。 */
export function f(template: string, vars: Record<string, string | number>): string {
  return template.replace(/\{(\w+)\}/g, (whole, key: string) =>
    key in vars ? String(vars[key]) : whole,
  );
}

/** 错误码 → 玩家文案；未知错误回落到通用句，原始信息只进「技术详情」。 */
export function errorText(code: string | undefined): string {
  if (code && code in copy.errors) {
    return copy.errors[code as keyof typeof copy.errors];
  }
  return copy.errors.generic;
}

/** 错误面主文案：先按错误码取本地文案；只有宿主没给码时才退回 message。
 *  Rust 的 message 是给排障看的原始串，一律进「技术详情」，不上主行。 */
export function errorHeadline(error: { code?: string; message?: string }): string {
  // 磁盘满在契约里没有独立错误码，宿主用 LAUNCHER_INTERNAL + 明确 message 表达。
  if (error.message?.includes('磁盘空间不足')) return copy.errors.diskFull;
  return error.code ? errorText(error.code) : error.message || copy.errors.generic;
}

/** 折叠层正文：码、原始 message、detail 全部保留。
 *  未知码时主行只剩通用句，这一层是唯一的可查线索，不能只放 detail。 */
export function errorDetail(error: {
  code?: string;
  message?: string;
  detail?: string | null;
}): string {
  const head = [error.code, error.message].filter(Boolean).join(" · ");
  return error.detail ? `${head}\n${error.detail}` : head;
}

export function stateText(state: string): string {
  return state in copy.state ? copy.state[state as keyof typeof copy.state] : state;
}

/** 退出原因：宿主给的是 `user` / `killed` / `clean` / `crash`（旧数据也有 `crashed` / `exited`），界面上不出现英文。 */
export function exitReasonText(reason: string): string {
  return reason in copy.exitReason
    ? copy.exitReason[reason as keyof typeof copy.exitReason]
    : reason;
}

export function taskStateText(state: string): string {
  return state in copy.taskState
    ? copy.taskState[state as keyof typeof copy.taskState]
    : state;
}

export function kindText(kind: string): string {
  return kind in copy.kind ? copy.kind[kind as keyof typeof copy.kind] : kind;
}

/** 任务的一行说明：优先用稳定的 `messageKey`，没有就用 kind 标签。 */
export function taskLine(task: {
  kind: string;
  progress?: { messageKey?: string } | null;
}): string {
  const key = task.progress?.messageKey;
  if (key && key in copy.task) {
    return copy.task[key as keyof typeof copy.task];
  }
  return kindText(task.kind);
}