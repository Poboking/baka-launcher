/**
 * 更新汇报：把开发分支上的改动摊成一页人能读的东西。
 *
 * 两个入口共用这一张纸：
 * - 安装页（还没装）：看「我要是装了开发版，会拿到什么」；
 * - 实例页（装过了）：看「我落后几条」，`behind` 由宿主拿已装 commit 算。
 *
 * 迭代口径（尼尔森十条里真正管用的那几条）：
 * - **先说结论，再列明细**：落后几条在前，改动列表在后；列表按类型分组，不按时间。
 * - **默认只给「新的」**：装过开发版时默认只看落后段，全部提交要自己点开 ——
 *   40 条里 38 条是旧的，把它们一起铺出来等于把 2 条真信息埋掉。
 * - **维护性提交不占位**：docs/chore 只报一个计数，玩家真正关心的是「改了哪些行为」。
 * - **状态永远可见**：拉取时给骨架，重拉时保留上一页并只说「正在更新」——
 *   把已有内容清成一句"正在读取"，等于让玩家以为刚才看的东西没了。
 * - **每条都能点开**：玩家不信摘要时，一步就能到上游提交页自己看。
 * - **失败可重试**：错误行旁边就是重试键，不用关掉面板再点进来。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';

import { changelog as changelogApi } from '../../api/client';
import type { Changelog, ChangelogItem } from '../../api/types';
import Modal from '../../components/Modal';
import { copy, errorHeadline, f } from '../../copy';

/** 分组顺序：新内容在前，修复次之，其余垫底。空组不渲染。 */
const KIND_ORDER: ChangelogItem['kind'][] = ['feature', 'fix', 'polish', 'other'];

/** 浏览器打开。插件不可用（浏览器回路、或能力被拒）时退到 window.open，不让按钮变死键。 */
async function openExternal(url: string) {
  try {
    const { openUrl } = await import('@tauri-apps/plugin-opener');
    await openUrl(url);
  } catch {
    window.open(url, '_blank', 'noopener,noreferrer');
  }
}

/**
 * 「3 天前」比「12-12」好读：这一页要回答的是"有多新"，不是"哪一天"。
 * 超过一周就退回日期 —— 那时候精确日子才是玩家要的坐标。
 */
function relativeDay(day: string, today: string): string {
  const ms = Date.parse(`${day}T00:00:00Z`);
  const now = Date.parse(`${today}T00:00:00Z`);
  if (Number.isNaN(ms) || Number.isNaN(now)) return day.slice(5);
  const diff = Math.round((now - ms) / 86_400_000);
  if (diff <= 0) return copy.changelog.today;
  if (diff === 1) return copy.changelog.yesterday;
  if (diff <= 7) return f(copy.changelog.daysAgo, { count: diff });
  return day.slice(5);
}

/**
 * 一行改动：类型已经在分组标题上说过一遍，这里只留 scope、正文和日期。
 * 整行是一个按钮 —— 玩家不信摘要时，一步就能到上游提交页。
 */
function Row({ item, today }: { item: ChangelogItem; today: string }) {
  return (
    <li className="changelog-row">
      <button
        className="changelog-link"
        onClick={() => void openExternal(item.url)}
        title={f(copy.changelog.openCommit, { sha: item.short })}
      >
        <span className="changelog-text">
          {item.scope && <span className="changelog-scope">{item.scope}</span>}
          {item.text}
        </span>
        <span className="changelog-when mono">{relativeDay(item.day, today)}</span>
      </button>
    </li>
  );
}

/** 加载骨架：三行等宽条，形状与真列表一致，免得内容到位时整页跳一下。 */
function Skeleton() {
  return (
    <div className="changelog-groups" aria-hidden="true">
      {[0, 1, 2].map((index) => (
        <div key={index} className="changelog-skel" />
      ))}
    </div>
  );
}

