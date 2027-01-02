import {
  memo,
  startTransition,
  useCallback,
  useDeferredValue,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from 'react';
import { koujou as koujouApi, sources as sourcesApi, tasks as taskApi } from '../../api/client';
import type {
  KoujouFeedbackCategory,
  KoujouFeedbackLoadDto,
  KoujouFeedbackLocalReview,
  KoujouFeedbackTargetState,
  KoujouFeedbackTagDef,
  KoujouLink,
  KoujouResource,
  TaskDto,
} from '../../api/types';
import Modal from '../../components/Modal';
import ManualInstallNotice from '../../components/ManualInstallNotice';
import { copy as appCopy, errorDetail, errorHeadline, f, taskLine } from '../../copy';
import { libraryCopy } from '../../copy/library';
import { koujouManualState } from '../../lib/koujouManual';
import { IconChevron } from '../../components/icons';
import { formatBytes } from '../../lib/format';
import { isHelperError, openHelperGate } from '../../lib/helperGate';
import { openExternal } from '../../lib/openExternal';
import { refreshTasks, reportFrom, useTasks } from '../../store/launcher';
import { copyText, formatTime, linkDead, linkSupport, providerClass } from './resourceHelpers';
import { DeadPill } from './DeadPill';
import ManualDownloadDialog from './ManualDownloadDialog';
import { manualLinksFromResource } from './manualDownload';

const BATCH_SIZE = 8;
const MAX_FEEDBACK_TAGS = 16;
const CARD_VISIBLE_TAGS = 4;
const DETAIL_VISIBLE_TAGS = 12;
const KOUJOU_EVENT = 'baka:koujou';
const FEEDBACK_EVENT = 'baka:koujou-feedback';
const FEEDBACK_MAX_CODE_POINTS = 300;
const FEEDBACK_MAX_BYTES = 1800;
const SUSPECT_MIN_SAMPLE = 3;
const SUSPECT_DEAD_RATIO = 0.7;
type FilterKey = 'all' | 'kojo' | 'patch';
type SortKey = 'default' | 'name' | 'links' | 'updated';
type LayoutKey = 'list' | 'grid';

/** 所有可自动下载的链接序号（按列表顺序；失效与不支持跳过）。
 * 多条链接是同一资源的替代来源：安装时整组交给后端按序回退，单条被网盘拦截还能自动换下一条。 */
function autoIndices(resource: KoujouResource): number[] {
  const indices: number[] = [];
  resource.links.forEach((link, index) => {
    if (!linkDead(link) && linkSupport(link) !== 'unsupported') indices.push(index);
  });
  return indices;
}

/** 资源第一条可自动下载的链接序号；全部不可用时返回 null。 */
function firstAutoIndex(resource: KoujouResource): number | null {
  return autoIndices(resource)[0] ?? null;
}

/** 资源全部链接都已确认失效；只在全部失效时在卡片/详情头标一次。 */
function allLinksDead(resource: KoujouResource): boolean {
  return resource.links.length > 0 && resource.links.every(linkDead);
}

function deadReasonOf(resource: KoujouResource): string | null {
  return resource.links.find((link) => link.deadReason)?.deadReason ?? null;
}

/** 从任务表挑某资源最新的口上安装任务：进行中优先，否则取最新创建。 */
function pickKoujouTask(tasks: TaskDto[], instanceId: string, resourceId: string): TaskDto | null {
  const matched = tasks.filter(
    (task) =>
      task.kind === 'koujou-install' &&
      task.instanceId === instanceId &&
      task.koujouIntent?.resourceId === resourceId,
  );
  if (matched.length === 0) return null;
  const active = matched.find((task) => task.state === 'queued' || task.state === 'running');
  if (active) return active;
  return matched.reduce((latest, task) =>
    String(task.createdAt) > String(latest.createdAt) ? task : latest,
  );
}

function ListViewIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path d="M5.5 4h8M5.5 8h8M5.5 12h8" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
      <circle cx="2.4" cy="4" r="1.1" fill="currentColor" />
      <circle cx="2.4" cy="8" r="1.1" fill="currentColor" />
      <circle cx="2.4" cy="12" r="1.1" fill="currentColor" />
    </svg>
  );
}

function GridViewIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <rect x="2" y="2" width="5" height="5" rx="1" stroke="currentColor" strokeWidth="1.5" />
      <rect x="9" y="2" width="5" height="5" rx="1" stroke="currentColor" strokeWidth="1.5" />
      <rect x="2" y="9" width="5" height="5" rx="1" stroke="currentColor" strokeWidth="1.5" />
      <rect x="9" y="9" width="5" height="5" rx="1" stroke="currentColor" strokeWidth="1.5" />
    </svg>
  );
}

function categoryLabel(category: string): string {
  const copy = libraryCopy.koujou;
  return category === 'patch' ? copy.categoryPatch : copy.categoryKojo;
}

/** 新目录以 summary 为准；旧缓存/旧种子的 note 仍作兼容兜底。 */
function resourceSummary(item: KoujouResource): string {
  const legacy = item as KoujouResource & { note?: string };
  const summary = (item.summary || '').trim();
  return summary || (legacy.note || '').trim();
}

function gameTypeLabel(value: string | undefined): string {
  const copy = libraryCopy.koujou;
  if (value === 'eratw-snake') return copy.gameTypeSnake;
  if (value === 'eratw-original') return copy.gameTypeOriginal;
  if (value === 'both') return copy.gameTypeBoth;
  return value ?? '';
}

function resourceCharacters(item: KoujouResource): string[] {
  if (item.characters && item.characters.length > 0) return item.characters;
  return item.character && item.character !== '综合' ? [item.character] : [];
}

/** 卡片/详情头部的角色摘要：角色过多时只展示前三个并给出总数，完整名单放 title。 */
function characterMeta(item: KoujouResource): { text: string; full: string } | null {
  const copy = libraryCopy.koujou;
  const characters = resourceCharacters(item);
  if (characters.length > 3) {
    return {
      text: f(copy.metaCharactersMore, {
        names: characters.slice(0, 3).join('、'),
        count: characters.length,
      }),
      full: characters.join('、'),
    };
  }
  if (characters.length > 0) {
    const full = characters.join('、');
    return { text: f(copy.detailMeta, { character: full }), full };
  }
  const raw = (item.character || '').trim();
  return raw ? { text: f(copy.detailMeta, { character: raw }), full: raw } : null;
}

function buildLinkTargetKey(resourceId: string, linkId: string): string {
  return `link:${resourceId}:${linkId}`;
}

function buildTagLabelMap(schema: KoujouFeedbackLoadDto['schema']): Map<string, string> {
  const map = new Map<string, string>();
  schema?.categories.forEach((category) => {
    category.tags.forEach((tag) => {
      // 退役标签不进 label 表：快照里残留的计数/已选 id 一律按未知标签丢弃，不展示裸 id。
      if (!tag.retired) map.set(tag.id, tag.label);
    });
  });
  return map;
}

