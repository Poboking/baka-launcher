/**
 * 库页的两个入口：添加本地游戏 / 在线安装。
 *
 * 从 `LibraryView` 切出来按需加载：目录探测、候选列表与 era 适配只在玩家点开时
 * 才需要，不该占首屏主包。组件自己持有 dialog 与 busy，父级只负责摆位置。
 */
import { useState } from 'react';

import { catalog, games, library as libraryApi, pick } from '../../api/client';
import type { CandidateExecutable } from '../../api/types';
import { copy } from '../../copy';
import { eraDefinition, eraProfile, eraRequest, recommendedCandidate } from '../../lib/era';
import { lastSegment } from '../../lib/format';
import {
  refreshLibrary,
  refreshTasks,
  reportError,
  reportFrom,
  useStorageMigrating,
} from '../../store/launcher';

const ONLINE_PACKAGE = 'eratheworld.zip';

export default function LibraryActions({ variant }: { variant: 'header' | 'empty' }) {
  const [busy, setBusy] = useState<string | null>(null);
  const [pending, setPending] = useState<{ dir: string; candidates: CandidateExecutable[] } | null>(
    null,
  );
  const migrating = useStorageMigrating();

  const create = async (dir: string, candidate: CandidateExecutable) => {
    setBusy('create');
    try {
      const def = await eraDefinition();
      await libraryApi.create(
        eraRequest(lastSegment(dir), dir, candidate.id, def.runtimeId),
        eraProfile(def, candidate.id, candidate.relativePath),
      );
      setPending(null);
      await Promise.all([refreshLibrary(), refreshTasks()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  const addGame = async () => {
    try {
      const dir = await pick.sourceRoot(copy.dialog.pickFolderTitle);
      if (!dir) return;
      setBusy('probe');
      const candidates = await games.probe(dir);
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
      setBusy(null);
    }
  };

  const installOnline = async () => {
    setBusy('install');
    try {
      const page = await catalog.touhou(false);
      const entry = page.entries.find(
        (item) =>
          item.fileName?.toLowerCase() === ONLINE_PACKAGE && item.downloadUrl && item.sha1,
      );
      const def = await eraDefinition();
      if (!entry) {
        reportError({ message: copy.errors.noCatalogEntry });
        return;
      }
      const candidate = recommendedCandidate(def);
      if (!candidate) {
        reportError({ message: copy.errors.noExecutable });
        return;
      }
      await catalog.install(
        entry.id,
        eraRequest(entry.name, '', candidate.id, def.runtimeId),
        eraProfile(def, candidate.id, candidate.file),
      );
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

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
              {copy.actions.addGame}
            </button>
            <button
              className="button primary"
              onClick={() => void installOnline()}
              disabled={busy !== null || migrating}
            >
              {copy.actions.installOnline}
            </button>
          </>
        ) : (
          <>
            <button
              className="button primary"
              onClick={() => void installOnline()}
              disabled={busy !== null || migrating}
            >
              {copy.actions.installOnline}
            </button>
            <button
              className="button ghost"
              onClick={() => void addGame()}
              disabled={busy !== null || migrating}
            >
              {copy.actions.chooseFolder}
            </button>
          </>
        )}
      </div>

      {pending && (
        <div className="overlay" role="dialog" aria-modal="true">
          <div className="dialog">
            <h2>{copy.dialog.chooseExecutable}</h2>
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
          </div>
        </div>
      )}
    </>
  );
}
