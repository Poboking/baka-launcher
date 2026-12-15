/**
 * 更新汇报：把开发分支上的改动摊成一页人能读的东西。
 *
 * 两个入口共用这一张纸：
 * - 安装页（还没装）：看「我要是装了开发版，会拿到什么」；
 * - 实例页（装过了）：看「我落后几条」，`behind` 由宿主拿已装 commit 算。
 *
 * 三条界面纪律：
 * - **先说结论，再列明细**：落后几条在前，改动列表在后；列表按类型分组，不按时间。
 * - **维护性提交不占位**：docs/chore 只报一个计数，玩家真正关心的是「改了哪些行为」。
 * - **每条都能点开**：玩家不信摘要时，一步就能到上游提交页自己看。
 */
import { useCallback, useEffect, useState } from 'react';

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
 * 一行改动：类型已经在分组标题上说过一遍，这里只留 scope、正文和日期。
 * 整行是一个按钮 —— 玩家不信摘要时，一步就能到上游提交页。
 */
function Row({ item }: { item: ChangelogItem }) {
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
        <span className="changelog-when mono">{item.day.slice(5)}</span>
      </button>
    </li>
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

  const load = useCallback(
    async (force: boolean) => {
      setLoading(true);
      setFailure(null);
      try {
        setReport(await changelogApi.entry(entryId, instanceId, force));
      } catch (raw) {
        // 面板里自己报一句就够：这是可选入口，不该把全局错误面也拉出来。
        setFailure(errorHeadline(raw as { code?: string; message?: string }));
      } finally {
        setLoading(false);
      }
    },
    [entryId, instanceId],
  );

  useEffect(() => {
    void load(false);
  }, [load]);

  const name = entryName ?? report?.entryName ?? entryId;
  const groups = KIND_ORDER.map((kind) => ({
    kind,
    items: (report?.items ?? []).filter((item) => !item.meta && item.kind === kind),
  })).filter((group) => group.items.length > 0);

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
            <span className="muted">{f(copy.changelog.head, { day: report.headDay.slice(5) })}</span>
          )}
          <button
            className="button ghost tiny"
            onClick={() => void openExternal(report.sourceUrl)}
          >
            {copy.changelog.browse}
          </button>
        </div>
      )}

      {loading && !report && <p className="install-note">{copy.changelog.loading}</p>}

      {failure && !report && (
        <div className="warn-line" title={failure}>
          <span>{copy.changelog.failed}</span>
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

          {groups.length === 0 ? (
            <p className="install-note">{copy.changelog.empty}</p>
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
                      <Row key={item.sha} item={item} />
                    ))}
                  </ul>
                </section>
              ))}
            </div>
          )}

          {report.muted > 0 && (
            <p className="install-note">{f(copy.changelog.muted, { count: report.muted })}</p>
          )}
        </>
      )}

      <div className="install-foot">
        <span className="install-note">
          {report
            ? f(copy.changelog.repo, { repo: report.repo })
            : copy.changelog.source}
        </span>
        <div className="install-actions">
          <button className="button ghost" disabled={loading} onClick={() => void load(true)}>
            {loading ? copy.changelog.loading : copy.changelog.refresh}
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