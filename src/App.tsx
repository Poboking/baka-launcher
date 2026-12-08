import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { copy, errorText, f } from './copy';

interface EraCandidate {
  id: string;
  relativePath: string;
  arch: string | null;
  recommended: boolean;
}

interface StoredExecutable {
  relativePath: string;
  args: string[];
  env: Record<string, string>;
  windowMode: string;
}

interface StoredInstance {
  id: string;
  name: string;
  adapterId: string;
  gameId: string;
  createdAt: string;
  updatedAt: string;
  sourceRoot: string | null;
  isolation: string;
  state: string;
  baseId: string | null;
  overlayMode: string;
  executable: StoredExecutable;
  executableTrust: { sha256: string; size: number; approvedAt: string } | null;
  launchCount: number;
  lastLaunchedAt: string | null;
  notes: string | null;
}

type InstanceDto = StoredInstance & {
  instanceRoot: string;
  gameRoot: string;
};

interface ProcessStatus {
  instanceId: string;
  state: string;
  pid: number | null;
  startedAt: string | null;
  elapsedMs: number;
  exitCode: number | null;
  exitReason: string | null;
  lastError: { code: string; message: string; detail?: string } | null;
}

interface LauncherError {
  code?: string;
  message?: string;
  detail?: string;
}

interface TaskEvent {
  task?: TaskDto;
}

interface TaskDto {
  id: string;
  kind: string;
  instanceId: string | null;
  state: string;
  error?: LauncherError | null;
  progress?: { messageKey?: string; done?: number; total?: number } | null;
}

interface CatalogEntry {
  id: string;
  name: string;
  fileName: string | null;
  downloadUrl: string | null;
  sha1: string | null;
}

interface CatalogPage {
  entries: CatalogEntry[];
}

interface BaseVersion {
  id: string;
  version: string;
  createdAt: string;
  identity: string;
  current: boolean;
  usedBy: number;
}

interface RestorePoint {
  id: string;
  kind: string;
  label: string;
  createdAt: string;
  state: string;
}

function taskText(task: TaskDto | undefined): string | null {
  if (!task) return null;
  const key = task.progress?.messageKey;
  if (!key || !(key in copy.task)) return null;
  const text = copy.task[key as keyof typeof copy.task];
  const done = task.progress?.done ?? 0;
  const total = task.progress?.total ?? 0;
  if (total <= 0) return text;
  const percent = Math.min(99, Math.floor((done / total) * 100));
  return `${text} ${percent}%`;
}

function errorOf(err: unknown): LauncherError {
  if (typeof err === 'object' && err !== null) {
    return err as LauncherError;
  }
  return { message: String(err) };
}

function stateLabel(state: string): string {
  return state in copy.state ? copy.state[state as keyof typeof copy.state] : state;
}

function folderName(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? 'era';
}

function eraProfile(relativePath: string) {
  return {
    candidateId: 'eratw',
    executable: {
      relativePath,
      args: [],
      env: {},
      windowMode: 'auto',
    },
    cwdRelative: '.',
    saveRoots: [
      {
        id: 'saves',
        label: 'sav',
        relativePath: 'sav',
        format: 'emuera',
        writableInShared: false,
      },
    ],
    contentRoots: [],
    warnings: [],
  };
}

function eraRequest(name: string, sourceRoot: string) {
  return {
    name,
    sourceRoot,
    adapterId: 'eratw',
    gameId: 'eratw',
    candidateId: 'eratw',
    isolation: 'overlay',
    includeSaves: false,
  };
}

