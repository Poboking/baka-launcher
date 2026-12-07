import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';

interface EraCandidate {
  id: string;
  label: string;
  relativePath: string;
  arch: string | null;
  notes: string;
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

function errorOf(err: unknown): LauncherError {
  if (typeof err === 'object' && err !== null) {
    return err as LauncherError;
  }
  return { message: String(err) };
}

function stateLabel(state: string): string {
  switch (state) {
    case 'running':
      return '运行中';
    case 'starting':
      return '启动中';
    case 'exited':
      return '已退出';
    case 'failed':
      return '启动失败';
    case 'idle':
      return '未启动';
    default:
      return state;
  }
}

function folderName(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? 'era';
}

export default function App() {
  const [instances, setInstances] = useState<InstanceDto[]>([]);
  const [statuses, setStatuses] = useState<Record<string, ProcessStatus>>({});
  const [error, setError] = useState<LauncherError | null>(null);
  const [pending, setPending] = useState<{ dir: string; candidates: EraCandidate[] } | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      const [list, running] = await Promise.all([
        invoke<InstanceDto[]>('launcher_instance_list'),
        invoke<ProcessStatus[]>('launcher_process_list'),
      ]);
      setInstances(list);
      setStatuses(Object.fromEntries(running.map((item) => [item.instanceId, item])));
    } catch (err) {
      setError(errorOf(err));
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), 1500);
    return () => window.clearInterval(timer);
  }, [refresh]);

  const createInstance = async (dir: string, candidate: EraCandidate) => {
    setBusy('create');
    try {
      const profile = {
        candidateId: candidate.id,
        executable: {
          relativePath: candidate.relativePath,
          args: [],
          env: {},
          windowMode: 'auto',
        },
        cwdRelative: '.',
        saveRoots: [],
        contentRoots: [],
        warnings: [],
      };
      const request = {
        name: folderName(dir),
        sourceRoot: dir,
        adapterId: 'eratw',
        gameId: 'eratw',
        candidateId: candidate.id,
        isolation: 'shared',
        includeSaves: false,
      };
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
      const dir = await invoke<string | null>('launcher_pick_source_root', { title: '选择游戏目录' });
      if (!dir) return;
      const candidates = await invoke<EraCandidate[]>('baka_era_probe', { dir });
      if (candidates.length === 0) {
        setError({ message: '目录根层未发现 Emuera*.exe' });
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

  const start = async (id: string) => {
    setBusy(id);
    setError(null);
    const run = () => invoke<ProcessStatus>('launcher_start', { instanceId: id });
    try {
      await run();
    } catch (err) {
      if (errorOf(err).code === 'LAUNCHER_TRUST_REQUIRED') {
        try {
          await invoke('launcher_trust_executable', { instanceId: id });
          await run();
        } catch (inner) {
          setError(errorOf(inner));
        }
      } else {
        setError(errorOf(err));
      }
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
    if (!window.confirm(`删除实例「${item.name}」？共享模式不会删除源目录。`)) return;
    try {
      await invoke('launcher_instance_remove', { instanceId: item.id });
      await refresh();
    } catch (err) {
      setError(errorOf(err));
    }
  };

  const openFolder = async (id: string) => {
    try {
      await invoke('launcher_instance_open_folder', { instanceId: id });
    } catch (err) {
      setError(errorOf(err));
    }
  };

  return (
    <div className="app">
      <header className="bar">
        <div className="brand">Baka Launcher</div>
        <button className="primary" onClick={() => void addGame()} disabled={busy === 'create'}>
          添加游戏
        </button>
      </header>

      {error && (
        <div className="error" role="alert">
          <div>{error.message ?? '操作失败'}</div>
          {error.detail && <pre>{error.detail}</pre>}
          <button className="ghost" onClick={() => setError(null)}>
            关闭
          </button>
        </div>
      )}

      <main className="list">
        {instances.length === 0 && (
          <div className="empty">
            <div>未添加游戏</div>
            <button className="primary" onClick={() => void addGame()}>
              选择目录
            </button>
          </div>
        )}

        {instances.map((item) => {
          const status = statuses[item.id];
          const state = status?.state ?? item.state;
          const running = state === 'running' || state === 'starting';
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
                <span>启动 {item.launchCount} 次</span>
                {status?.pid ? <span>PID {status.pid}</span> : null}
              </div>

              <div className="actions">
                {running ? (
                  <button onClick={() => void stop(item.id)} disabled={busy === item.id}>
                    停止
                  </button>
                ) : (
                  <button className="primary" onClick={() => void start(item.id)} disabled={busy === item.id}>
                    启动
                  </button>
                )}
                <button className="ghost" onClick={() => void openFolder(item.id)}>
                  目录
                </button>
                <button className="ghost" onClick={() => void remove(item)}>
                  移除
                </button>
              </div>
            </article>
          );
        })}
      </main>

      {pending && (
        <div className="overlay">
          <div className="dialog">
            <h2>选择可执行文件</h2>
            <div className="options">
              {pending.candidates.map((candidate) => (
                <button
                  key={candidate.id}
                  className="option"
                  onClick={() => void createInstance(pending.dir, candidate)}
                >
                  <span>{candidate.label}</span>
                  <small>{candidate.relativePath}</small>
                </button>
              ))}
            </div>
            <button className="ghost" onClick={() => setPending(null)}>
              取消
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
