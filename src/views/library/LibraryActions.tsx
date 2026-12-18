/**
 * 库页的两个入口：添加本地游戏 / 在线安装。
 *
 * 从 `LibraryView` 切出来按需加载：目录探测、候选列表与 era 适配只在玩家点开时
 * 才需要，不该占首屏主包。组件自己持有 dialog 与 busy，父级只负责摆位置。
 */
import { useRef, useState } from 'react';

import { games, library as libraryApi, pick } from '../../api/client';
import type { CandidateExecutable } from '../../api/types';
import Modal from '../../components/Modal';
import { copy } from '../../copy';
import { eraDefinition, eraProfile, eraRequest, resolveCandidateRoot } from '../../lib/era';
import { lastSegment } from '../../lib/format';
import {
  refreshLibrary,
  refreshTasks,
  reportError,
  reportFrom,
  useStorageMigrating,
} from '../../store/launcher';
import InstallDialog from './InstallDialog';

/** 宿主新版探测结果多带 `rootRelativePath`；旧宿主没有这个字段，按可选处理。 */
type ProbedCandidate = CandidateExecutable & { rootRelativePath?: string };

export default function LibraryActions({ variant }: { variant: 'header' | 'empty' }) {
  const [busy, setBusy] = useState<string | null>(null);
  const [installing, setInstalling] = useState(false);
  const [pending, setPending] = useState<{ dir: string; candidates: ProbedCandidate[] } | null>(
    null,
  );
  // 按钮的 disabled 要等下一次渲染才生效：同一帧里的双击会发两次创建。
  const creatingRef = useRef(false);
  const probingRef = useRef(false);
  const migrating = useStorageMigrating();

  const create = async (dir: string, candidate: ProbedCandidate) => {
    if (creatingRef.current) return;
    creatingRef.current = true;
    setBusy('create');
    try {
      const def = await eraDefinition();
      const target = resolveCandidateRoot(dir, candidate.relativePath, candidate.rootRelativePath);
      await libraryApi.create(
        eraRequest(lastSegment(target.root), target.root, candidate.id, def.runtimeId),
        eraProfile(def, candidate.id, target.exe),
      );
      setPending(null);
      await Promise.all([refreshLibrary(), refreshTasks()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      creatingRef.current = false;
      setBusy(null);
    }
  };

  const addGame = async () => {
    if (probingRef.current || creatingRef.current) return;
    probingRef.current = true;
    try {
      const dir = await pick.sourceRoot(copy.dialog.pickFolderTitle);
      if (!dir) return;
      setBusy('probe');
      const candidates: ProbedCandidate[] = await games.probe(dir);
      if (candidates.length === 0) {
        reportError({ message: copy.errors.noExecutable });
        return;
      }
      if (candidates.length > 1) {
        setPending({ dir, candidates });
        return;
      }
      await create(dir, candidates[0]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      probingRef.current = false;
      setBusy(null);
    }
  };

  const installOnline = () => setInstalling(true);

  return (
    <>
      <div className={variant === 'header' ? 'view-actions' : 'empty-actions'}>
        {variant === 'header' ? (
          <>
            {/* 主操作只有一个：在线安装。选目录是给老玩家的旁路，压成 ghost。 */}
            <button
              className="button ghost"
              onClick={() => void addGame()}
              disabled={busy !== null || migrating}
            >
              {busy === 'probe'
                ? copy.actions.probing
                : busy === 'create'
                  ? copy.actions.creating
                  : copy.actions.addGame}
            </button>
            <button
              className="button primary"
              data-testid="open-install"
              onClick={installOnline}
              disabled={busy !== null || migrating}
            >
              {copy.actions.installOnline}
            </button>
          </>
        ) : (
          <>
            <button
              className="button primary"
              data-testid="open-install"
              onClick={installOnline}
              disabled={busy !== null || migrating}
            >
              {copy.actions.installOnline}
            </button>
            <button
              className="button ghost"
              onClick={() => void addGame()}
              disabled={busy !== null || migrating}
            >
              {busy === 'probe'
                ? copy.actions.probing
                : busy === 'create'
                  ? copy.actions.creating
                  : copy.actions.chooseFolder}
            </button>
          </>
        )}
      </div>

      {installing && <InstallDialog onClose={() => setInstalling(false)} />}

      {pending && (
        <Modal label={copy.dialog.chooseExecutable} onClose={() => setPending(null)}>
          <h2>{copy.dialog.chooseExecutable}</h2>
          {/* 列出同一个目录里的多个入口时，先说清是哪个目录：玩家可能刚选错了一层。 */}
          <p className="muted mono">{pending.dir}</p>
          <div className="options">
            {pending.candidates.map((candidate) => (
              <button
                key={candidate.id}
                className="option"
                disabled={busy !== null || migrating}
                onClick={() => void create(pending.dir, candidate)}
              >
                <span>{candidate.relativePath}</span>
                {candidate.recommended && <small>{copy.candidates.recommended}</small>}
              </button>
            ))}
          </div>
          <button className="button ghost" onClick={() => setPending(null)}>
            {copy.actions.cancel}
          </button>
        </Modal>
      )}
    </>
  );
}
