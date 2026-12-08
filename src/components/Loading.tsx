import { copy } from '../copy';

/** 视图/代码分割的占位（不转圈：一次浅色脉冲就够，避免"一直转"的假活跃）。 */
export default function Loading() {
  return <div className="loading">{copy.dialog.loading}</div>;
}