export default function ChangelogDialog({
  entryId,
  entryName,
  instanceId,
  onClose,
  onInstallDev,
}: {
  entryId: string;
  entryName?: string;
  /** 给了就带上「已装的 commit」，汇报里能算出落后几条。 */
  instanceId?: string;
  onClose: () => void;
  /** 有这条时底部给一个主动作：直接用开发版装一遍（安装页传，实例页不传）。 */
  onInstallDev?: () => void;
}) {
  const [report, setReport] = useState<Changelog | null>(null);
  const [loading, setLoading] = useState(true);
  const [failure, setFailure] = useState<string | null>(null);
  /** `only` = 只看已装版本之后的新提交（默认）；`all` = 全部。 */
  const [range, setRange] = useState<'only' | 'all'>('only');
  const loadSeq = useRef(0);

  const load = useCallback(
    async (force: boolean) => {
      const seq = ++loadSeq.current;
      setLoading(true);
      setFailure(null);
      try {
        const next = await changelogApi.entry(entryId, instanceId, force);
        if (seq !== loadSeq.current) return;
        setReport(next);
      } catch (raw) {
        if (seq !== loadSeq.current) return;
        // 面板里自己报一句就够：这是可选入口，不该把全局错误面也拉出来。
        setFailure(errorHeadline(raw as { code?: string; message?: string }));
      } finally {
        if (seq === loadSeq.current) setLoading(false);
      }
    },
    [entryId, instanceId],
  );

  useEffect(() => {
    // 切换条目/实例时不能把上一条的汇报留在屏幕上；旧请求回包也按序号丢弃。
    setReport(null);
    setRange('only');
    void load(false);
    return () => {
      loadSeq.current += 1;
    };
  }, [load]);

  const name = entryName ?? report?.entryName ?? entryId;
  /** 能不能切「只看新增」：落后数为 0 或算不出（跨分支、太久没更新）时没有"新增段"。 */
  const canNarrow = Boolean(report && report.behind > 0 && !report.truncated);
  const today = new Date().toISOString().slice(0, 10);

  /** 只留已装 commit 之后的那些条目；`behind` 就是它的长度（宿主按同一批提交算的）。 */
  const visible = useMemo(() => {
    const items = report?.items ?? [];
    if (!canNarrow || range === 'all') return items;
    return items.slice(0, report?.behind ?? 0);
  }, [report, canNarrow, range]);

  const groups = KIND_ORDER.map((kind) => ({
    kind,
    items: visible.filter((item) => !item.meta && item.kind === kind),
  })).filter((group) => group.items.length > 0);

  const muted = useMemo(
    () => visible.filter((item) => item.meta).length,
    [visible],
  );

  return (
    <Modal wide label={copy.changelog.title} onClose={onClose} className="changelog-dialog">
      <div className="install-head">
        <h2>
          {name}
          <span className="changelog-title-note">{copy.changelog.title}</span>
        </h2>
        <button className="button ghost tiny" onClick={onClose}>
          {copy.actions.close}
        </button>
      </div>

      {report && (
        <div className="changelog-meta">
          <span className="channel-pill is-dev mono">{report.branch}</span>
          {report.headDay && (
            <span className="muted">
              {f(copy.changelog.head, { day: relativeDay(report.headDay, today) })}
            </span>
          )}
          <button
            className="button ghost tiny"
            onClick={() => void openExternal(report.sourceUrl)}
          >
            {copy.changelog.browse}
          </button>
        </div>
      )}

      {/* 首屏没有旧内容时才占位：有旧内容就让旧内容站着，重拉只在工具条上说一句。 */}
      {loading && !report && <Skeleton />}

      {failure && (
        <div className="warn-line">
          <span>{copy.changelog.failed}</span>
          <button className="button tiny ghost" onClick={() => void load(true)}>
            {copy.actions.retry}
          </button>
        </div>
      )}

      {report && (
        <>
          {/* 先说结论：装过开发版就给「落后几条」；装的是发布版就说明两条线不可比；
              没装过就说「下面是最近的改动」。 */}
          <p className="changelog-verdict">
            {report.installedSha === null ? (
              <span className="muted">{copy.changelog.never}</span>
            ) : report.installedChannel === 'stable' ? (
              <span className="muted">
                {f(copy.changelog.stableLine, { short: report.installedSha.slice(0, 8) })}
              </span>
            ) : report.behind === 0 ? (
              <span className="ok">{copy.changelog.latest}</span>
            ) : (
              <span className="changelog-new">
                {f(report.truncated ? copy.changelog.behindMany : copy.changelog.behind, {
                  short: report.installedSha.slice(0, 8),
                  count: report.behind,
                })}
              </span>
            )}
          </p>

          {/* 区间开关：只在真有"新增段"时出现。没有选择的地方不给开关。 */}
          {canNarrow && (
            <div className="changelog-toolbar">
              <div className="segmented">
                <button
                  type="button"
                  className={range === 'only' ? 'seg is-active' : 'seg'}
                  aria-pressed={range === 'only'}
                  onClick={() => setRange('only')}
                >
                  {f(copy.changelog.rangeNew, { count: report.behind })}
                </button>
                <button
                  type="button"
                  className={range === 'all' ? 'seg is-active' : 'seg'}
                  aria-pressed={range === 'all'}
                  onClick={() => setRange('all')}
                >
                  {f(copy.changelog.rangeAll, { count: report.items.length })}
                </button>
              </div>
            </div>
          )}

          {groups.length === 0 ? (
            <p className="install-note">
              {range === 'only' && canNarrow ? copy.changelog.emptyNew : copy.changelog.empty}
            </p>
          ) : (
            <div className="changelog-groups">
              {groups.map((group) => (
                <section key={group.kind} className="changelog-group">
                  <h3 className="changelog-group-head">
                    <span className={`changelog-kind is-${group.kind}`}>
                      {copy.changelog.kind[group.kind]}
                    </span>
                    <span className="muted">{group.items.length}</span>
                  </h3>
                  <ul className="changelog-list">
                    {group.items.map((item) => (
                      <Row key={item.sha} item={item} today={today} />
                    ))}
                  </ul>
                </section>
              ))}
            </div>
          )}

          {muted > 0 && (
            <p className="install-note">{f(copy.changelog.muted, { count: muted })}</p>
          )}
        </>
      )}

      <div className="install-foot">
        <span className="install-note">
          {report && !loading
            ? f(copy.changelog.fetchedAt, { time: report.fetchedAt.slice(5, 16).replace('T', ' ') })
            : copy.changelog.source}
        </span>
        <div className="install-actions">
          <button className="button ghost" disabled={loading} onClick={() => void load(true)}>
            {loading ? copy.changelog.refreshing : copy.changelog.refresh}
          </button>
          {onInstallDev && (
            <button className="button primary" onClick={onInstallDev}>
              {copy.changelog.installDev}
            </button>
          )}
        </div>
      </div>
    </Modal>
  );
}