/** 客户端评价幂等 id：优先原生 UUID（安全上下文可用），不可用时退回旧格式。 */
function createClientReviewId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    try {
      return crypto.randomUUID();
    } catch {
    }
  }
  return `local-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

/** 资源目标类目：优先用词表 targets 的 prefix 映射，缺省退回资源 category；UI 不硬编码分类规则。 */
function categoryForResource(
  schema: KoujouFeedbackLoadDto['schema'],
  resource: KoujouResource,
): KoujouFeedbackCategory | undefined {
  if (!schema) return undefined;
  const def = schema.targets.find((target) => resource.id.startsWith(target.prefix));
  const categoryId = def?.category ?? resource.category;
  return schema.categories.find((category) => category.id === categoryId);
}

function categoryForLink(schema: KoujouFeedbackLoadDto['schema']): KoujouFeedbackCategory | undefined {
  if (!schema) return undefined;
  const def = schema.targets.find((target) => target.prefix === 'link:');
  return schema.categories.find((category) => category.id === (def?.category ?? 'link'));
}

/** 疑似失效：样本 ≥3 且“已失效”占比 ≥70%；只提示，不隐藏链接、不阻断打开。 */
function isSuspectDead(target: KoujouFeedbackTargetState | undefined): boolean {
  if (!target) return false;
  const valid = target.tags.find((tag) => tag.id === 'valid')?.n ?? 0;
  const dead = target.tags.find((tag) => tag.id === 'dead')?.n ?? 0;
  const total = valid + dead;
  return total >= SUSPECT_MIN_SAMPLE && dead / total >= SUSPECT_DEAD_RATIO;
}

function codePointLength(body: string): number {
  return Array.from(body).length;
}

function utf8ByteLength(body: string): number {
  return new TextEncoder().encode(body).length;
}

/** 评价提交前校验：trim 后判空，码位/字节双上限、拒绝链接、HTML 标签与控制字符；返回极简提示。 */
function reviewValidationError(body: string): string | null {
  const copy = libraryCopy.koujou.feedback;
  const trimmed = body.trim();
  if (!trimmed) return copy.invalidEmpty;
  if (codePointLength(trimmed) > FEEDBACK_MAX_CODE_POINTS) return copy.invalidLength;
  if (utf8ByteLength(trimmed) > FEEDBACK_MAX_BYTES) return copy.invalidBytes;
  if (/https?:\/\//i.test(trimmed)) return copy.invalidUrl;
  // `<` 后紧跟字母或 `/` 即视为标签开头（含未闭合的 `<script`），不要求闭合 `>`。
  if (/<\/?[a-z]/i.test(trimmed)) return copy.invalidHtml;
  // 拒绝 C0 控制字符（保留 \t \n \r）与 DEL、C1 控制字符 U+0080–U+009F。
  if (/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F]/.test(trimmed)) return copy.invalidControl;
  return null;
}

function upsertFeedbackTarget(
  dto: KoujouFeedbackLoadDto,
  target: KoujouFeedbackTargetState,
): KoujouFeedbackLoadDto {
  const exists = dto.targets.some((item) => item.targetKey === target.targetKey);
  return {
    ...dto,
    targets: exists
      ? dto.targets.map((item) => (item.targetKey === target.targetKey ? target : item))
      : [...dto.targets, target],
  };
}

function replaceLocalReview(
  dto: KoujouFeedbackLoadDto,
  targetKey: string,
  tempId: string,
  saved: KoujouFeedbackLocalReview,
): KoujouFeedbackLoadDto {
  return {
    ...dto,
    targets: dto.targets.map((target) => {
      if (target.targetKey !== targetKey) return target;
      const others = target.localReviews.filter(
        (review) => review.id !== tempId && review.id !== saved.id,
      );
      return { ...target, localReviews: [...others, saved] };
    }),
  };
}

function replaceLocalReviewById(
  dto: KoujouFeedbackLoadDto,
  saved: KoujouFeedbackLocalReview,
): KoujouFeedbackLoadDto {
  return {
    ...dto,
    targets: dto.targets.map((target) => ({
      ...target,
      localReviews: target.localReviews.map((review) => (review.id === saved.id ? saved : review)),
    })),
  };
}

/** 写操作失败时把指定本机评价回滚到请求前快照（编辑/删除）。 */
function restoreLocalReview(
  dto: KoujouFeedbackLoadDto,
  reviewId: string,
  patch: Partial<KoujouFeedbackLocalReview>,
): KoujouFeedbackLoadDto {
  return {
    ...dto,
    targets: dto.targets.map((target) => ({
      ...target,
      localReviews: target.localReviews.map((review) =>
        review.id === reviewId ? { ...review, ...patch } : review,
      ),
    })),
  };
}

function findLocalReview(
  dto: KoujouFeedbackLoadDto | null,
  reviewId: string,
): KoujouFeedbackLocalReview | undefined {
  return dto?.targets.flatMap((target) => target.localReviews).find((review) => review.id === reviewId);
}

interface CardTopTag {
  id: string;
  label: string;
  n: number;
}

const EMPTY_TOP_TAGS: CardTopTag[] = [];

function AuthorTag({ item }: { item: KoujouResource }) {
  const copy = libraryCopy.koujou;
  return (
    <span
      className="lib-author"
      data-tip={f(copy.authorTitle, { platform: item.platform, author: item.author })}
    >
      <span className="lib-author-avatar" aria-hidden="true">
        {Array.from(item.author)[0] ?? '?'}
      </span>
      <span className="lib-author-platform">{item.platform}</span>
      <span className="lib-author-sep">·</span>
      <span className="lib-author-name">{item.author}</span>
    </span>
  );
}

function ProviderPill({ provider, kind }: { provider: string; kind?: string }) {
  return (
    <span className={`lib-provider ${providerClass(provider, kind)}`} data-tip={provider}>
      {provider}
    </span>
  );
}

const ResourceCard = memo(function ResourceCard({
  item,
  topTags,
  canTag,
  task,
  onOpen,
  onOpenSource,
  onOpenTags,
  onInstall,
  onCancelTask,
  onRetryTask,
  onOpenManual,
}: {
  item: KoujouResource;
  topTags: CardTopTag[];
  canTag: boolean;
  task: TaskDto | null;
  onOpen: (item: KoujouResource) => void;
  onOpenSource: (item: KoujouResource) => void;
  onOpenTags: (item: KoujouResource) => void;
  onInstall: (item: KoujouResource) => void;
  onCancelTask: (taskId: string) => void;
  onRetryTask: (taskId: string) => void;
  onOpenManual: (item: KoujouResource) => void;
}) {
  const copy = libraryCopy.koujou;
  const stop = (event: { stopPropagation: () => void }) => event.stopPropagation();
  const extraLinks = Math.max(0, item.links.length - 2);
  const autoIndex = firstAutoIndex(item);
  const allDead = allLinksDead(item);
  const active = task !== null && (task.state === 'queued' || task.state === 'running');
  const summary = resourceSummary(item);
  const gameType = gameTypeLabel(item.gameType);
  const character = characterMeta(item);
  return (
    <article className="lib-res-card is-clickable" onClick={() => onOpen(item)}>
      <div className="lib-res-main">
        <div className="lib-res-head">
          <button
            type="button"
            className="lib-addon-name lib-res-title"
            aria-label={f(copy.viewDetail, { name: item.name })}
            onClick={(event) => {
              stop(event);
              onOpen(item);
            }}
          >
            {item.name}
          </button>
          <span className={`lib-flag${item.category === 'patch' ? ' is-down' : ''}`}>
            {categoryLabel(item.category)}
          </span>
          {allDead && <DeadPill reason={deadReasonOf(item)} />}
          {item.status && <span className="lib-flag is-meta">{item.status}</span>}
          <AuthorTag item={item} />
        </div>
        <p className="lib-res-intro">{summary || copy.introEmpty}</p>
        <div className="lib-res-tags">
          {item.version && <span className="lib-chip">{f(copy.metaVersion, { version: item.version })}</span>}
          {gameType && <span className="lib-chip">{f(copy.metaGameType, { type: gameType })}</span>}
          {item.gameVersion && (
            <span className="lib-chip">{f(copy.metaGameVersion, { version: item.gameVersion })}</span>
          )}
          {!item.version && !gameType && !item.gameVersion && character && (
            <span className="lib-chip is-character" title={character.full}>
              {character.text}
            </span>
          )}
          {item.updatedAt && (
            <span className="lib-chip">{f(copy.metaUpdated, { date: formatTime(item.updatedAt) })}</span>
          )}
          {item.tags.slice(0, 3).map((tag) => (
            <span key={tag} className="lib-chip is-tag">
              {tag}
            </span>
          ))}
          {item.tags.length > 3 && (
            <span
              className="lib-chip"
              data-tip={item.tags.slice(3).join('、')}
            >
              +{item.tags.length - 3}
            </span>
          )}
          {item.links.slice(0, 2).map((link, index) => (
            <ProviderPill
              key={`${link.provider}-${index}-${link.url}`}
              provider={link.provider}
              kind={link.kind}
            />
          ))}
          {extraLinks > 0 && (
            <span className="lib-chip">{f(copy.moreLinks, { count: extraLinks })}</span>
          )}
        </div>
        {topTags.length > 0 && (
          <div className="lib-res-feedback" title={topTags.map((tag) => `${tag.label} ${tag.n}`).join('、')}>
            <div className="lib-res-feedback-chips">
              {topTags.slice(0, CARD_VISIBLE_TAGS).map((tag) => (
                <span key={tag.id} className="lib-feedback-chip">
                  <span className="lib-feedback-chip-label">{tag.label}</span>
                  <b>{tag.n}</b>
                </span>
              ))}
            </div>
            {topTags.length > CARD_VISIBLE_TAGS && (
              <span
                className="lib-feedback-chip lib-feedback-more"
                data-tip={topTags.map((tag) => `${tag.label} ${tag.n}`).join('、')}
              >
                +{topTags.length - CARD_VISIBLE_TAGS}
              </span>
            )}
          </div>
        )}
      </div>
      <div className="lib-res-side">
        <div className="lib-res-meta">
          <span>{f(copy.linksCount, { count: item.links.length })}</span>
        </div>
        <button
          className="button compact primary lib-res-install"
          type="button"
          data-testid="koujou-card-install"
          disabled={active || autoIndex === null}
          onClick={(event) => {
            stop(event);
            onInstall(item);
          }}
        >
          {active
            ? copy.installing
            : autoIndex === null
              ? allDead
                ? appCopy.install.dead.blocked
                : copy.noAutoLink
              : copy.downloadInstall}
        </button>
        {task && (
          <div onClick={(event) => event.stopPropagation()}>
            <KoujouTaskStatus
              task={task}
              compact
              onCancel={() => onCancelTask(task.id)}
              onRetry={() => onRetryTask(task.id)}
              onOpenManual={() => onOpenManual(item)}
            />
          </div>
        )}
        <div className="lib-res-act">
          {canTag && (
            <button
              className="button compact ghost"
              type="button"
              onClick={(event) => {
                stop(event);
                onOpenTags(item);
              }}
            >
              {copy.tagAction}
            </button>
          )}
          <button
            className="button compact ghost"
            type="button"
            disabled={!item.sourceUrl}
            data-tip={copy.openSource}
            onClick={(event) => {
              stop(event);
              onOpenSource(item);
            }}
          >
            {copy.detailSource}
          </button>
        </div>
      </div>
    </article>
  );
});

interface TagPickerDialogProps {
  itemName: string;
  targetKey: string;
  category: KoujouFeedbackCategory | undefined;
  target: KoujouFeedbackTargetState | undefined;
  enabled: boolean;
  onClose: () => void;
  onSave: (targetKey: string, tagIds: string[]) => Promise<void>;
  onAddCustomTag: (label: string) => Promise<KoujouFeedbackLoadDto['schema']>;
  onDeleteCustomTag: (tagId: string) => Promise<KoujouFeedbackLoadDto['schema']>;
}

/**
 * 打标签独立弹窗：详情页只读，这里才是写入面。
 * 选择先在本地暂存，点「保存」一次提交——误触不会立刻计票，取消即无副作用。
 */
function TagPickerDialog({
  itemName,
  targetKey,
  category,
  target,
  enabled,
  onClose,
  onSave,
  onAddCustomTag,
  onDeleteCustomTag,
}: TagPickerDialogProps) {
  const copy = libraryCopy.koujou;
  const feedbackCopy = copy.feedback;
  const [selected, setSelected] = useState<string[]>(() => {
    const visible = new Set((category?.tags ?? []).filter((tag) => !tag.retired).map((tag) => tag.id));
    return (target?.selectedTagIds ?? []).filter((id) => visible.has(id)).slice(0, MAX_FEEDBACK_TAGS);
  });
  const initial = useRef(selected);
  const [saving, setSaving] = useState(false);
  const [customInput, setCustomInput] = useState('');
  const [addingCustom, setAddingCustom] = useState(false);
  const [deletingCustomId, setDeletingCustomId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const busy = saving || addingCustom || deletingCustomId !== null;

  const groups = useMemo(() => {
    const visible = (category?.tags ?? []).filter((tag) => !tag.retired);
    const result: { name: string; single: boolean; tags: KoujouFeedbackTagDef[] }[] = [];
    visible.forEach((tag) => {
      let group = result.find((item) => item.name === tag.group);
      if (!group) {
        group = { name: tag.group, single: false, tags: [] };
        result.push(group);
      }
      if (tag.mode === 'single') group.single = true;
      group.tags.push(tag);
    });
    return result;
  }, [category]);

  const countMap = useMemo(() => {
    const map = new Map<string, number>();
    target?.tags.forEach((tag) => map.set(tag.id, tag.n));
    return map;
  }, [target]);

  const dirty = useMemo(() => {
    const a = [...selected].sort().join('\u0000');
    const b = [...initial.current].sort().join('\u0000');
    return a !== b;
  }, [selected]);

  const toggle = (tag: KoujouFeedbackTagDef, group: { single: boolean; tags: KoujouFeedbackTagDef[] }) => {
    if (busy || !enabled) return;
    setError(null);
    setSelected((prev) => {
      if (prev.includes(tag.id)) return prev.filter((id) => id !== tag.id);
      let next: string[];
      if (tag.mode === 'single' || group.single) {
        const groupIds = new Set(group.tags.filter((item) => item.mode === 'single').map((item) => item.id));
        next = [...prev.filter((id) => !groupIds.has(id)), tag.id];
      } else {
        next = [...prev, tag.id];
      }
      if (next.length > MAX_FEEDBACK_TAGS) return prev;
      return next;
    });
  };

  const submitCustomTag = async () => {
    const label = customInput.trim();
    if (!label || addingCustom || saving || !enabled || !category) return;
    setAddingCustom(true);
    setError(null);
    try {
      const known = new Set(category.tags.map((tag) => tag.id));
      const schema = await onAddCustomTag(label);
      const nextCategory = schema?.categories.find((item) => item.id === category.id);
      const added = nextCategory?.tags.find((tag) => !known.has(tag.id) && !tag.retired);
      if (added) {
        setSelected((prev) =>
          prev.includes(added.id) || prev.length >= MAX_FEEDBACK_TAGS ? prev : [...prev, added.id],
        );
      }
      setCustomInput('');
    } catch {
      setError(feedbackCopy.customTagFailed);
    } finally {
      setAddingCustom(false);
    }
  };

  const deleteCustomTag = async (tag: KoujouFeedbackTagDef) => {
    if (deletingCustomId || saving || addingCustom || !enabled) return;
    setDeletingCustomId(tag.id);
    setError(null);
    try {
      await onDeleteCustomTag(tag.id);
      setSelected((prev) => prev.filter((id) => id !== tag.id));
    } catch {
      setError(feedbackCopy.customTagDeleteFailed);
    } finally {
      setDeletingCustomId(null);
    }
  };

  const save = async () => {
    if (saving || !enabled || !dirty) return;
    setSaving(true);
    setError(null);
    try {
      await onSave(targetKey, selected);
      onClose();
    } catch {
      setError(feedbackCopy.saveFailed);
      setSaving(false);
    }
  };

  return (
    <Modal
      className="lib-tag-dialog"
      label={feedbackCopy.tagDialogTitle}
      onClose={busy ? undefined : onClose}
    >
      <div className="install-head">
        <h2>{feedbackCopy.tagDialogTitle}</h2>
        <button className="button ghost tiny" type="button" onClick={onClose} disabled={busy}>
          {copy.close}
        </button>
      </div>
      <p className="lib-dialog-subject" data-tip={itemName}>{itemName}</p>
      {!category ? (
        <p className="lib-feedback-note">{feedbackCopy.unavailable}</p>
      ) : (
        <>
          <p className="lib-feedback-note">{feedbackCopy.tagDialogNote}</p>
          {!enabled && <p className="lib-feedback-note">{feedbackCopy.disabledNote}</p>}
          <div className="lib-tag-custom">
            <input
              className="lib-tag-custom-input"
              value={customInput}
              maxLength={12}
              placeholder={feedbackCopy.customTagPlaceholder}
              aria-label={feedbackCopy.customTagPlaceholder}
              disabled={!enabled || busy}
              onChange={(event) => setCustomInput(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter' && !event.nativeEvent.isComposing) {
                  event.preventDefault();
                  void submitCustomTag();
                }
              }}
            />
            <button
              type="button"
              className="button ghost tiny"
              disabled={!enabled || busy || !customInput.trim()}
              onClick={() => void submitCustomTag()}
            >
              {addingCustom ? feedbackCopy.customTagAdding : feedbackCopy.customTagAdd}
            </button>
          </div>
          <div className="lib-tag-groups">
            {groups.map((group) => {
              // 词表的 group 是机器分组键（如 tone / stability），只有可读的分组名才展示，
              // 避免把内部英文键直接摊给玩家；单选组至少标出「单选」。
              const readable = /[^\x00-\x7F]/.test(group.name) ? group.name : '';
              const legend = readable || (group.single ? feedbackCopy.groupSingle : '');
              return (
                <fieldset
                  key={group.name}
                  className="lib-tag-group"
                  disabled={!enabled || busy}
                  aria-label={legend || undefined}
                >
                  {legend && (
                    <legend className="lib-feedback-group-label">
                      {legend}
                      {readable && (
                        <span className="lib-tag-mode">
                          {group.single ? feedbackCopy.groupSingle : feedbackCopy.groupMulti}
                        </span>
                      )}
                    </legend>
                  )}
                  <div
                    className="lib-feedback-tags"
                    role={group.single ? 'radiogroup' : 'group'}
                    aria-label={legend || undefined}
                  >
                    {group.tags.map((tag) => {
                      const active = selected.includes(tag.id);
                      const count = countMap.get(tag.id) ?? 0;
                      const custom = tag.id.startsWith('custom:');
                      const disabled =
                        !enabled ||
                        busy ||
                        (!active &&
                          selected.length >= MAX_FEEDBACK_TAGS &&
                          tag.mode !== 'single' &&
                          !group.single);
                      return (
                        <span key={tag.id} className="lib-feedback-tag-wrap">
                          <button
                            type="button"
                            className={[
                              'lib-feedback-tag',
                              tag.mode === 'single' ? 'is-single' : 'is-multi',
                              active ? 'is-active' : '',
                            ].join(' ')}
                            role={tag.mode === 'single' ? 'radio' : 'checkbox'}
                            aria-checked={active}
                            disabled={disabled}
                            title={tag.label}
                            onClick={() => toggle(tag, group)}
                          >
                            <span className="lib-feedback-tag-label">{tag.label}</span>
                            {count > 0 && <span className="lib-feedback-tag-n">{count}</span>}
                          </button>
                          {custom && (
                            <button
                              type="button"
                              className="lib-feedback-tag-del"
                              aria-label={f(feedbackCopy.customTagDelete, { label: tag.label })}
                              data-tip={f(feedbackCopy.customTagDelete, { label: tag.label })}
                              disabled={!enabled || saving || addingCustom || deletingCustomId === tag.id}
                              onClick={() => void deleteCustomTag(tag)}
                            >
                              ×
                            </button>
                          )}
                        </span>
                      );
                    })}
                  </div>
                </fieldset>
              );
            })}
          </div>
          {selected.length >= MAX_FEEDBACK_TAGS && (
            <p className="lib-feedback-note" role="status">
              {f(feedbackCopy.tagLimit, { count: MAX_FEEDBACK_TAGS })}
            </p>
          )}
          {error && <p className="lib-feedback-error" role="alert">{error}</p>}
          <div className="lib-dialog-foot">
            <span className="lib-review-count">
              {selected.length > 0
                ? f(feedbackCopy.selectedCount, { count: selected.length })
                : feedbackCopy.noSelection}
            </span>
            <div className="lib-dialog-actions">
              <button type="button" className="button ghost" onClick={onClose} disabled={busy}>
                {feedbackCopy.cancel}
              </button>
              <button
                type="button"
                className="button primary"
                disabled={!enabled || busy || !dirty}
                onClick={() => void save()}
              >
                {saving ? feedbackCopy.saving : feedbackCopy.save}
              </button>
            </div>
          </div>
        </>
      )}
    </Modal>
  );
}

interface ReviewDialogProps {
  title: string;
  subject: string;
  initialBody: string;
  note?: string;
  onChange?: (value: string) => void;
  onClose: () => void;
  onSave: (body: string) => Promise<void>;
}

function ReviewDialog({
  title,
  subject,
  initialBody,
  note,
  onChange,
  onClose,
  onSave,
}: ReviewDialogProps) {
  const copy = libraryCopy.koujou.feedback;
  const [body, setBody] = useState(initialBody);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const codePoints = codePointLength(body);

  const submit = async () => {
    if (saving) return;
    const validation = reviewValidationError(body);
    if (validation) {
      setError(validation);
      return;
    }
    setSaving(true);
    setError(null);
    try {
      await onSave(body.trim());
      onClose();
    } catch {
      setError(copy.saveFailed);
      setSaving(false);
    }
  };

  return (
    <Modal
      className="lib-review-dialog"
      label={title}
      onClose={saving ? undefined : onClose}
    >
      <div className="install-head">
        <h2>{title}</h2>
        <button className="button ghost tiny" type="button" onClick={onClose} disabled={saving}>
          {libraryCopy.koujou.close}
        </button>
      </div>
      <p className="lib-dialog-subject" data-tip={subject}>{subject}</p>
      <div className="lib-review-composer">
        <textarea
          className="lib-review-input"
          placeholder={copy.composerPlaceholder}
          aria-label={copy.composerPlaceholder}
          autoFocus
          value={body}
          onChange={(event) => {
            setBody(event.target.value);
            onChange?.(event.target.value);
            if (error) setError(null);
          }}
        />
        {error && <p className="lib-review-error" role="alert">{error}</p>}
        <div className="lib-review-foot">
          <span className={`lib-review-count${codePoints > FEEDBACK_MAX_CODE_POINTS ? ' is-over' : ''}`}>
            {f(copy.counter, { count: codePoints })}
          </span>
          <div className="lib-dialog-actions">
            <button type="button" className="button ghost" onClick={onClose} disabled={saving}>
              {copy.cancel}
            </button>
            <button
              type="button"
              className="button primary"
              disabled={saving || !body.trim()}
              onClick={() => void submit()}
            >
              {saving ? copy.submitting : copy.submit}
            </button>
          </div>
        </div>
        {note && <p className="lib-review-privacy">{note}</p>}
        <p className="lib-review-privacy">{copy.privacy}</p>
      </div>
    </Modal>
  );
}

function LinkVote({
  targetKey,
  target,
  category,
  enabled,
  labelMap,
  onToggleTag,
}: {
  targetKey: string;
  target: KoujouFeedbackTargetState | undefined;
  category: KoujouFeedbackCategory | undefined;
  enabled: boolean;
  labelMap: Map<string, string>;
  onToggleTag: (targetKey: string, tag: KoujouFeedbackTagDef) => Promise<void>;
}) {
  const copy = libraryCopy.koujou.feedback;
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const selected = useMemo(() => new Set(target?.selectedTagIds ?? []), [target]);
  const countMap = useMemo(() => {
    const map = new Map<string, number>();
    target?.tags.forEach((tag) => map.set(tag.id, tag.n));
    return map;
  }, [target]);

  const tags = (category?.tags ?? []).filter((tag) => !tag.retired);

  if (!category || tags.length === 0) {
    const knownSelected = (target?.selectedTagIds ?? [])
      .map((id) => labelMap.get(id))
      .filter((label): label is string => Boolean(label));
    if (knownSelected.length === 0) return null;
    return (
      <div className="lib-feedback-tags">
        {knownSelected.map((label) => (
          <span key={label} className="lib-feedback-tag is-active" aria-disabled="true">
            {label}
          </span>
        ))}
      </div>
    );
  }

  const toggle = async (tag: KoujouFeedbackTagDef) => {
    if (pending || !enabled) return;
    setPending(true);
    setError(null);
    try {
      await onToggleTag(targetKey, tag);
    } catch {
      setError(copy.tagFailed);
    } finally {
      setPending(false);
    }
  };

  return (
    <div className="lib-link-feedback">
      <div className="lib-feedback-tags" role="radiogroup" aria-label={copy.linkTagsTitle}>
        {tags.map((tag) => {
          const active = selected.has(tag.id);
          const count = countMap.get(tag.id) ?? 0;
          return (
            <button
              key={tag.id}
              type="button"
              className={[
                'lib-feedback-tag',
                'is-single',
                active ? 'is-active' : '',
              ].join(' ')}
              role="radio"
              aria-checked={active}
              disabled={!enabled || pending}
              onClick={() => void toggle(tag)}
            >
              <span className="lib-feedback-tag-label">{tag.label}</span>
              {count > 0 && <span className="lib-feedback-tag-n">{count}</span>}
            </button>
          );
        })}
        {error && <span className="lib-feedback-error" role="alert">{error}</span>}
      </div>
    </div>
  );
}

function LinkRow({
  link,
  index,
  copyKey,
  copiedKey,
  onCopy,
  vote,
  install,
}: {
  link: KoujouLink;
  index: number;
  copyKey: string;
  copiedKey: string | null;
  onCopy: (key: string, code: string) => void;
  vote?: {
    targetKey: string;
    target: KoujouFeedbackTargetState | undefined;
    category: KoujouFeedbackCategory | undefined;
    enabled: boolean;
    labelMap: Map<string, string>;
    onToggleTag: (targetKey: string, tag: KoujouFeedbackTagDef) => Promise<void>;
  };
  install?: {
    selected: boolean;
    selectDisabled: boolean;
    installDisabled: boolean;
    unsupported: boolean;
    onToggleSelect: (index: number) => void;
    onInstallOne: (index: number) => void;
  };
}) {
  const copy = libraryCopy.koujou;
  const dead = linkDead(link);
  const suspect = vote && !dead ? isSuspectDead(vote.target) : false;
  return (
    <li className={`lib-link-row${install?.unsupported ? ' is-unsupported' : ''}${dead ? ' is-dead' : ''}`}>
      {install && (
        <label className="lib-link-select" data-testid="koujou-link-check">
          <input
            type="checkbox"
            checked={install.selected}
            disabled={install.selectDisabled}
            aria-label={copy.selectLink}
            onChange={() => install.onToggleSelect(index)}
          />
        </label>
      )}
      <div className="lib-link-info">
        <div className="lib-link-head">
          <ProviderPill provider={link.provider} kind={link.kind} />
          {dead && <DeadPill reason={link.deadReason} />}
          {install?.unsupported && <span className="lib-link-unsupported">{copy.linkUnsupported}</span>}
          <span className="lib-link-url" data-tip={link.url}>
            {link.url}
          </span>
        </div>
        {(link.codes.length > 0 || link.floor != null) && (
          <div className="lib-link-meta">
            {link.codes.length > 0 && (
              <span className="lib-link-code">
                {copy.codeLabel}：
                {link.codes.map((code) => {
                  const key = `${copyKey}:${code}`;
                  return (
                    <button
                      key={code}
                      type="button"
                      className="lib-code-btn"
                      data-tip={copy.copyCode}
                      onClick={() => onCopy(key, code)}
                    >
                      {code}
                      <small>{copiedKey === key ? copy.copied : copy.copyCode}</small>
                    </button>
                  );
                })}
              </span>
            )}
            {link.floor != null && (
              <span className="muted">{f(copy.floor, { floor: link.floor })}</span>
            )}
          </div>
        )}
        {vote && (
          <div className="lib-link-feedback-row">
            <LinkVote
              targetKey={vote.targetKey}
              target={vote.target}
              category={vote.category}
              enabled={vote.enabled}
              labelMap={vote.labelMap}
              onToggleTag={vote.onToggleTag}
            />
            {suspect && <span className="lib-feedback-suspect">{copy.feedback.suspectDead}</span>}
          </div>
        )}
      </div>
      <div className="lib-link-actions">
        {install && (
          <button
            className="button compact primary"
            type="button"
            data-testid="koujou-link-install"
            disabled={install.installDisabled || install.unsupported}
            onClick={() => install.onInstallOne(index)}
          >
            {copy.installOne}
          </button>
        )}
        <button
          className="button compact"
          type="button"
          aria-label={f(copy.openLinkLabel, { provider: link.provider })}
          onClick={() => void openExternal(link.url)}
        >
          {copy.open}
        </button>
      </div>
    </li>
  );
}

interface ReviewSectionProps {
  targetKey: string;
  target: KoujouFeedbackTargetState | undefined;
  enabled: boolean;
  onWrite: () => void;
  onEdit: (review: KoujouFeedbackLocalReview) => void;
  onRetry: (targetKey: string, body: string, clientReviewId?: string) => Promise<void>;
  onDelete: (reviewId: string) => Promise<void>;
  onReport: (reviewId: string, reason: string) => Promise<boolean>;
}

const REPORT_REASONS: ReadonlyArray<readonly [string, string]> = [
  ['spam', 'reportSpam'],
  ['abuse', 'reportAbuse'],
  ['other', 'reportOther'],
];

function ReviewSection({
  targetKey,
  target,
  enabled,
  onWrite,
  onEdit,
  onRetry,
  onDelete,
  onReport,
}: ReviewSectionProps) {
  const copy = libraryCopy.koujou.feedback;
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const [reportOpenId, setReportOpenId] = useState<string | null>(null);
  const [reportBusyId, setReportBusyId] = useState<string | null>(null);
  const [reportedIds, setReportedIds] = useState<Set<string>>(new Set());
  const [reportError, setReportError] = useState<string | null>(null);

  const blockRef = useRef<HTMLDivElement | null>(null);
  const deleteTriggerRef = useRef<string | null>(null);
  const reportTriggerRef = useRef<string | null>(null);

  const publicReviews = target?.reviews ?? [];
  const localReviews = (target?.localReviews ?? []).filter((review) => review.status !== 'deleted');
  const reviewTotal = target?.reviewTotal ?? 0;

  // 焦点：inline 确认/举报打开时聚焦首个动作；关闭后归还触发按钮，评价已删除则落到区块。
  useEffect(() => {
    if (confirmDeleteId) {
      const timer = window.setTimeout(() => {
        blockRef.current
          ?.querySelector<HTMLButtonElement>('.lib-review-confirm .button:not(.ghost)')
          ?.focus();
      }, 0);
      return () => window.clearTimeout(timer);
    }
    if (deleteTriggerRef.current) {
      const id = deleteTriggerRef.current;
      deleteTriggerRef.current = null;
      const trigger = blockRef.current?.querySelector<HTMLButtonElement>(
        `[data-delete-trigger="${id}"]`,
      );
      (trigger ?? blockRef.current)?.focus();
    }
  }, [confirmDeleteId]);

  useEffect(() => {
    if (reportOpenId) {
      const timer = window.setTimeout(() => {
        blockRef.current
          ?.querySelector<HTMLButtonElement>('.lib-review-report .lib-review-action')
          ?.focus();
      }, 0);
      return () => window.clearTimeout(timer);
    }
    if (reportTriggerRef.current) {
      const id = reportTriggerRef.current;
      reportTriggerRef.current = null;
      const trigger = blockRef.current?.querySelector<HTMLButtonElement>(
        `[data-report-trigger="${id}"]`,
      );
      (trigger ?? blockRef.current)?.focus();
    }
  }, [reportOpenId]);

  const handleDelete = async (reviewId: string) => {
    if (busyId) return;
    setBusyId(reviewId);
    setActionError(null);
    try {
      await onDelete(reviewId);
      setConfirmDeleteId(null);
    } catch {
      setActionError(copy.deleteRolledBack);
    } finally {
      setBusyId(null);
    }
  };

  const handleRetry = async (review: KoujouFeedbackLocalReview) => {
    if (busyId) return;
    setBusyId(review.id);
    setActionError(null);
    try {
      await onRetry(targetKey, review.body, review.id);
    } catch {
      setActionError(copy.retryFailed);
    } finally {
      setBusyId(null);
    }
  };

  const handleReport = async (reviewId: string, reason: string) => {
    if (reportBusyId) return;
    setReportBusyId(reviewId);
    setReportError(null);
    try {
      const ok = await onReport(reviewId, reason);
      if (ok) {
        setReportedIds((prev) => new Set(prev).add(reviewId));
        setReportOpenId(null);
      } else {
        setReportError(copy.reportFailed);
      }
    } catch {
      setReportError(copy.reportFailed);
    } finally {
      setReportBusyId(null);
    }
  };

  const statusLabel = (status: KoujouFeedbackLocalReview['status']): string => {
    if (status === 'pending') return copy.pending;
    if (status === 'failed') return copy.failed;
    return copy.published;
  };

  return (
    <div className="lib-detail-block lib-feedback-block" ref={blockRef} tabIndex={-1}>
      <div className="lib-review-head">
        <span className="lib-detail-label">{copy.reviewsTitle}</span>
        <span className="muted">{f(copy.reviewsCount, { count: reviewTotal })}</span>
        {enabled && (
          <button type="button" className="button tiny ghost lib-review-write" onClick={onWrite}>
            {copy.writeReview}
          </button>
        )}
      </div>

      {localReviews.length > 0 && (
        <>
          <span className="lib-detail-label">{copy.myReviewsTitle}</span>
          <ul className="lib-review-list">
            {localReviews.map((review) => (
              <li key={review.id} className="lib-review-item" data-review-id={review.id}>
                <div className="lib-review-head">
                  <span className={`lib-review-status is-${review.status}`}>
                    {statusLabel(review.status)}
                  </span>
                  <span className="lib-review-date">{formatTime(review.updatedAt)}</span>
                </div>
                <p className="lib-review-body">{review.body}</p>
                {enabled && (
                  <div className="lib-review-actions">
                    {review.status === 'failed' && (
                      <button
                        type="button"
                        className="lib-review-action"
                        disabled={busyId === review.id}
                        onClick={() => void handleRetry(review)}
                      >
                        {busyId === review.id ? copy.submitting : copy.retry}
                      </button>
                    )}
                    <button
                      type="button"
                      className="lib-review-action"
                      disabled={busyId === review.id}
                      onClick={() => onEdit(review)}
                    >
                      {copy.edit}
                    </button>
                    {confirmDeleteId === review.id ? (
                      <span
                        className="lib-review-confirm"
                        role="group"
                        aria-label={copy.confirmDelete}
                      >
                        {copy.confirmDelete}
                        <button
                          type="button"
                          className="button tiny"
                          disabled={busyId === review.id}
                          onClick={() => void handleDelete(review.id)}
                        >
                          {busyId === review.id ? copy.submitting : copy.confirmDeleteAction}
                        </button>
                        <button
                          type="button"
                          className="button tiny ghost"
                          disabled={busyId === review.id}
                          onClick={() => setConfirmDeleteId(null)}
                        >
                          {copy.cancel}
                        </button>
                      </span>
                    ) : (
                      <button
                        type="button"
                        className="lib-review-action"
                        data-delete-trigger={review.id}
                        aria-expanded={confirmDeleteId === review.id}
                        disabled={busyId === review.id}
                        onClick={() => {
                          deleteTriggerRef.current = review.id;
                          setActionError(null);
                          setConfirmDeleteId(review.id);
                        }}
                      >
                        {copy.delete}
                      </button>
                    )}
                  </div>
                )}
              </li>
            ))}
          </ul>
        </>
      )}
      {actionError && <p className="lib-review-error" role="alert">{actionError}</p>}

      <ul className="lib-review-list">
        {publicReviews.map((review) => (
          <li key={review.id} className="lib-review-item">
            <p className="lib-review-body">{review.body}</p>
            <div className="lib-review-head">
              <span className="lib-review-date">{formatTime(review.createdAt)}</span>
              {enabled &&
                (reportOpenId === review.id ? (
                  <span className="lib-review-report" role="group" aria-label={copy.reportTitle}>
                    <span className="lib-review-report-label">{copy.reportReasonLabel}</span>
                    {REPORT_REASONS.map(([reason, labelKey]) => (
                      <button
                        key={reason}
                        type="button"
                        className="lib-review-action"
                        disabled={reportBusyId === review.id}
                        onClick={() => void handleReport(review.id, reason)}
                      >
                        {copy[labelKey as keyof typeof copy]}
                      </button>
                    ))}
                    <button
                      type="button"
                      className="lib-review-action"
                      disabled={reportBusyId === review.id}
                      onClick={() => setReportOpenId(null)}
                    >
                      {copy.cancel}
                    </button>
                  </span>
                ) : reportedIds.has(review.id) ? (
                  <span className="lib-review-status is-published">{copy.reported}</span>
                ) : (
                  <button
                    type="button"
                    className="lib-review-action"
                    data-report-trigger={review.id}
                    aria-expanded={reportOpenId === review.id}
                    disabled={reportBusyId === review.id}
                    onClick={() => {
                      reportTriggerRef.current = review.id;
                      setReportError(null);
                      setReportOpenId(review.id);
                    }}
                  >
                    {copy.report}
                  </button>
                ))}
            </div>
          </li>
        ))}
        {publicReviews.length === 0 && <li className="muted">{copy.reviewsEmpty}</li>}
      </ul>
      {publicReviews.length > 0 && reviewTotal > publicReviews.length && (
        <p className="lib-feedback-note">{f(copy.reviewsPartial, { shown: publicReviews.length })}</p>
      )}
      {reportError && <p className="lib-review-error" role="alert">{reportError}</p>}
      {!enabled && <p className="lib-feedback-note">{copy.disabledNote}</p>}
    </div>
  );
}

/** 口上安装任务的内联状态：进度 / 取消 / 失败重试 / 完成态。卡片与详情共用。 */
export function KoujouTaskStatus({
  task,
  onCancel,
  onRetry,
  onOpenManual,
  compact = false,
}: {
  task: TaskDto;
  onCancel: () => void;
  onRetry: () => void;
  onOpenManual?: () => void;
  compact?: boolean;
}) {
  const copy = libraryCopy.koujou;
  const active = task.state === 'queued' || task.state === 'running';
  const manual = koujouManualState(task);
  const percent =
    task.progress && task.progress.total > 0
      ? Math.min(100, Math.floor((task.progress.done / task.progress.total) * 100))
      : null;
  const bytes =
    task.progress?.unit === 'bytes'
      ? task.progress.total > 0
        ? `${formatBytes(task.progress.done)} / ${formatBytes(task.progress.total)}`
        : formatBytes(task.progress.done)
      : null;
  const stateText =
    task.state === 'queued'
      ? copy.taskQueued
      : task.state === 'running'
        ? task.progress?.messageKey
          ? taskLine(task)
          : copy.installing
        : task.state === 'failed'
          ? manual.required
            ? copy.taskManualRequired
            : copy.taskFailed
          : task.state === 'cancelled'
            ? copy.taskCancelled
            : manual.succeeded
              ? copy.taskManualSucceeded
              : copy.taskSucceeded;
  const showOpenManual = manual.ready && Boolean(onOpenManual);
  return (
    <div
      className={`lib-koujou-task is-${task.state}${manual.required ? ' is-manual' : ''}${compact ? ' is-compact' : ''}`}
      data-testid="koujou-task-status"
    >
      <div className="lib-koujou-task-head">
        <span className="lib-koujou-task-state" aria-live="polite">
          {stateText}
        </span>
        {active && task.cancellable && (
          <button
            type="button"
            className="button compact ghost"
            data-testid="koujou-task-cancel"
            onClick={onCancel}
          >
            {copy.taskCancel}
          </button>
        )}
        {showOpenManual && onOpenManual && (
          <button
            type="button"
            className="button compact primary"
            data-testid="koujou-task-open-manual"
            aria-label={copy.openManualDir}
            onClick={onOpenManual}
          >
            {compact ? copy.openManualDirShort : copy.openManualDir}
          </button>
        )}
        {((task.state === 'failed' &&
          !manual.required &&
          task.error?.retryable !== false) ||
          task.state === 'cancelled') && (
          <button
            type="button"
            className="button compact primary"
            data-testid="koujou-task-retry"
            onClick={onRetry}
          >
            {copy.taskRetry}
          </button>
        )}
      </div>
      {active && (
        <>
          <div className="progress-track lib-koujou-track">
            <div className="progress-fill" style={{ width: `${percent ?? 0}%` }} />
          </div>
          <div className="lib-koujou-readout">
            {bytes && <span className="mono">{bytes}</span>}
            {percent !== null && <span className="mono">{percent}%</span>}
          </div>
        </>
      )}
      {manual.ready && <ManualInstallNotice state={manual} compact={compact} />}
      {manual.required
        ? task.error &&
          !compact && (
            <details className="detail">
              <summary>{appCopy.misc.details}</summary>
              <pre>{errorDetail(task.error)}</pre>
            </details>
          )
        : task.state === 'failed' &&
          task.error && (
            <div className="lib-koujou-error">
              <p className="row-error">{errorHeadline(task.error)}</p>
              {!compact && (
                <details className="detail">
                  <summary>{appCopy.misc.details}</summary>
                  <pre>{errorDetail(task.error)}</pre>
                </details>
              )}
            </div>
          )}
    </div>
  );
}

function ResourceDetail({
  item,
  copiedKey,
  onCopy,
  onClose,
  feedback,
  feedbackError,
  targetMap,
  labelMap,
  onToggleLinkTag,
  onOpenTag,
  onStartWrite,
  onStartEdit,
  onRetryFeedback,
  onSubmitReview,
  onDeleteReview,
  onReportReview,
  task,
  onInstall,
  onCancelTask,
  onRetryTask,
  onManualInstall,
  onOpenManual,
}: {
  item: KoujouResource;
  copiedKey: string | null;
  onCopy: (key: string, code: string) => void;
  onClose: () => void;
  feedback: KoujouFeedbackLoadDto | null;
  feedbackError: boolean;
  targetMap: Map<string, KoujouFeedbackTargetState>;
  labelMap: Map<string, string>;
  onToggleLinkTag: (targetKey: string, tag: KoujouFeedbackTagDef) => Promise<void>;
  onOpenTag: () => void;
  onStartWrite: () => void;
  onStartEdit: (review: KoujouFeedbackLocalReview) => void;
  onRetryFeedback: () => void;
  onSubmitReview: (targetKey: string, body: string, clientReviewId?: string) => Promise<void>;
  onDeleteReview: (reviewId: string) => Promise<void>;
  onReportReview: (reviewId: string, reason: string) => Promise<boolean>;
  task: TaskDto | null;
  onInstall: (indices: number[]) => void;
  onCancelTask: (taskId: string) => void;
  onRetryTask: (taskId: string) => void;
  onManualInstall: (indices: number[]) => void;
  onOpenManual: () => void;
}) {
  const copy = libraryCopy.koujou;
  const feedbackCopy = copy.feedback;
  const resourceTarget = targetMap.get(item.id);
  const resourceCategory = categoryForResource(feedback?.schema ?? null, item);
  const linkCategory = categoryForLink(feedback?.schema ?? null);
  const canWrite = feedback?.supported === true && feedback.enabled === true;

  // 多链接回退选择：按列表顺序发送，最多 8 条；切换资源时父组件以 key 重挂载，这里再兜底清空。
  const [selected, setSelected] = useState<number[]>([]);
  const [tagsExpanded, setTagsExpanded] = useState(false);
  const [manualOpen, setManualOpen] = useState(false);
  const linksKey = item.links
    .map(
      (link) =>
        `${link.kind}|${link.provider}|${link.url}|${link.fileId ?? ''}|${linkDead(link) ? 'dead' : ''}`,
    )
    .join('\u0000');
  // 默认勾选全部可用链接：多条链接是替代来源，按列表顺序依次回退，避免只试第一条就失败。
  useEffect(() => {
    setSelected(autoIndices(item).slice(0, BATCH_SIZE));
  }, [item.id, linksKey]);
  const activeTask = task !== null && (task.state === 'queued' || task.state === 'running');
  const manual = koujouManualState(task);
  const manualRunning = activeTask && task?.koujouIntent?.manual === true;
  const selectedSorted = useMemo(() => [...selected].sort((a, b) => a - b), [selected]);
  const toggleSelect = (index: number) => {
    setSelected((prev) => {
      if (prev.includes(index)) return prev.filter((i) => i !== index);
      if (prev.length >= BATCH_SIZE) return prev;
      return [...prev, index].sort((a, b) => a - b);
    });
  };
  const selectDisabledFor = (index: number) =>
    activeTask || (selected.length >= BATCH_SIZE && !selected.includes(index));

  const tagRows = useMemo(() => {
    const visible = (resourceCategory?.tags ?? []).filter((tag) => !tag.retired);
    const selected = new Set(resourceTarget?.selectedTagIds ?? []);
    const countMap = new Map<string, number>();
    resourceTarget?.tags.forEach((tag) => countMap.set(tag.id, tag.n));
    return visible
      .map((tag, order) => ({
        tag,
        n: countMap.get(tag.id) ?? 0,
        mine: selected.has(tag.id),
        order,
      }))
      .filter((row) => row.n > 0 || row.mine)
      .sort((left, right) => right.n - left.n || left.order - right.order);
  }, [resourceCategory, resourceTarget]);

  const summary = resourceSummary(item);
  const gameType = gameTypeLabel(item.gameType);
  const characters = resourceCharacters(item);
  const character = characterMeta(item);
  const allDead = allLinksDead(item);
  const manualIndices =
    selectedSorted.length > 0 ? selectedSorted : autoIndices(item).slice(0, BATCH_SIZE);
  const passwordKey = `pwd:${item.id}`;
  const hasInfo =
    Boolean(item.version || gameType || item.gameVersion || item.updatedAt || item.unpackPassword) ||
    characters.length > 0;
  return (
    <>
      <Modal className="lib-detail-dialog" label={item.name} onClose={onClose} jelly>
      <div className="install-head">
        <h2>{item.name}</h2>
        <button className="button ghost tiny" type="button" onClick={onClose}>
          {libraryCopy.koujou.close}
        </button>
      </div>
      <div className="lib-detail-sub">
        <span className={`lib-flag${item.category === 'patch' ? ' is-down' : ''}`}>
          {categoryLabel(item.category)}
        </span>
        {allDead && <DeadPill reason={deadReasonOf(item)} />}
        {item.status && <span className="lib-flag is-meta">{item.status}</span>}
        <AuthorTag item={item} />
        {character && (
          <span className="lib-detail-meta-character" title={character.full}>
            {character.text}
          </span>
        )}
      </div>

      <div className="lib-detail-block">
        <span className="lib-detail-label">{copy.introLabel}</span>
        <p>{summary || copy.introEmpty}</p>
      </div>

      {hasInfo && (
        <div className="lib-detail-block">
          <span className="lib-detail-label">{copy.detailInfo}</span>
          <div className="lib-info-grid">
            {item.version && (
              <div className="lib-info-item">
                <span>{copy.infoVersion}</span>
                <b>{item.version}</b>
              </div>
            )}
            {gameType && (
              <div className="lib-info-item">
                <span>{copy.infoGameId}</span>
                <b>{gameType}</b>
              </div>
            )}
            {item.gameVersion && (
              <div className="lib-info-item">
                <span>{copy.infoGameVersion}</span>
                <b>{item.gameVersion}</b>
              </div>
            )}
            {item.updatedAt && (
              <div className="lib-info-item">
                <span>{copy.infoUpdatedAt}</span>
                <b>{formatTime(item.updatedAt)}</b>
              </div>
            )}
            {characters.length > 0 && (
              <div className="lib-info-item">
                <span>{copy.infoCharacters}</span>
                <b className="lib-info-characters" title={characters.join('、')}>
                  {characters.join('、')}
                </b>
              </div>
            )}
            {item.unpackPassword && (
              <div className="lib-info-item">
                <span>{copy.unpackLabel}</span>
                <b>
                  <button
                    type="button"
                    className="lib-code-btn"
                    data-tip={copy.copyPassword}
                    onClick={() => onCopy(passwordKey, item.unpackPassword as string)}
                  >
                    {item.unpackPassword}
                    <small>{copiedKey === passwordKey ? copy.copied : copy.copyPassword}</small>
                  </button>
                </b>
              </div>
            )}
          </div>
        </div>
      )}

      {item.tags.length > 0 && (
        <div className="lib-detail-block">
          <span className="lib-detail-label">{copy.detailTags}</span>
          <div className="lib-detail-tags">
            {item.tags.map((tag) => (
              <span key={tag} className="lib-chip is-tag">
                {tag}
              </span>
            ))}
          </div>
        </div>
      )}

      {feedback?.supported && (
        <div className="lib-detail-block">
          <div className="lib-detail-row">
            <span className="lib-detail-label">{feedbackCopy.tagsTitle}</span>
            {canWrite && (
              <button type="button" className="button tiny ghost" onClick={onOpenTag}>
                {copy.tagAction}
              </button>
            )}
          </div>
          {!feedback.enabled && <p className="lib-feedback-note">{feedbackCopy.disabledNote}</p>}
          {tagRows.length > 0 ? (
            <div className="lib-feedback-tags">
              {(tagsExpanded ? tagRows : tagRows.slice(0, DETAIL_VISIBLE_TAGS)).map(({ tag, n, mine }) => (
                <span
                  key={tag.id}
                  className={`lib-feedback-chip${mine ? ' is-mine' : ''}`}
                  data-tip={mine ? feedbackCopy.tagMine : tag.label}
                >
                  <span className="lib-feedback-chip-label">{tag.label}</span>
                  {n > 0 && <b>{n}</b>}
                </span>
              ))}
              {tagRows.length > DETAIL_VISIBLE_TAGS && (
                <button
                  type="button"
                  className="lib-feedback-chip lib-feedback-more is-button"
                  data-tip={
                    tagsExpanded
                      ? feedbackCopy.tagCollapse
                      : tagRows
                          .slice(DETAIL_VISIBLE_TAGS)
                          .map(({ tag }) => tag.label)
                          .join('、')
                  }
                  onClick={() => setTagsExpanded((value) => !value)}
                >
                  {tagsExpanded
                    ? feedbackCopy.tagCollapse
                    : `+${tagRows.length - DETAIL_VISIBLE_TAGS}`}
                </button>
              )}
            </div>
          ) : (
            <p className="lib-feedback-note">{feedbackCopy.tagsEmpty}</p>
          )}
        </div>
      )}
      {feedback === null && !feedbackError && (
        <div className="lib-detail-block">
          <span className="lib-detail-label">{feedbackCopy.tagsTitle}</span>
          <p className="lib-feedback-note">{feedbackCopy.tagsLoading}</p>
        </div>
      )}
      {feedbackError && (
        <div className="lib-inline-error" role="alert">
          <span>{feedbackCopy.loadFailed}</span>
          <button type="button" className="button tiny ghost" onClick={onRetryFeedback}>
            {appCopy.actions.retry}
          </button>
        </div>
      )}

      <div className="lib-detail-block">
        <div className="lib-detail-row">
          <span className="lib-detail-label">{copy.detailLinks}</span>
          {item.links.length > 0 && (
            <button
              type="button"
              className="button tiny ghost"
              data-testid="koujou-manual-download"
              onClick={() => setManualOpen(true)}
            >
              {appCopy.manualDownload.action}
            </button>
          )}
        </div>
        {item.links.length === 0 ? (
          <p>{copy.noLinks}</p>
        ) : (
          <ul className="lib-link-list">
            {item.links.map((link, index) => {
              const linkTargetKey = link.linkId ? buildLinkTargetKey(item.id, link.linkId) : null;
              const linkTarget = linkTargetKey ? targetMap.get(linkTargetKey) : undefined;
              const unsupported = linkSupport(link) === 'unsupported';
              const dead = linkDead(link);
              return (
                <LinkRow
                  key={`${link.provider}-${index}-${link.url}`}
                  link={link}
                  index={index}
                  copyKey={`${item.id}:${index}:${link.url}`}
                  copiedKey={copiedKey}
                  onCopy={onCopy}
                  install={{
                    selected: selected.includes(index),
                    selectDisabled: selectDisabledFor(index) || unsupported || dead,
                    installDisabled: activeTask || unsupported || dead,
                    unsupported,
                    onToggleSelect: toggleSelect,
                    onInstallOne: (linkIndex) => onInstall([linkIndex]),
                  }}
                  vote={
                    link.linkId && feedback
                      ? {
                          targetKey: linkTargetKey as string,
                          target: linkTarget,
                          category: linkCategory,
                          enabled: canWrite,
                          labelMap,
                          onToggleTag: onToggleLinkTag,
                        }
                      : undefined
                  }
                />
              );
            })}
          </ul>
        )}
      </div>

      {task && (
        <div className="lib-detail-block">
          <KoujouTaskStatus
            task={task}
            onCancel={() => onCancelTask(task.id)}
            onRetry={() => onRetryTask(task.id)}
            onOpenManual={onOpenManual}
          />
        </div>
      )}

      {feedback?.supported && (
        <ReviewSection
          targetKey={item.id}
          target={resourceTarget}
          enabled={canWrite}
          onWrite={onStartWrite}
          onEdit={onStartEdit}
          onRetry={onSubmitReview}
          onDelete={onDeleteReview}
          onReport={onReportReview}
        />
      )}

      {item.links.length > 0 && (
        <p className="lib-detail-install-hint">
          {selectedSorted.length > 0
            ? f(copy.selectedCount, { count: selectedSorted.length })
            : copy.selectHint}
        </p>
      )}
      {item.links.length > 0 && !manual.ready && (
        <p className="lib-detail-install-hint lib-detail-manual-note">
          {copy.manualInstallNote}
        </p>
      )}
      <div className="lib-detail-actions">
        {item.links.length > 0 && (
          <button
            className={`button${manual.ready ? '' : ' primary'}`}
            type="button"
            data-testid="koujou-install-selected"
            disabled={activeTask || selectedSorted.length === 0}
            onClick={() => onInstall(selectedSorted)}
          >
            {f(copy.installSelected, { count: selectedSorted.length })}
          </button>
        )}
        {item.links.length > 0 &&
          (manual.ready ? (
            <button
              className="button primary"
              type="button"
              data-testid="koujou-manual-open"
              onClick={onOpenManual}
            >
              {copy.openManualDir}
            </button>
          ) : (
            <button
              className="button"
              type="button"
              data-testid="koujou-manual-install"
              data-tip={copy.manualInstallTip}
              disabled={activeTask || manualIndices.length === 0}
              onClick={() => onManualInstall(manualIndices)}
            >
              {manualRunning ? copy.manualPreparing : copy.manualInstall}
            </button>
          ))}
        <button
          className="button"
          type="button"
          disabled={!item.sourceUrl}
          onClick={() => void openExternal(item.sourceUrl)}
        >
          {copy.openSource}
        </button>
      </div>
      </Modal>
      {manualOpen && (
        <ManualDownloadDialog
          name={item.name}
          links={manualLinksFromResource(item)}
          onClose={() => setManualOpen(false)}
        />
      )}
    </>
  );
}

type ReviewDialogState =
  | { itemId: string; mode: 'create' }
  | { itemId: string; mode: 'edit'; review: KoujouFeedbackLocalReview };

function KoujouPanel({
  open,
  instanceId,
}: {
  open: boolean;
  instanceId: string;
}) {
  const copy = libraryCopy.koujou;
  const [supported, setSupported] = useState(true);
  const [resources, setResources] = useState<KoujouResource[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [failed, setFailed] = useState(false);
  const [source, setSource] = useState('bundled');
  const [generatedAt, setGeneratedAt] = useState('');
  const [stale, setStale] = useState(false);
  const [refreshing, setRefreshing] = useState(false);

  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<FilterKey>('all');
  const [sort, setSort] = useState<SortKey>('default');
  const [layout, setLayout] = useState<LayoutKey>('list');
  const [resOpen, setResOpen] = useState(true);
  const [loadedCount, setLoadedCount] = useState(BATCH_SIZE);
  const [loadingMore, setLoadingMore] = useState(false);
  const [detailId, setDetailId] = useState<string | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [tagItemId, setTagItemId] = useState<string | null>(null);
  const [reviewDialog, setReviewDialog] = useState<ReviewDialogState | null>(null);
  const [reviewDrafts, setReviewDrafts] = useState<Record<string, string>>({});

  // 反馈快照只在面板层维护一次；输入评价等局部 state 下沉到弹窗组件，不触发卡片重渲染。
  const [feedback, setFeedback] = useState<KoujouFeedbackLoadDto | null>(null);
  const [feedbackError, setFeedbackError] = useState(false);
  const feedbackRef = useRef<KoujouFeedbackLoadDto | null>(null);
  feedbackRef.current = feedback;

  // 口上安装任务（事件驱动，不做轮询）：按资源取最新一条，卡片与详情共用内联状态。
  const { all: tasks } = useTasks();
  const koujouTaskByResource = useMemo(() => {
    const map = new Map<string, TaskDto>();
    for (const resource of resources) {
      const task = pickKoujouTask(tasks, instanceId, resource.id);
      if (task) map.set(resource.id, task);
    }
    return map;
  }, [tasks, instanceId, resources]);

  // 写操作竞态防护：按 targetKey/reviewId 维护请求序号，过期回包一律丢弃；
  // 乐观值与请求前快照单独存 ref，保证同一 tick 内连点也能基于最新选择累加。
  const tagSeqRef = useRef(new Map<string, number>());
  const tagInflightRef = useRef(new Set<string>());
  const tagOptimisticRef = useRef(new Map<string, string[]>());
  const tagSelectedRef = useRef(new Map<string, string[]>());
  const tagSnapshotRef = useRef(new Map<string, string[]>());
  const submitSeqRef = useRef(new Map<string, number>());
  const submitInflightRef = useRef(new Set<string>());
  const editSeqRef = useRef(new Map<string, number>());
  const deleteSeqRef = useRef(new Map<string, number>());
  const feedbackEventTimer = useRef<number | null>(null);
  /** 同一资源的安装入口在途闸门：快速双击/卡片与详情同时点，只发一次预检与入队。 */
  const installInflightRef = useRef<Set<string>>(new Set());
  /** 已为哪个失败任务自动弹过助手门控，避免任务事件重放重复弹窗。 */
  const gatedTaskRef = useRef<Set<string>>(new Set());
  /** 回调里读取最新任务表/开关/实例，避免这些值进依赖后让卡片回调每次任务进度都换新。 */
  const tasksRef = useRef(tasks);
  tasksRef.current = tasks;
  const panelOpenRef = useRef(open);
  panelOpenRef.current = open;
  const panelInstanceRef = useRef(instanceId);
  panelInstanceRef.current = instanceId;
  const panelMountedRef = useRef(true);
  useEffect(() => {
    panelMountedRef.current = true;
    return () => {
      panelMountedRef.current = false;
    };
  }, []);

  const resBodyId = useId();
  const resScrollRef = useRef<HTMLDivElement>(null);
  const loadTimer = useRef<number | null>(null);
  const copyTimer = useRef<number | null>(null);
  const loadSeq = useRef(0);
  const feedbackSeq = useRef(0);
  const feedbackInflight = useRef<Promise<KoujouFeedbackLoadDto | null> | null>(null);

  const load = useCallback(
    async (force = false) => {
      const seq = ++loadSeq.current;
      if (force) setRefreshing(true);
      else setFailed(false);
      try {
        const catalog = await koujouApi.list(instanceId, force);
        if (seq !== loadSeq.current) return;
        setSupported(catalog.supported);
        setResources(catalog.resources);
        setSource(catalog.source);
        setGeneratedAt(catalog.generatedAt);
        setStale(catalog.stale);
        setLoaded(true);
        setFailed(false);
      } catch {
        if (seq !== loadSeq.current) return;
        setFailed(true);
      } finally {
        if (seq === loadSeq.current) setRefreshing(false);
      }
    },
    [instanceId],
  );

  useEffect(() => {
    if (!open) return;
    void load(false);
    return () => {
      loadSeq.current += 1;
    };
  }, [open, load]);

  useEffect(() => {
    if (!open) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    import('@tauri-apps/api/event')
      .then(({ listen }) =>
        listen(KOUJOU_EVENT, (event: { payload?: { ok?: boolean } }) => {
          // 失败事件不能触发重读：旧缓存仍在过期态，会立刻再起一轮后台刷新形成请求风暴。
          if (!disposed && event.payload?.ok) void load(false);
        }),
      )
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [open, load]);

  // 反馈懒加载：仅在口上面板展开时请求；single-flight 去重，失败只置错误态、不自动重读。
  const loadFeedback = useCallback(
    async (force = false) => {
      if (feedbackInflight.current) return feedbackInflight.current;
      const seq = ++feedbackSeq.current;
      const task = (async () => {
        try {
          const dto = await koujouApi.feedbackLoad(instanceId, force);
          if (seq !== feedbackSeq.current) return null;
          // load 回包不得覆盖在途标签写的乐观选择：仍在飞行中的 target 保留本机最新值。
          const merged: KoujouFeedbackLoadDto = {
            ...dto,
            targets: dto.targets.map((target) => {
              if (!tagInflightRef.current.has(target.targetKey)) return target;
              const optimistic = tagOptimisticRef.current.get(target.targetKey);
              return optimistic ? { ...target, selectedTagIds: optimistic } : target;
            }),
          };
          setFeedback(merged);
          setFeedbackError(false);
          return merged;
        } catch {
          if (seq === feedbackSeq.current) setFeedbackError(true);
          return null;
        } finally {
          // 只清自己这一轮；折叠/关闭已 bump seq 或新请求接管时不能误清。
          if (feedbackSeq.current === seq) feedbackInflight.current = null;
        }
      })();
      feedbackInflight.current = task;
      return task;
    },
    [instanceId],
  );

  useEffect(() => {
    if (!open || !resOpen) return;
    void loadFeedback(false);
    return () => {
      feedbackSeq.current += 1;
      // 折叠/关闭后允许下次展开重新发起；旧回包由 seq 挡在 state 写入之前。
      feedbackInflight.current = null;
    };
  }, [open, resOpen, loadFeedback]);

  // 服务端同步成功才发 baka:koujou-feedback；失败事件不触发重读。
  // 连续成功事件合并为一次 trailing load（250ms），避免批量同步时请求风暴。
  useEffect(() => {
    if (!open || !resOpen) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    const scheduleLoad = () => {
      if (feedbackEventTimer.current !== null) window.clearTimeout(feedbackEventTimer.current);
      feedbackEventTimer.current = window.setTimeout(() => {
        feedbackEventTimer.current = null;
        void loadFeedback(false);
      }, 250);
    };
    import('@tauri-apps/api/event')
      .then(({ listen }) =>
        listen(FEEDBACK_EVENT, (event: { payload?: { ok?: boolean } }) => {
          if (!disposed && event.payload?.ok) scheduleLoad();
        }),
      )
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
      if (feedbackEventTimer.current !== null) {
        window.clearTimeout(feedbackEventTimer.current);
        feedbackEventTimer.current = null;
      }
    };
  }, [open, resOpen, loadFeedback]);

  useEffect(
    () => () => {
      if (loadTimer.current !== null) window.clearTimeout(loadTimer.current);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      if (feedbackEventTimer.current !== null) window.clearTimeout(feedbackEventTimer.current);
    },
    [],
  );

  // 搜索框即时回显，列表过滤放到可中断的另一轮：几十上百条时输入不卡。
  const deferredQuery = useDeferredValue(query);

  const visible = useMemo(() => {
    const needle = deferredQuery.trim().toLowerCase();
    return resources
      .filter((item) => {
        if (filter !== 'all' && item.category !== filter) return false;
        if (!needle) return true;
        return [
          item.name,
          item.character,
          item.author,
          item.platform,
          resourceSummary(item),
          categoryLabel(item.category),
          item.status ?? '',
          item.version ?? '',
          item.gameVersion ?? '',
          item.unpackPassword ?? '',
          item.updatedAt ?? '',
          item.gameType ?? '',
          gameTypeLabel(item.gameType),
          ...(item.characters ?? []),
          ...(item.tags ?? []),
          ...item.links.map((link) => `${link.provider} ${link.kind}`),
        ]
          .join(' ')
          .toLowerCase()
          .includes(needle);
      })
      .sort((left, right) => {
        if (sort === 'name') return left.name.localeCompare(right.name, 'zh-Hans-CN');
        if (sort === 'links') return right.links.length - left.links.length;
        if (sort === 'updated') return (right.updatedAt ?? '').localeCompare(left.updatedAt ?? '');
        return 0;
      });
  }, [resources, deferredQuery, filter, sort]);

  useEffect(() => {
    if (loadTimer.current !== null) {
      window.clearTimeout(loadTimer.current);
      loadTimer.current = null;
    }
    setLoadingMore(false);
    setLoadedCount(BATCH_SIZE);
    if (resScrollRef.current) resScrollRef.current.scrollTop = 0;
  }, [deferredQuery, filter, sort, instanceId]);

  const shown = visible.slice(0, loadedCount);
  const hasMore = shown.length < visible.length;
  const visibleLenRef = useRef(visible.length);
  visibleLenRef.current = visible.length;
  const loadedCountRef = useRef(loadedCount);
  loadedCountRef.current = loadedCount;

  const loadMore = useCallback(() => {
    if (loadingMore || loadTimer.current !== null) return;
    if (loadedCountRef.current >= visibleLenRef.current) return;
    setLoadingMore(true);
    loadTimer.current = window.setTimeout(() => {
      loadTimer.current = null;
      startTransition(() => {
        setLoadedCount((count) => Math.min(visibleLenRef.current, count + BATCH_SIZE));
        setLoadingMore(false);
      });
    }, 320);
  }, [loadingMore]);

  // 条目少到没撑出滚动条时，下滑事件永远不会发生：主动补下一批，避免“还有更多却够不到”。
  useEffect(() => {
    if (!resOpen || loadingMore || !hasMore) return;
    const box = resScrollRef.current;
    if (box && box.scrollHeight <= box.clientHeight + 4) loadMore();
  }, [shown.length, visible.length, resOpen, loadingMore, hasMore, layout, loadMore]);

  const onResScroll = (event: React.UIEvent<HTMLDivElement>) => {
    const box = event.currentTarget;
    if (box.scrollTop + box.clientHeight >= box.scrollHeight - 120) loadMore();
  };

  const openDetail = useCallback((item: KoujouResource) => setDetailId(item.id), []);
  const openSource = useCallback((item: KoujouResource) => {
    void openExternal(item.sourceUrl);
  }, []);
  const openTags = useCallback((item: KoujouResource) => setTagItemId(item.id), []);
  const handleCopy = useCallback((key: string, text: string) => {
    void copyText(text).then((ok) => {
      if (!ok) {
        reportFrom(new Error(libraryCopy.koujou.copyFailed));
        return;
      }
      setCopiedKey(key);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => {
        copyTimer.current = null;
        setCopiedKey(null);
      }, 1500);
    });
  }, []);
  const resetFilters = useCallback(() => {
    setQuery('');
    setFilter('all');
  }, []);

  const doKoujouInstall = useCallback(
    async (resource: KoujouResource, indices: number[]) => {
      try {
        await koujouApi.install(instanceId, resource.id, indices);
        await refreshTasks();
      } catch (raw) {
        reportFrom(raw);
      }
    },
    [instanceId],
  );

  /** 安装链：先过助手门控（仅 needsInstall=true 才弹窗），直链/蓝奏直接入队。 */
  const installKoujou = useCallback(
    async (resource: KoujouResource, indices: number[]) => {
      const valid = [...new Set(indices)]
        .filter((i) => Number.isInteger(i) && i >= 0 && i < resource.links.length)
        .slice(0, BATCH_SIZE)
        .sort((a, b) => a - b);
      if (valid.length === 0) return;
      if (installInflightRef.current.has(resource.id)) return;
      // 同一资源已有进行中任务：禁用入口，避免并发重复入队。
      const current = pickKoujouTask(tasksRef.current, instanceId, resource.id);
      if (current && (current.state === 'queued' || current.state === 'running')) return;
      installInflightRef.current.add(resource.id);
      try {
        const requirement = await sourcesApi.helperRequirements({
          resourceId: resource.id,
          linkIndices: valid,
        });
        if (requirement.needsInstall === true && requirement.requiresHelper === true) {
          openHelperGate(requirement.requirements, () => void doKoujouInstall(resource, valid));
          return;
        }
        await doKoujouInstall(resource, valid);
      } catch (raw) {
        // LAUNCHER_NETDISK_UNSUPPORTED 等：走既有玩家错误面，详情保持打开可改选/重试。
        reportFrom(raw);
      } finally {
        installInflightRef.current.delete(resource.id);
      }
    },
    [instanceId, doKoujouInstall],
  );

  const doKoujouManualInstall = useCallback(
    async (resource: KoujouResource, indices: number[]) => {
      try {
        await koujouApi.manual(instanceId, resource.id, indices);
        await refreshTasks();
      } catch (raw) {
        reportFrom(raw);
      }
    },
    [instanceId],
  );

  /** 手动安装入口：和自动安装同走助手门控，但只准备文件、不改游戏目录。 */
  const installKoujouManual = useCallback(
    async (resource: KoujouResource, indices: number[]) => {
      const valid = [...new Set(indices)]
        .filter((i) => Number.isInteger(i) && i >= 0 && i < resource.links.length)
        .slice(0, BATCH_SIZE)
        .sort((a, b) => a - b);
      if (valid.length === 0) return;
      const key = `manual:${resource.id}`;
      if (installInflightRef.current.has(key)) return;
      const current = pickKoujouTask(tasksRef.current, instanceId, resource.id);
      if (current && (current.state === 'queued' || current.state === 'running')) return;
      installInflightRef.current.add(key);
      try {
        const requirement = await sourcesApi.helperRequirements({
          resourceId: resource.id,
          linkIndices: valid,
        });
        if (requirement.needsInstall === true && requirement.requiresHelper === true) {
          openHelperGate(requirement.requirements, () => void doKoujouManualInstall(resource, valid));
          return;
        }
        await doKoujouManualInstall(resource, valid);
      } catch (raw) {
        reportFrom(raw);
      } finally {
        installInflightRef.current.delete(key);
      }
    },
    [instanceId, doKoujouManualInstall],
  );

  const openKoujouManual = useCallback(
    async (resourceId: string) => {
      try {
        await koujouApi.openManual(instanceId, resourceId);
      } catch (raw) {
        reportFrom(raw);
      }
    },
    [instanceId],
  );

  /** 卡片主按钮：把全部可自动下载的链接按序交给后端，第一条不通/被拦截时自动回退下一条。 */
  const installCard = useCallback(
    (resource: KoujouResource) => {
      const indices = autoIndices(resource);
      if (indices.length === 0) return;
      void installKoujou(resource, indices);
    },
    [installKoujou],
  );

  const cancelKoujouTask = useCallback(async (taskId: string) => {
    try {
      await taskApi.cancel(taskId);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    }
  }, []);

  /** 直接重放一个口上任务（门控通过后的续跑动作）；错误自己上报，不能静默丢在门控回调里。 */
  const replayKoujouTask = useCallback(async (taskId: string) => {
    const key = `replay:${taskId}`;
    if (installInflightRef.current.has(key)) return;
    installInflightRef.current.add(key);
    try {
      await taskApi.retry(taskId);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      installInflightRef.current.delete(key);
    }
  }, []);

  const retryKoujouTask = useCallback(
    async (taskId: string) => {
      const key = `retry:${taskId}`;
      if (installInflightRef.current.has(key)) return;
      installInflightRef.current.add(key);
      try {
        // 运行中因助手失效/版本不符失败的任务：重试前先过同一助手门控，避免原样再失败一次。
        const task = tasksRef.current.find((item) => item.id === taskId);
        if (task && isHelperError(task.error?.code) && task.koujouIntent) {
          const requirement = await sourcesApi.helperRequirements({
            resourceId: task.koujouIntent.resourceId,
            linkIndices: task.koujouIntent.linkIndices,
            includeFallbackCandidates: true,
          });
          if (requirement.needsInstall === true && requirement.requiresHelper === true) {
            gatedTaskRef.current.add(taskId);
            openHelperGate(requirement.requirements, () => replayKoujouTask(taskId));
            return;
          }
        }
        await taskApi.retry(taskId);
        await refreshTasks();
      } catch (raw) {
        reportFrom(raw);
      } finally {
        installInflightRef.current.delete(key);
      }
    },
    [replayKoujouTask],
  );

  // 运行中因助手失效/版本不符失败：自动弹一次门控，助手就绪后自动重放该任务。
  // 不用 effect cleanup 取消在途预检：任务进度事件会让依赖里的 tasks 每秒变十次，
  // 按 cleanup 取消会把请求反复掐掉、或让失败任务永远停在"已标记门控但没弹窗"。
  useEffect(() => {
    if (!open) return;
    const failed = tasks.find((task) =>
      task.kind === 'koujou-install' &&
      task.instanceId === instanceId &&
      task.state === 'failed' &&
      isHelperError(task.error?.code) &&
      task.koujouIntent !== null &&
      task.koujouIntent !== undefined &&
      !gatedTaskRef.current.has(task.id),
    );
    if (!failed || !failed.koujouIntent) return;
    const taskId = failed.id;
    const intent = failed.koujouIntent;
    gatedTaskRef.current.add(taskId);
    void sourcesApi
      .helperRequirements({
        resourceId: intent.resourceId,
        linkIndices: intent.linkIndices,
        includeFallbackCandidates: true,
      })
      .then((requirement) => {
        if (
          !panelMountedRef.current ||
          !panelOpenRef.current ||
          panelInstanceRef.current !== instanceId
        ) {
          gatedTaskRef.current.delete(taskId);
          return;
        }
        if (requirement.needsInstall === true && requirement.requiresHelper === true) {
          openHelperGate(requirement.requirements, () => replayKoujouTask(taskId));
        }
      })
      .catch(() => {
        gatedTaskRef.current.delete(taskId);
      });
  }, [open, tasks, instanceId, replayKoujouTask]);

  const feedbackTargetMap = useMemo(() => {
    const map = new Map<string, KoujouFeedbackTargetState>();
    feedback?.targets.forEach((target) => map.set(target.targetKey, target));
    return map;
  }, [feedback]);

  const feedbackLabelMap = useMemo(
    () => buildTagLabelMap(feedback?.schema ?? null),
    [feedback],
  );

  const cardTopTags = useMemo(() => {
    const map = new Map<string, CardTopTag[]>();
    resources.forEach((resource) => {
      const target = feedbackTargetMap.get(resource.id);
      if (!target) return;
      const top = target.tags
        .filter((tag) => tag.n > 0)
        .map((tag) => ({ id: tag.id, label: feedbackLabelMap.get(tag.id) ?? '', n: tag.n }))
        .filter((tag) => tag.label)
        .sort((left, right) => right.n - left.n);
      if (top.length > 0) map.set(resource.id, top);
    });
    return map;
  }, [resources, feedbackTargetMap, feedbackLabelMap]);

  const patchFeedbackTarget = useCallback(
    (targetKey: string, patch: (target: KoujouFeedbackTargetState) => KoujouFeedbackTargetState) => {
      setFeedback((prev) => {
        if (!prev) return prev;
        const exists = prev.targets.some((target) => target.targetKey === targetKey);
        const base: KoujouFeedbackTargetState = {
          targetKey,
          selectedTagIds: [],
          tags: [],
          reviewTotal: 0,
          reviews: [],
          localReviews: [],
        };
        const targets = exists
          ? prev.targets.map((target) => (target.targetKey === targetKey ? patch(target) : target))
          : [...prev.targets, patch(base)];
        return { ...prev, targets };
      });
    },
    [],
  );

  const setFeedbackTags = useCallback(
    async (targetKey: string, tagIds: string[]) => {
      // 序号防乱序：同 target 只接受最新请求的回包；旧请求后到直接丢弃，不覆盖新选择。
      const seq = (tagSeqRef.current.get(targetKey) ?? 0) + 1;
      tagSeqRef.current.set(targetKey, seq);
      const prevSelected =
        tagSelectedRef.current.get(targetKey) ??
        feedbackRef.current?.targets.find((target) => target.targetKey === targetKey)
          ?.selectedTagIds ??
        [];
      tagSnapshotRef.current.set(targetKey, prevSelected);
      tagSelectedRef.current.set(targetKey, tagIds);
      tagOptimisticRef.current.set(targetKey, tagIds);
      tagInflightRef.current.add(targetKey);
      // 先乐观更新本机选中态，后端返回后覆盖；失败回滚到请求前快照。
      patchFeedbackTarget(targetKey, (target) => ({ ...target, selectedTagIds: tagIds }));
      try {
        const updated = await koujouApi.feedbackSetTags(instanceId, targetKey, tagIds);
        if (tagSeqRef.current.get(targetKey) !== seq) return;
        tagOptimisticRef.current.delete(targetKey);
        tagSelectedRef.current.set(targetKey, updated.selectedTagIds);
        setFeedback((prev) => (prev ? upsertFeedbackTarget(prev, updated) : prev));
      } catch {
        // 新请求已接管时不回滚：旧失败不能把最新选择打回旧快照。
        if (tagSeqRef.current.get(targetKey) !== seq) return;
        const snapshot = tagSnapshotRef.current.get(targetKey) ?? [];
        tagOptimisticRef.current.delete(targetKey);
        tagSelectedRef.current.set(targetKey, snapshot);
        patchFeedbackTarget(targetKey, (target) => ({ ...target, selectedTagIds: snapshot }));
        throw new Error('feedback set tags failed');
      } finally {
        if (tagSeqRef.current.get(targetKey) === seq) tagInflightRef.current.delete(targetKey);
      }
    },
    [instanceId, patchFeedbackTarget],
  );

  const addCustomTag = useCallback(
    async (label: string) => {
      const schema = await koujouApi.feedbackAddCustomTag(instanceId, label);
      setFeedback((prev) => (prev ? { ...prev, schema } : prev));
      return schema;
    },
    [instanceId],
  );

  const deleteCustomTag = useCallback(
    async (tagId: string) => {
      const schema = await koujouApi.feedbackDeleteCustomTag(instanceId, tagId);
      setFeedback((prev) =>
        prev
          ? {
              ...prev,
              schema,
              targets: prev.targets.map((target) => ({
                ...target,
                selectedTagIds: target.selectedTagIds.filter((id) => id !== tagId),
              })),
            }
          : prev,
      );
      for (const key of [...tagSelectedRef.current.keys()]) {
        const ids = tagSelectedRef.current.get(key) ?? [];
        tagSelectedRef.current.set(
          key,
          ids.filter((id) => id !== tagId),
        );
      }
      for (const key of [...tagOptimisticRef.current.keys()]) {
        const ids = tagOptimisticRef.current.get(key) ?? [];
        tagOptimisticRef.current.set(
          key,
          ids.filter((id) => id !== tagId),
        );
      }
      return schema;
    },
    [instanceId],
  );

  // 标签点击基于 ref 中最新选择计算 next：同一 tick 内连点也能累加，不依赖闭包旧 state。
  const toggleFeedbackTag = useCallback(
    async (targetKey: string, tag: KoujouFeedbackTagDef) => {
      const validIds = new Set(
        (feedbackRef.current?.schema?.categories ?? [])
          .flatMap((category) => category.tags)
          .filter((item) => !item.retired)
          .map((item) => item.id),
      );
      const current =
        tagSelectedRef.current.get(targetKey) ??
        feedbackRef.current?.targets.find((target) => target.targetKey === targetKey)
          ?.selectedTagIds ??
        [];
      let next: string[];
      if (tag.mode === 'single') {
        // 单选：再点已选项 = 取消选择，不能把玩家锁死在某一票上。
        if (current.includes(tag.id)) {
          next = current.filter((id) => id !== tag.id);
        } else {
          const sameGroup = new Set(
            (feedbackRef.current?.schema?.categories ?? [])
              .flatMap((category) => category.tags)
              .filter((item) => !item.retired && item.group === tag.group && item.mode === 'single')
              .map((item) => item.id),
          );
          next = [...current.filter((id) => !sameGroup.has(id)), tag.id];
        }
      } else {
        next = current.includes(tag.id)
          ? current.filter((id) => id !== tag.id)
          : [...current, tag.id];
      }
      next = next.filter((id) => validIds.has(id));
      await setFeedbackTags(targetKey, next);
    },
    [setFeedbackTags],
  );

  const submitReview = useCallback(
    async (targetKey: string, body: string, clientReviewId?: string) => {
      // 同 target 在途防重：提交/重试进行中不重复入队。
      if (submitInflightRef.current.has(targetKey)) return;
      const seq = (submitSeqRef.current.get(targetKey) ?? 0) + 1;
      submitSeqRef.current.set(targetKey, seq);
      submitInflightRef.current.add(targetKey);
      // 重试沿用失败项 id（后端按 clientReviewId 幂等）；新提交用原生 UUID。
      const tempId = clientReviewId ?? createClientReviewId();
      const now = Date.now();
      const optimistic: KoujouFeedbackLocalReview = {
        id: tempId,
        targetKey,
        body,
        status: 'pending',
        createdAt: now,
        updatedAt: now,
        failCount: 0,
      };
      patchFeedbackTarget(targetKey, (target) => ({
        ...target,
        localReviews: [...target.localReviews.filter((review) => review.id !== tempId), optimistic],
      }));
      try {
        const saved = await koujouApi.feedbackSubmitReview(instanceId, targetKey, body, tempId);
        if (submitSeqRef.current.get(targetKey) !== seq) return;
        setFeedback((prev) => (prev ? replaceLocalReview(prev, targetKey, tempId, saved) : prev));
      } catch {
        if (submitSeqRef.current.get(targetKey) !== seq) return;
        patchFeedbackTarget(targetKey, (target) => ({
          ...target,
          localReviews: target.localReviews.map((review) =>
            review.id === tempId
              ? { ...review, status: 'failed' as const, failCount: review.failCount + 1, updatedAt: Date.now() }
              : review,
          ),
        }));
        throw new Error('feedback submit review failed');
      } finally {
        if (submitSeqRef.current.get(targetKey) === seq) submitInflightRef.current.delete(targetKey);
      }
    },
    [instanceId, patchFeedbackTarget],
  );

  const editReview = useCallback(
    async (reviewId: string, body: string) => {
      const seq = (editSeqRef.current.get(reviewId) ?? 0) + 1;
      editSeqRef.current.set(reviewId, seq);
      const snapshot = findLocalReview(feedbackRef.current, reviewId);
      const oldBody = snapshot?.body ?? '';
      const oldStatus = snapshot?.status ?? 'pending';
      // 乐观退回待审核：编辑已公开评价后旧正文立即从本机视图摘掉。
      setFeedback((prev) =>
        prev
          ? {
              ...prev,
              targets: prev.targets.map((target) => ({
                ...target,
                localReviews: target.localReviews.map((review) =>
                  review.id === reviewId
                    ? { ...review, body, status: 'pending' as const, updatedAt: Date.now() }
                    : review,
                ),
              })),
            }
          : prev,
      );
      try {
        const saved = await koujouApi.feedbackEditReview(instanceId, reviewId, body);
        if (editSeqRef.current.get(reviewId) !== seq) return;
        setFeedback((prev) => (prev ? replaceLocalReviewById(prev, saved) : prev));
      } catch {
        if (editSeqRef.current.get(reviewId) !== seq) return;
        setFeedback((prev) =>
          prev
            ? restoreLocalReview(prev, reviewId, {
                body: oldBody,
                status: oldStatus,
                updatedAt: Date.now(),
              })
            : prev,
        );
        throw new Error('feedback edit review failed');
      }
    },
    [instanceId],
  );

  const deleteReview = useCallback(
    async (reviewId: string) => {
      const seq = (deleteSeqRef.current.get(reviewId) ?? 0) + 1;
      deleteSeqRef.current.set(reviewId, seq);
      const snapshot = findLocalReview(feedbackRef.current, reviewId);
      const oldBody = snapshot?.body ?? '';
      const oldStatus = snapshot?.status ?? 'pending';
      setFeedback((prev) =>
        prev
          ? {
              ...prev,
              targets: prev.targets.map((target) => ({
                ...target,
                localReviews: target.localReviews.map((review) =>
                  review.id === reviewId
                    ? { ...review, status: 'deleted' as const, updatedAt: Date.now() }
                    : review,
                ),
              })),
            }
          : prev,
      );
      try {
        const saved = await koujouApi.feedbackDeleteReview(instanceId, reviewId);
        if (deleteSeqRef.current.get(reviewId) !== seq) return;
        setFeedback((prev) => (prev ? replaceLocalReviewById(prev, saved) : prev));
      } catch {
        if (deleteSeqRef.current.get(reviewId) !== seq) return;
        setFeedback((prev) =>
          prev
            ? restoreLocalReview(prev, reviewId, {
                body: oldBody,
                status: oldStatus,
                updatedAt: Date.now(),
              })
            : prev,
        );
        throw new Error('feedback delete review failed');
      }
    },
    [instanceId],
  );

  const reportReview = useCallback(
    async (reviewId: string, reason: string) => {
      const result = await koujouApi.feedbackReportReview(instanceId, reviewId, reason);
      return result.reported;
    },
    [instanceId],
  );

  const detail = detailId ? resources.find((item) => item.id === detailId) ?? null : null;
  const tagItem = tagItemId ? resources.find((item) => item.id === tagItemId) ?? null : null;
  const reviewItem = reviewDialog
    ? resources.find((item) => item.id === reviewDialog.itemId) ?? null
    : null;
  const canWrite = feedback?.supported === true && feedback.enabled === true;
  const sourceLabel =
    source === 'remote' ? copy.sourceRemote : source === 'cache' ? copy.sourceCache : copy.sourceBundled;
  const sourceMeta = generatedAt
    ? f(copy.sourceMeta, { source: sourceLabel, time: formatTime(generatedAt) })
    : sourceLabel;

  if (!supported) return null;

  if (!loaded && !failed) {
    return (
      <section className="lib-res-section" aria-label={copy.title}>
        <div className="lib-res-loading">{copy.loading}</div>
      </section>
    );
  }

  if (!loaded && failed) {
    return (
      <section className="lib-res-section" aria-label={copy.title}>
        <div className="lib-inline-error" role="alert">
          <span>{copy.failed}</span>
          <button type="button" className="button tiny ghost" onClick={() => void load(false)}>
            {appCopy.actions.retry}
          </button>
        </div>
      </section>
    );
  }

  // 口上资源只对蛇版 eraTW 开放：其它游戏整块不出现，不占一行「不支持」。
  if (loaded && !supported) return null;

  return (
    <section className="lib-res-section" aria-label={copy.title}>
      <div className="lib-res-section-head">
        <h3 className="lib-sub-title">{copy.title}</h3>
        <span className="muted">
          {sourceMeta}
          {stale ? ` · ${copy.stale}` : ''}
        </span>
        <span className="lib-res-count">{f(copy.count, { count: visible.length })}</span>
        <button
          type="button"
          className={`lib-res-collapse${resOpen ? ' is-open' : ''}`}
          aria-expanded={resOpen}
          aria-controls={resBodyId}
          onClick={() => setResOpen((value) => !value)}
        >
          <span>{resOpen ? copy.collapse : copy.expand}</span>
          <IconChevron size={14} />
        </button>
      </div>
      <div
        id={resBodyId}
        className={`lib-res-body${resOpen ? ' is-open' : ''}`}
        aria-hidden={!resOpen}
        inert={!resOpen}
      >
        <div className="lib-res-body-inner">
          {failed && (
            <div className="lib-inline-error" role="alert">
              <span>{copy.failed}</span>
              <button type="button" className="button tiny ghost" onClick={() => void load(false)}>
                {appCopy.actions.retry}
              </button>
            </div>
          )}
          {feedbackError && (
            <div className="lib-inline-error" role="alert">
              <span>{copy.feedback.loadFailed}</span>
              <button
                type="button"
                className="button tiny ghost"
                onClick={() => void loadFeedback(true)}
              >
                {appCopy.actions.retry}
              </button>
            </div>
          )}
          <div className="lib-res-tools">
            <input
              className="install-search lib-res-search"
              placeholder={copy.searchPlaceholder}
              aria-label={copy.searchLabel}
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
            <div className="segmented" role="group" aria-label={copy.filterLabel}>
              {(
                [
                  ['all', copy.filterAll],
                  ['kojo', copy.filterKojo],
                  ['patch', copy.filterPatch],
                ] as const
              ).map(([key, label]) => (
                <button
                  key={key}
                  type="button"
                  className={filter === key ? 'seg is-active' : 'seg'}
                  aria-pressed={filter === key}
                  onClick={() => setFilter(key)}
                >
                  {label}
                </button>
              ))}
            </div>
            <label className="lib-sort-wrap">
              <span className="muted">{copy.sortLabel}</span>
              <select
                className="lib-sort"
                aria-label={copy.sortLabel}
                value={sort}
                onChange={(event) => {
                  const next = event.target.value;
                  setSort(
                    next === 'name' || next === 'links' || next === 'updated' ? next : 'default',
                  );
                }}
              >
                <option value="default">{copy.sortDefault}</option>
                <option value="updated">{copy.sortUpdated}</option>
                <option value="name">{copy.sortName}</option>
                <option value="links">{copy.sortLinks}</option>
              </select>
            </label>
            <button
              type="button"
              className="button tiny ghost lib-res-refresh"
              disabled={refreshing}
              onClick={() => void load(true)}
            >
              {refreshing ? copy.refreshing : copy.refresh}
            </button>
            <div className="lib-view-switch" role="group" aria-label={copy.layoutList}>
              <button
                type="button"
                className={layout === 'list' ? 'is-active' : ''}
                aria-pressed={layout === 'list'}
                aria-label={copy.layoutList}
                data-tip={copy.layoutList}
                onClick={() => setLayout('list')}
              >
                <ListViewIcon />
              </button>
              <button
                type="button"
                className={layout === 'grid' ? 'is-active' : ''}
                aria-pressed={layout === 'grid'}
                aria-label={copy.layoutGrid}
                data-tip={copy.layoutGrid}
                onClick={() => setLayout('grid')}
              >
                <GridViewIcon />
              </button>
            </div>
          </div>

          {visible.length === 0 ? (
            <div className="lib-empty">
              <span>{resources.length === 0 ? copy.empty : copy.noMatch}</span>
              {resources.length > 0 && (
                <button type="button" className="button tiny ghost" onClick={resetFilters}>
                  {copy.showAll}
                </button>
              )}
            </div>
          ) : (
            <>
              <div
                ref={resScrollRef}
                className="lib-res-scroll"
                tabIndex={0}
                role="region"
                aria-label={f(copy.listLabel, {
                  shown: shown.length,
                  total: visible.length,
                })}
                onScroll={onResScroll}
              >
                <div className={layout === 'grid' ? 'lib-res-grid' : 'lib-res-list'}>
                  {shown.map((item) => (
                    <ResourceCard
                      key={item.id}
                      item={item}
                      topTags={cardTopTags.get(item.id) ?? EMPTY_TOP_TAGS}
                      canTag={canWrite}
                      task={koujouTaskByResource.get(item.id) ?? null}
                      onOpen={openDetail}
                      onOpenSource={openSource}
                      onOpenTags={openTags}
                      onInstall={installCard}
                      onCancelTask={cancelKoujouTask}
                      onRetryTask={retryKoujouTask}
                      onOpenManual={(resource) => void openKoujouManual(resource.id)}
                    />
                  ))}
                </div>
                <div
                  className={`lib-res-more${loadingMore ? ' is-loading' : ''}`}
                  role="status"
                  aria-live="polite"
                >
                  {loadingMore ? (
                    <>
                      <span className="lib-res-spinner" aria-hidden="true" />
                      {copy.loadingMore}
                    </>
                  ) : hasMore ? (
                    f(copy.loadMore, { shown: shown.length, total: visible.length })
                  ) : (
                    f(copy.allLoaded, { count: visible.length })
                  )}
                </div>
              </div>
              <p className="install-note lib-res-note">{copy.note}</p>
            </>
          )}
        </div>
      </div>

      {detail && (
        <ResourceDetail
          key={detail.id}
          item={detail}
          copiedKey={copiedKey}
          onCopy={handleCopy}
          onClose={() => setDetailId(null)}
          feedback={feedback}
          feedbackError={feedbackError}
          targetMap={feedbackTargetMap}
          labelMap={feedbackLabelMap}
          onToggleLinkTag={toggleFeedbackTag}
          onOpenTag={() => setTagItemId(detail.id)}
          onStartWrite={() => setReviewDialog({ itemId: detail.id, mode: 'create' })}
          onStartEdit={(review) => setReviewDialog({ itemId: detail.id, mode: 'edit', review })}
          onRetryFeedback={() => void loadFeedback(true)}
          onSubmitReview={submitReview}
          onDeleteReview={deleteReview}
          onReportReview={reportReview}
          task={koujouTaskByResource.get(detail.id) ?? null}
          onInstall={(indices) => void installKoujou(detail, indices)}
          onCancelTask={cancelKoujouTask}
          onRetryTask={retryKoujouTask}
          onManualInstall={(indices) => void installKoujouManual(detail, indices)}
          onOpenManual={() => void openKoujouManual(detail.id)}
        />
      )}

      {tagItem && (
        <TagPickerDialog
          key={tagItem.id}
          itemName={tagItem.name}
          targetKey={tagItem.id}
          category={categoryForResource(feedback?.schema ?? null, tagItem)}
          target={feedbackTargetMap.get(tagItem.id)}
          enabled={canWrite}
          onClose={() => setTagItemId(null)}
          onSave={setFeedbackTags}
          onAddCustomTag={addCustomTag}
          onDeleteCustomTag={deleteCustomTag}
        />
      )}

      {reviewDialog && reviewItem && (
        <ReviewDialog
          key={`${reviewDialog.mode}:${reviewDialog.mode === 'edit' ? reviewDialog.review.id : reviewItem.id}`}
          title={
            reviewDialog.mode === 'edit'
              ? copy.feedback.editReviewTitle
              : copy.feedback.writeReviewTitle
          }
          subject={reviewItem.name}
          initialBody={
            reviewDialog.mode === 'edit'
              ? reviewDialog.review.body
              : reviewDrafts[reviewItem.id] ?? ''
          }
          note={
            reviewDialog.mode === 'edit'
              ? copy.feedback.editReviewNote
              : copy.feedback.reviewNotice
          }
          onChange={
            reviewDialog.mode === 'create'
              ? (value) =>
                  setReviewDrafts((prev) => ({ ...prev, [reviewItem.id]: value }))
              : undefined
          }
          onClose={() => setReviewDialog(null)}
          onSave={async (body) => {
            if (reviewDialog.mode === 'edit') {
              await editReview(reviewDialog.review.id, body);
            } else {
              await submitReview(reviewItem.id, body);
              setReviewDrafts((prev) => {
                if (!(reviewItem.id in prev)) return prev;
                const next = { ...prev };
                delete next[reviewItem.id];
                return next;
              });
            }
          }}
        />
      )}
    </section>
  );
}

export default memo(KoujouPanel);
