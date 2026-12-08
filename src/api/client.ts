/** 命令面客户端：一处声明参数名，组件里不再手写 `invoke` 字符串。 */
import { invoke } from '@tauri-apps/api/core';
import type {
  BaseVersion,
  CatalogPage,
  ContentPlan,
  CreateInstanceRequest,
  Diagnosis,
  EraCandidate,
  FileRef,
  GameDefinition,
  Inspection,
  InstalledContent,
  InstanceDto,
  LaunchProfile,
  LogPage,
  LogSession,
  ProcessStatus,
  RestorePoint,
  SaveBackup,
  SaveImportPlan,
  SaveListing,
  TaskDto,
  VerifyResult,
} from './types';

const call = invoke;

/* --------------------------------- 库 --------------------------------- */

export const library = {
  list: () => call<InstanceDto[]>('launcher_instance_list'),
  get: (instanceId: string) => call<Inspection>('launcher_instance_get', { instanceId }),
  create: (request: CreateInstanceRequest, profile: LaunchProfile) =>
    call<{ instance: InstanceDto; task: TaskDto | null }>('launcher_instance_create', {
      request,
      profile,
    }),
  update: (instanceId: string, patch: Record<string, unknown>) =>
    call<InstanceDto>('launcher_instance_update', { instanceId, patch }),
  remove: (instanceId: string, deleteFiles: boolean, keepBackups = false) =>
    call<void>('launcher_instance_remove', { instanceId, deleteFiles, keepBackups }),
  duplicate: (instanceId: string, name?: string) =>
    call<{ instance: InstanceDto; task: TaskDto | null }>('launcher_instance_duplicate', {
      instanceId,
      name,
    }),
  openFolder: (instanceId: string, which: 'instance' | 'game' | 'logs' | 'backups') =>
    call<void>('launcher_instance_open_folder', { instanceId, which }),
  verify: (instanceId: string, deep = false) =>
    call<VerifyResult>(
      deep ? 'launcher_instance_verify_deep' : 'launcher_instance_verify',
      { instanceId },
    ),
  bases: (instanceId: string) => call<BaseVersion[]>('launcher_base_list', { instanceId }),
  switchBase: (instanceId: string, baseId: string) =>
    call<TaskDto>('launcher_base_switch', { instanceId, baseId }),
  restorePoints: (instanceId: string) =>
    call<RestorePoint[]>('launcher_restore_points', { instanceId }),
  restoreLast: (instanceId: string) => call<InstanceDto>('launcher_restore_last', { instanceId }),
};

/* -------------------------------- 进程 -------------------------------- */

export const process = {
  list: () => call<ProcessStatus[]>('launcher_process_list'),
  status: (instanceId: string) => call<ProcessStatus>('launcher_process_status', { instanceId }),
  start: (instanceId: string) => call<ProcessStatus>('launcher_start', { instanceId }),
  stop: (instanceId: string) => call<ProcessStatus>('launcher_stop', { instanceId }),
};

/* --------------------------------- 任务 --------------------------------- */

export const tasks = {
  list: () => call<TaskDto[]>('launcher_task_list'),
  cancel: (taskId: string) => call<void>('launcher_task_cancel', { taskId }),
};

/* -------------------------------- 内容包 -------------------------------- */

export const content = {
  list: (instanceId: string) =>
    call<InstalledContent[]>('launcher_content_list', { instanceId }),
  plan: (instanceId: string, archivePath: string) =>
    call<ContentPlan>('launcher_content_plan', { instanceId, archivePath }),
  apply: (planId: string, resolutions?: { rootId: string; path: string; action: string }[]) =>
    call<TaskDto>('launcher_content_apply', { planId, resolutions }),
  uninstall: (instanceId: string, packId: string, files?: FileRef[]) =>
    call<TaskDto>('launcher_content_uninstall', { instanceId, packId, files }),
  setEnabled: (instanceId: string, packId: string, enabled: boolean) =>
    call<TaskDto>('launcher_content_set_enabled', { instanceId, packId, enabled }),
  setOrder: (instanceId: string, packIds: string[]) =>
    call<void>('launcher_content_set_order', { instanceId, packIds }),
  diagnose: (instanceId: string) => call<Diagnosis>('launcher_content_diagnose', { instanceId }),
};

/* --------------------------------- 存档 --------------------------------- */

export const saves = {
  list: (instanceId: string) => call<SaveListing>('launcher_save_list', { instanceId }),
  backups: (instanceId: string) => call<SaveBackup[]>('launcher_save_backups', { instanceId }),
  backup: (instanceId: string, label?: string) =>
    call<TaskDto>('launcher_save_backup', { instanceId, req: { label, reason: 'manual' } }),
  restore: (instanceId: string, backupId: string) =>
    call<TaskDto>('launcher_save_restore', {
      instanceId,
      backupId,
      opts: { backupCurrent: true },
    }),
  deleteBackup: (instanceId: string, backupId: string) =>
    call<void>('launcher_save_delete_backup', { instanceId, backupId }),
  planImport: (instanceId: string, archivePath: string) =>
    call<SaveImportPlan>('launcher_save_import', { instanceId, archivePath }),
  applyImport: (planId: string) => call<TaskDto>('launcher_save_apply_import', { planId }),
  export: (instanceId: string) =>
    call<string | null>('launcher_save_export', { instanceId, req: {} }),
};

/* --------------------------------- 日志 --------------------------------- */

export const logs = {
  sessions: (instanceId: string) =>
    call<LogSession[]>('launcher_log_sessions', { instanceId }),
  tail: (instanceId: string, sessionId?: string, maxBytes = 256 * 1024) =>
    call<LogPage>('launcher_log_tail', {
      instanceId,
      query: { sessionId, maxBytes },
    }),
  read: (sessionId: string, maxBytes = 256 * 1024) =>
    call<LogPage>('launcher_log_read', { sessionId, query: { maxBytes } }),
  export: (instanceId: string, sessionId?: string) =>
    call<string | null>('launcher_log_export', {
      instanceId,
      sessionId,
      includeDiagnostics: false,
    }),
};

/* --------------------------------- 目录 --------------------------------- */

export const pick = {
  sourceRoot: (title: string) =>
    call<string | null>('launcher_pick_source_root', { title }),
  archive: (title: string) => call<string | null>('launcher_pick_archive', { title }),
  writeRoot: (instanceId: string, rootId: string) =>
    call<string | null>('launcher_pick_write_root', { instanceId, rootId }),
};

export const games = {
  probe: (dir: string) => call<EraCandidate[]>('launcher_game_probe', { dir }),
  define: (gameId: string) => call<GameDefinition>('launcher_game_define', { gameId }),
};

export const catalog = {
  touhou: (force = false) => call<CatalogPage>('launcher_catalog_touhou', { force }),
  install: (entryId: string, request: CreateInstanceRequest, profile: LaunchProfile) =>
    call<TaskDto>('launcher_catalog_install', { entryId, request, profile }),
};
