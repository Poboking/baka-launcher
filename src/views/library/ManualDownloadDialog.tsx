import { useEffect, useRef, useState } from 'react';
import Modal from '../../components/Modal';
import { copy } from '../../copy';
import { openExternal } from '../../lib/openExternal';
import { DeadPill } from './DeadPill';
import type { ManualDownloadLink } from './manualDownload';
import { copyText, providerClass } from './resourceHelpers';

interface CopyFeedback {
  key: string;
  ok: boolean;
}

/**
 * 手动下载浮层：所有网盘资源共用的“链接 + 提取码”入口。
 *
 * 尼尔森原则落点：状态可见（复制成功/失败即时反馈）、贴近玩家语言（链接/提取码/打开链接）、
 * 用户可控（Esc / 关闭 / 外部浏览器打开，不改游戏文件）、一致（同一组件服务游戏与口上/补丁）、
 * 识别而非记忆（提取码与对应链接成组展示）、容错（失效来源沿用 DeadPill，空态有说明）。
 */
export default function ManualDownloadDialog({
  name,
  links,
  onClose,
}: {
  name: string;
  links: ManualDownloadLink[];
  onClose: () => void;
}) {
  const [feedback, setFeedback] = useState<CopyFeedback | null>(null);
  const timerRef = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    },
    [],
  );

  const copyValue = (key: string, value: string) => {
    void copyText(value).then((ok) => {
      setFeedback({ key, ok });
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => setFeedback(null), 1600);
    });
  };

  const copyLabel = (key: string, idle: string) => {
    if (feedback?.key !== key) return idle;
    return feedback.ok ? copy.manualDownload.copied : copy.manualDownload.copyFailed;
  };

  return (
    <Modal wide className="manual-dl-dialog" label={copy.manualDownload.title} onClose={onClose}>
      <div className="install-head">
        <div className="install-heading">
          <h2>{copy.manualDownload.title}</h2>
          <span className="install-source">{name}</span>
        </div>
        <button type="button" className="button ghost tiny" onClick={onClose}>
          {copy.actions.close}
        </button>
      </div>

      {links.length === 0 ? (
        <p className="manual-dl-empty">{copy.manualDownload.empty}</p>
      ) : (
        <ul className="manual-dl-list">
          {links.map((link) => {
            const urlKey = `${link.key}:url`;
            return (
              <li key={link.key} className="manual-dl-item">
                <div className="manual-dl-item-head">
                  <span className={`lib-provider ${providerClass(link.provider, link.kind)}`}>
                    {link.provider}
                  </span>
                  {link.dead && <DeadPill reason={link.deadReason} />}
                  {link.label && link.label !== link.provider && (
                    <span className="manual-dl-label">{link.label}</span>
                  )}
                </div>

                <p className="manual-dl-url">{link.url}</p>

                {link.codes.map((code, index) => {
                  const codeKey = `${link.key}:code:${index}`;
                  return (
                    <div key={codeKey} className="manual-dl-code">
                      <span>{copy.manualDownload.codeLabel}</span>
                      <code>{code}</code>
                      <button
                        type="button"
                        className="button compact ghost"
                        onClick={() => copyValue(codeKey, code)}
                      >
                        {copyLabel(codeKey, copy.manualDownload.copyCode)}
                      </button>
                    </div>
                  );
                })}

                <div className="manual-dl-actions">
                  <button
                    type="button"
                    className="button compact"
                    onClick={() => copyValue(urlKey, link.url)}
                  >
                    {copyLabel(urlKey, copy.manualDownload.copyLink)}
                  </button>
                  <button
                    type="button"
                    className="button compact primary"
                    aria-label={`${copy.manualDownload.openLink} · ${link.provider}`}
                    onClick={() => void openExternal(link.url)}
                  >
                    {copy.manualDownload.openLink}
                  </button>
                </div>
              </li>
            );
          })}
        </ul>
      )}
    </Modal>
  );
}