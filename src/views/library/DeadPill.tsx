import { copy } from '../../copy';

/** 目录探测或上游确认失效的标记；复用同一胶囊样式与文案，不在各面板各写一份。 */
export function DeadPill({ reason }: { reason?: string | null }) {
  return (
    <span className="dead-pill" data-tip={reason || copy.install.dead.hint}>
      {copy.install.dead.label}
    </span>
  );
}