export default function App() {
  const [instances, setInstances] = useState<InstanceDto[]>([]);
  const [statuses, setStatuses] = useState<Record<string, ProcessStatus>>({});
  const [tasks, setTasks] = useState<Record<string, TaskDto>>({});
  const [error, setError] = useState<LauncherError | null>(null);
  const [pending, setPending] = useState<{ dir: string; candidates: EraCandidate[] } | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [installTask, setInstallTask] = useState<TaskDto | null>(null);
  const [basePicker, setBasePicker] = useState<{
    instance: InstanceDto;
    bases: BaseVersion[];
  } | null>(null);
  const preparing = instances.some((item) => item.state === 'preparing');
  const installing = installTask !== null;

  const refresh = useCallback(async () => {
    try {
      const [list, running, taskList] = await Promise.all([
        invoke<InstanceDto[]>('launcher_instance_list'),
        invoke<ProcessStatus[]>('launcher_process_list'),
        invoke<TaskDto[]>('launcher_task_list'),
      ]);
      setInstances(list);
      setStatuses(Object.fromEntries(running.map((item) => [item.instanceId, item])));
      const active: Record<string, TaskDto> = {};
      for (const task of taskList) {
        if (
          task.instanceId &&
          (task.state === 'queued' || task.state === 'running') &&
          !active[task.instanceId]
        ) {
          active[task.instanceId] = task;
        }
      }
      setTasks(active);
      setInstallTask(
        taskList.find(
          (task) =>
            task.kind === 'install' &&
            (task.state === 'queued' || task.state === 'running'),
        ) ?? null,
      );
    } catch (err) {
      setError(errorOf(err));
    }
  }, []);

  useEffect(() => {
    void refresh();
    const unlisten = Promise.all([
      listen('baka:launcher-instance', () => void refresh()),
      listen('baka:launcher-process', () => void refresh()),
      listen<TaskEvent>('baka:launcher-task', (event) => {
        const task = event.payload.task;
        if (!task) return;
        if (task.kind === 'install') {
          setInstallTask(
            task.state === 'queued' || task.state === 'running' ? task : null,
          );
        }
        if (task.instanceId) {
          if (task.state === 'failed' && task.error) {
            setError(task.error);
          }
          setTasks((prev) => {
            const next = { ...prev };
            if (task.state === 'queued' || task.state === 'running') {
              next[task.instanceId as string] = task;
            } else {
              delete next[task.instanceId as string];
            }
            return next;
          });
        }
        if (task.state === 'failed' && task.error) {
          setError(task.error);
        }
        if (task.state !== 'running') void refresh();
      }),
    ]);
    const onFocus = () => void refresh();
    window.addEventListener('focus', onFocus);
    return () => {
      window.removeEventListener('focus', onFocus);
      void unlisten.then((items) => items.forEach((off) => off()));
    };
  }, [refresh]);

  const createInstance = async (dir: string, candidate: EraCandidate) => {
    setBusy('create');
    try {
      const profile = eraProfile(candidate.relativePath);
      const request = eraRequest(folderName(dir), dir);
      await invoke('launcher_instance_create', { request, profile });
      setPending(null);
      setError(null);
      await refresh();
    } catch (err) {
      setError(errorOf(err));
    } finally {
      setBusy(null);
    }
  };

  const addGame = async () => {
    setError(null);
    try {
      const dir = await invoke<string | null>('launcher_pick_source_root', {
        title: copy.dialog.pickFolderTitle,
      });
      if (!dir) return;
      const candidates = await invoke<EraCandidate[]>('baka_era_probe', { dir });
      if (candidates.length === 0) {
        setError({ code: 'noExecutable' });
        return;
      }
      if (candidates.length > 1) {
        setPending({ dir, candidates });
        return;
      }
      await createInstance(dir, candidates[0]);
    } catch (err) {
      setError(errorOf(err));
    }
  };

  const installOnline = async () => {
    setBusy('install');
    setError(null);
    try {
      const page = await invoke<CatalogPage>('launcher_catalog_touhou', {
        force: false,
      });
      const entry = page.entries.find(
        (item) =>
          item.fileName?.toLowerCase() === 'eratheworld.zip' &&
          item.downloadUrl &&
          item.sha1,
      );
      if (!entry) {
        setError({ code: 'noCatalogEntry' });
        return;
      }
      const task = await invoke<TaskDto>('launcher_catalog_install', {
        entryId: entry.id,
        request: eraRequest(entry.name, ''),
        profile: eraProfile('Emuera_LazyLoadingV3.0_x64.exe'),
      });
      setInstallTask(task);
    } catch (err) {
      setError(errorOf(err));
    } finally {
      setBusy(null);
    }
  };

  const start = async (id: string) => {
    setBusy(id);
    setError(null);
    try {
      await invoke<ProcessStatus>('launcher_start', { instanceId: id });
    } catch (err) {
      setError(errorOf(err));
    } finally {
      setBusy(null);
      await refresh();
    }
  };

  const stop = async (id: string) => {
    setBusy(id);
    try {
      await invoke('launcher_stop', { instanceId: id });
    } catch (err) {
      setError(errorOf(err));
    } finally {
      setBusy(null);
      await refresh();
    }
  };

  const remove = async (item: InstanceDto) => {
    if (!window.confirm(f(copy.confirm.remove, { name: item.name }))) return;
    try {
      await invoke('launcher_instance_remove', { instanceId: item.id });
      await refresh();
    } catch (err) {
      setError(errorOf(err));
    }
  };

  const openFolder = async (id: string) => {
    try {
      await invoke('launcher_instance_open_folder', { instanceId: id, which: 'game' });
    } catch (err) {
      setError(errorOf(err));
    }
  };

  const openBasePicker = async (item: InstanceDto) => {
    setBusy(item.id);
    setError(null);
    try {
      const bases = await invoke<BaseVersion[]>('launcher_base_list', {
        instanceId: item.id,
      });
      setBasePicker({ instance: item, bases });
    } catch (err) {
      setError(errorOf(err));
    } finally {
      setBusy(null);
    }
  };

  const switchBase = async (baseId: string) => {
    if (!basePicker) return;
    const id = basePicker.instance.id;
    setBusy(id);
    setError(null);
    try {
      await invoke('launcher_base_switch', { instanceId: id, baseId });
      setBasePicker(null);
      await refresh();
    } catch (err) {
      setError(errorOf(err));
    } finally {
      setBusy(null);
    }
  };

  const restoreLast = async (item: InstanceDto) => {
    if (!window.confirm(copy.confirm.restore)) return;
    setBusy(item.id);
    setError(null);
    try {
      const points = await invoke<RestorePoint[]>('launcher_restore_points', {
        instanceId: item.id,
      });
      if (points.length === 0) {
        setError({ code: 'noRestorePoint' });
        return;
      }
      await invoke('launcher_restore_last', { instanceId: item.id });
      await refresh();
    } catch (err) {
      setError(errorOf(err));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="app">
      <header className="bar">
        <div className="brand">{copy.app.title}</div>
        <button
          className="primary"
          onClick={() => void addGame()}
          disabled={busy === 'create' || busy === 'install' || preparing || installing}
        >
          {copy.actions.addGame}
        </button>
      </header>

      {error && (
        <div className="error" role="alert">
          <div className="error-line">
            <span>{errorText(error.code)}</span>
            <button className="ghost" onClick={() => setError(null)}>
              {copy.actions.close}
            </button>
          </div>
          {(error.detail || error.message) && (
            <details className="detail">
              <summary>{copy.misc.details}</summary>
              <pre>{error.detail ?? error.message}</pre>
            </details>
          )}
        </div>
      )}

      {installTask && taskText(installTask) && (
        <div className="install-banner">{taskText(installTask)}</div>
      )}

      <main className="list">
        {instances.length === 0 && (
          <div className="empty">
            <div>{copy.list.empty}</div>
            <button
              className="primary"
              onClick={() => void installOnline()}
              disabled={busy !== null || installing}
            >
              {copy.actions.installOnline}
            </button>
            <button className="ghost" onClick={() => void addGame()} disabled={installing}>
              {copy.actions.chooseFolder}
            </button>
          </div>
        )}

        {instances.map((item) => {
          const status = statuses[item.id];
          const state = status?.state ?? item.state;
          const running = state === 'running' || state === 'starting';
          const canStart = item.state === 'ready';
          const canRemove = item.state !== 'preparing';
          const task = taskText(tasks[item.id]);
          return (
            <article className="card" key={item.id}>
              <div className="card-head">
                <div>
                  <h2>{item.name}</h2>
                  <div className="path">{item.gameRoot}</div>
                </div>
                <span className={`state ${state}`}>{stateLabel(state)}</span>
              </div>

              <div className="meta">
                <span>{item.executable.relativePath}</span>
                <span>{f(copy.list.launchCount, { count: item.launchCount })}</span>
                {status?.pid ? <span>{f(copy.list.pid, { pid: status.pid })}</span> : null}
              </div>
              {task && <div className="task">{task}</div>}

              <div className="actions">
                {running ? (
                  <button onClick={() => void stop(item.id)} disabled={busy === item.id}>
                    {copy.actions.stop}
                  </button>
                ) : (
                  <button
                    className="primary"
                    onClick={() => void start(item.id)}
                    disabled={busy === item.id || !canStart}
                  >
                    {copy.actions.start}
                  </button>
                )}
                <button className="ghost" onClick={() => void openFolder(item.id)}>
                  {copy.actions.openFolder}
                </button>
                {item.isolation === 'overlay' && (
                  <button
                    className="ghost"
                    onClick={() => void openBasePicker(item)}
                    disabled={busy === item.id || running || !canStart}
                  >
                    {copy.actions.versions}
                  </button>
                )}
                {item.isolation !== 'shared' && (
                  <button
                    className="ghost"
                    onClick={() => void restoreLast(item)}
                    disabled={busy === item.id || running || !canStart}
                  >
                    {copy.actions.restore}
                  </button>
                )}
                <button className="ghost" onClick={() => void remove(item)} disabled={!canRemove}>
                  {copy.actions.remove}
                </button>
              </div>
            </article>
          );
        })}
      </main>

      {basePicker && (
        <div className="overlay">
          <div className="dialog">
            <h2>{copy.dialog.baseVersion}</h2>
            <div className="options">
              {basePicker.bases.map((base) => (
                <button
                  key={base.id}
                  className="option"
                  disabled={base.current || busy === basePicker.instance.id}
                  onClick={() => void switchBase(base.id)}
                >
                  <span>{base.version}</span>
                  <small>
                    <span>{base.createdAt.slice(0, 10)}</span>
                    {base.current && <span>{copy.dialog.currentVersion}</span>}
                    {base.usedBy > 1 && (
                      <span>{f(copy.dialog.usedBy, { count: base.usedBy })}</span>
                    )}
                  </small>
                </button>
              ))}
            </div>
            <button className="ghost" onClick={() => setBasePicker(null)}>
              {copy.actions.cancel}
            </button>
          </div>
        </div>
      )}

      {pending && (
        <div className="overlay">
          <div className="dialog">
            <h2>{copy.dialog.chooseExecutable}</h2>
            <div className="options">
              {pending.candidates.map((candidate) => (
                <button
                  key={candidate.id}
                  className="option"
                  onClick={() => void createInstance(pending.dir, candidate)}
                >
                  <span>{candidate.relativePath}</span>
                  {candidate.recommended && <small>{copy.candidates.recommended}</small>}
                </button>
              ))}
            </div>
            <button className="ghost" onClick={() => setPending(null)}>
              {copy.actions.cancel}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

