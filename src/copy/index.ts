import zhCN from "./zh-CN.json";

/** 玩家可见文案的唯一来源；改文案只动 zh-CN.json，不在组件里写字面量。 */
export const copy = zhCN;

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
