/**
 * 纯前端方案预览：不编译 Rust、不碰真数据，用 ?variant=a|b|c 在真实样式系统里
 * 搭出网盘资源接入在线安装的三套信息架构。截图走 `node tools/debug.mjs proto a`。
 */
import { StrictMode, useState, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import '../design/tokens.css';
import '../styles.css';
import '../design/motion.css';
import './proto.css';
import brand from '../assets/brand.png';
import { IconGear, IconLibrary, IconTasks, IconWorkshop } from '../components/icons';

type Variant = 'a' | 'b' | 'c';

const variant = (new URLSearchParams(location.search).get('variant') ?? 'a').toLowerCase() as Variant;
const theme = new URLSearchParams(location.search).get('theme');
const layoutParam = new URLSearchParams(location.search).get('layout');
const sortParam = new URLSearchParams(location.search).get('sort');
if (theme) document.documentElement.dataset.theme = theme;

const ADDONS = [
  { name: '灵梦 口上扩充', author: '白狐', size: '1.8 MB', day: '12-02', provider: '蓝奏云', installed: true },
  { name: '魔理沙 深夜口上', author: '雾雨茶会', size: '3.2 MB', day: '11-28', provider: '蓝奏云', installed: false },
  { name: '芙兰朵露 口上整合', author: 'Kaguya', size: '5.6 MB', day: '11-15', provider: '夸克网盘', installed: false },
  { name: '爱丽丝 口上扩充', author: '七色人偶', size: '2.4 MB', day: '10-30', provider: '蓝奏云', installed: false },
  { name: '幽幽子 口上', author: '白玉楼', size: '4.1 MB', day: '10-12', provider: '蓝奏云', installed: false },
  { name: '妖梦 口上扩充', author: '半灵', size: '3.7 MB', day: '11-08', provider: '夸克网盘', installed: false },
  { name: '咲夜 口上', author: '红魔馆', size: '2.0 MB', day: '09-21', provider: '百度网盘', installed: false },
];

type Resource = {
  name: string;
  /** 资源作者：平台 + 昵称，展示时分开渲染成醒目徽标。 */
  platform: string;
  author: string;
  size: string;
  day: string;
  provider: string;
  providerDown?: boolean;
  integrated?: boolean;
  lifecycle?: 'enabled' | 'disabled';
  applies: string[];
  intro: string;
  reason: string;
  lines: string;
  avoid: string[];
  tags: string[];
};

/** 口上资源夹具：字段覆盖简介/推荐/适用版本/失效/避雷/玩法标签/有效行数/已整合。 */
const RESOURCES: Resource[] = [
  {
    name: '灵梦 口上扩充',
    platform: 'eratw吧',
    author: '白狐',
    size: '1.8 MB',
    day: '12-02',
    provider: '蓝奏云',
    lifecycle: 'enabled',
    applies: ['eraTW 画蛇添足', '蛇版 4.980+'],
    intro: '补全灵梦在神社的日常对话与夜间事件，新增 6 个可触发事件。',
    reason: '覆盖完整、与蛇版主线不冲突，社区反馈稳定。',
    lines: '1,240 行',
    avoid: [],
    tags: ['纯爱'],
  },
  {
    name: '魔理沙 深夜口上',
    platform: 'eratw吧',
    author: '雾雨茶会',
    size: '3.2 MB',
    day: '11-28',
    provider: '蓝奏云',
    lifecycle: 'disabled',
    applies: ['eraTW 画蛇添足', '蛇版 4.980+'],
    intro: '扩充魔理沙的深夜对话与约会事件，包含 3 条长线事件。',
    reason: '文本量大，角色性格贴近原作。',
    lines: '2,860 行',
    avoid: [],
    tags: ['纯爱', '时停'],
  },
  {
    name: '芙兰朵露 口上整合',
    platform: 'eratw吧',
    author: 'Kaguya',
    size: '5.6 MB',
    day: '11-15',
    provider: '夸克网盘',
    applies: ['eraTW 画蛇添足', '蛇版 4.980+'],
    intro: '整合多份芙兰口上并补完红魔馆地下相关剧情，新增地下探索事件、与姐姐互动的夜间对话、若干结局分支以及联动道具，剧情覆盖从初次相遇到地下室终章的全过程。',
    reason: '省去逐份安装，已适配蛇版最新目录结构，作者持续维护并修复旧版中的事件重复触发问题。',
    lines: '4,120 行',
    avoid: ['角色 OOC', '重口'],
    tags: ['NTR', '猎奇'],
  },
  {
    name: '幽幽子 口上',
    platform: 'eratw吧',
    author: '白玉楼',
    size: '4.1 MB',
    day: '10-12',
    provider: '蓝奏云',
    integrated: true,
    applies: ['eraTW 画蛇添足', '蛇版 4.980+'],
    intro: '冥界相关口上，已随蛇版 4.980 本体整合。',
    reason: '无需单独安装，本体已包含。',
    lines: '1,760 行',
    avoid: [],
    tags: ['纯爱'],
  },
  {
    name: '妖梦 口上扩充',
    platform: 'eratw吧',
    author: '半灵',
    size: '3.7 MB',
    day: '11-08',
    provider: '夸克网盘',
    applies: ['eraTW 画蛇添足', '蛇版 4.980+'],
    intro: '补充妖梦的修行与巡逻事件，含 2 个结局分支。',
    reason: '与蛇版西行寺线衔接自然。',
    lines: '1,510 行',
    avoid: [],
    tags: ['时停'],
  },
  {
    name: '咲夜 口上',
    platform: 'eratw吧',
    author: '红魔馆',
    size: '2.0 MB',
    day: '09-21',
    provider: '百度网盘',
    providerDown: true,
    applies: ['eraTW 画蛇添足', '蛇版 4.980+'],
    intro: '红魔馆女仆日常口上，早期社区移植版。',
    reason: '早期高质量口上之一，文本细腻。',
    lines: '980 行',
    avoid: ['NTR'],
    tags: [],
  },
];

/** 演示顺序：已安装、已整合、已失效放在首屏，方便一屏看全各状态标签。 */
const ORDERED_RESOURCES = [
  RESOURCES[0],
  RESOURCES[3],
  RESOURCES[5],
  RESOURCES[1],
  RESOURCES[2],
  RESOURCES[4],
];

function Shell({
  route,
  title,
  children,
}: {
  route: 'library' | 'workshop' | 'instance';
  title: string;
  children: ReactNode;
}) {
  return (
    <div className="shell">
      <nav className="rail" aria-label="Baka Launcher">
        <div className="brand">
          <img src={brand} alt="" width={32} height={32} draggable={false} />
        </div>
        <button className={route === 'library' ? 'rail-item is-active' : 'rail-item'} aria-label="库">
          <IconLibrary />
        </button>
        <button className={route === 'workshop' ? 'rail-item is-active' : 'rail-item'} aria-label="工坊">
          <IconWorkshop />
        </button>
        <button className="rail-item" aria-label="任务">
          <IconTasks />
        </button>
        <div className="rail-tail">
          <button className="rail-item" aria-label="设置">
            <IconGear />
          </button>
        </div>
      </nav>
      <div className="body">
        <header className="topbar">
          <span className="topbar-title">{title}</span>
          <div className="topbar-tail">
            <div className="win-controls" aria-hidden="true">
              <span className="win-btn is-min" />
              <span className="win-btn is-max" />
              <span className="win-btn is-close" />
            </div>
          </div>
        </header>
        <main className="stage">
          <div className="view">{children}</div>
        </main>
      </div>
    </div>
  );
}

function ProviderPill({ name, down }: { name: string; down?: boolean }) {
  return (
    <span
      className={`proto-provider is-${name === '蓝奏云' ? 'lanzou' : name === '夸克网盘' ? 'quark' : 'baidu'}${down ? ' is-down' : ''}`}
    >
      {down ? `${name} · 已失效` : name}
    </span>
  );
}

function LibraryBackdrop() {
  return (
    <div className="proto-backdrop" aria-hidden="true">
      <div className="view-head">
        <h1 className="proto-page-title">库</h1>
      </div>
      <div className="proto-ghost-row" />
      <div className="proto-ghost-row" />
      <div className="proto-ghost-row" />
    </div>
  );
}

/** 方案 A：在线安装清单内嵌「口上资源」多选 + 来源切换。 */
function SchemeA() {
  return (
    <Shell route="library" title="库">
      <LibraryBackdrop />
      <div className="overlay">
        <div className="dialog wide install-dialog proto-a">
          <div className="install-head">
            <h2>在线安装</h2>
            <span className="proto-tag">方案 A · 合流进清单</span>
            <button className="button ghost tiny" type="button">
              关闭
            </button>
          </div>
          <div className="search-wrap">
            <input className="install-search" placeholder="搜索游戏、口上资源" readOnly />
          </div>
          <div className="install-tools">
            <div className="segmented">
              <button className="seg is-active" type="button">全部时间</button>
              <button className="seg" type="button">近一年</button>
              <button className="seg" type="button">近三个月</button>
            </div>
            <div className="segmented">
              <button className="seg is-active" type="button">最近更新</button>
              <button className="seg" type="button">名称</button>
            </div>
          </div>

          <ul className="install-list">
            <li>
              <button className="install-row is-group" type="button">
                <span className="install-title">
                  <span className="install-name">eraTW 画蛇添足</span>
                  <span className="lang-pill is-zhMost"><i />简中 · 补丁</span>
                </span>
                <span className="install-badge">2 个版本</span>
                <span className="install-meta">更新于 2026-12-15 · 1.2 GB</span>
              </button>
              <div className="install-variants">
                <button className="install-variant" type="button">
                  <span className="install-title">蛇版 · 全量素材</span>
                  <span className="install-meta">1.2 GB · 蓝奏云</span>
                </button>
                <button className="install-variant is-chosen" type="button">
                  <span className="install-title">蛇版 · 轻量立绘</span>
                  <span className="install-meta">320 MB · 蓝奏云</span>
                </button>
              </div>
            </li>
            <li>
              <button className="install-row" type="button">
                <span className="install-title">
                  <span className="install-name">eraTohoK</span>
                  <span className="lang-pill is-zhFull"><i />简中</span>
                  <span className="proto-net-pill">网盘</span>
                </span>
                <span className="install-meta">更新于 2025-08-21 · 480 MB</span>
              </button>
            </li>
          </ul>

          <div className="proto-addons">
            <div className="proto-addons-head">
              <span className="channel-label">口上资源</span>
              <span className="muted">仅适用于 eraTW 画蛇添足 · 蛇版</span>
              <span className="channel-report install-note">已选 2 个 · 约 5.0 MB</span>
            </div>
            <div className="proto-addon-grid">
              {ADDONS.slice(0, 4).map((item, index) => (
                <label className={`proto-addon${index < 2 ? ' is-chosen' : ''}`}>
                  <input type="checkbox" defaultChecked={index < 2} readOnly />
                  <span className="proto-addon-body">
                    <span className="proto-addon-name">{item.name}</span>
                    <span className="proto-addon-meta">
                      {item.author} · {item.size} · {item.day}
                    </span>
                  </span>
                  <ProviderPill name={item.provider} />
                </label>
              ))}
            </div>
          </div>

          <div className="install-foot">
            <span className="install-note">口上资源会并入本次安装，不改动游戏本体。</span>
            <div className="install-actions">
              <button className="button ghost" type="button">取消</button>
              <button className="button primary" type="button">开始安装（本体 + 2 个口上）</button>
            </div>
          </div>
        </div>
      </div>
    </Shell>
  );
}

/** 方案 B：在线安装改为两步，第 2 步附加上口上资源（可跳过）。 */
function SchemeB() {
  return (
    <Shell route="library" title="库">
      <LibraryBackdrop />
      <div className="overlay">
        <div className="dialog wide install-dialog proto-b">
          <div className="install-head">
            <div className="proto-steps">
              <span className="proto-step is-done">1 选择本体</span>
              <span className="proto-step-sep">›</span>
              <span className="proto-step is-active">2 附加内容</span>
            </div>
            <h2>在线安装</h2>
            <span className="proto-tag">方案 B · 两步安装</span>
            <button className="button ghost tiny" type="button">关闭</button>
          </div>

          <div className="proto-summary">
            <div>
              <div className="proto-summary-name">eraTW 画蛇添足 <span className="lang-pill is-zhMost"><i />简中 · 补丁</span></div>
              <div className="proto-summary-meta">蛇版 · 轻量立绘 · 更新于 2026-12-15 · 320 MB</div>
            </div>
            <button className="button ghost tiny" type="button">更换游戏</button>
          </div>

          <div className="proto-addons">
            <div className="proto-addons-head">
              <span className="channel-label">附加口上资源</span>
              <span className="muted">可选，装好后也能在实例里继续添加</span>
              <span className="channel-report install-note">已选 2 个 · 约 5.0 MB</span>
            </div>
            <div className="proto-addon-list">
              {ADDONS.map((item, index) => (
                <label className={`proto-addon-row${index < 2 ? ' is-chosen' : ''}`}>
                  <input type="checkbox" defaultChecked={index < 2} readOnly />
                  <span className="proto-addon-body">
                    <span className="proto-addon-name">{item.name}</span>
                    <span className="proto-addon-meta">
                      {item.author} · {item.size} · 更新于 2026-{item.day}
                    </span>
                  </span>
                  <ProviderPill name={item.provider} />
                </label>
              ))}
            </div>
          </div>

          <div className="install-foot">
            <span className="install-note">「夸克网盘」与「百度网盘」需先在「设置 · 网盘」连接账号。</span>
            <div className="install-actions">
              <button className="button ghost" type="button">上一步</button>
              <button className="button primary" type="button">开始安装（含 2 个口上）</button>
            </div>
          </div>
        </div>
      </div>
    </Shell>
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

/** 作者徽标：头像首字 + 平台 + 昵称，给整理和搬运口上的同好留一个干净的署名位。 */
function AuthorTag({ item }: { item: Resource }) {
  return (
    <span className="proto-author" title={`来自 ${item.platform} · ${item.author}`}>
      <span className="proto-author-avatar" aria-hidden="true">{item.author.slice(0, 1)}</span>
      <span className="proto-author-platform">{item.platform}</span>
      <span className="proto-author-sep">·</span>
      <span className="proto-author-name">{item.author}</span>
    </span>
  );
}

/** 状态标签只出现一次：启用状态、整合提示、网盘失效互不重复。 */
function StateFlags({ item }: { item: Resource }) {
  return (
    <>
      {item.lifecycle === 'enabled' && <span className="proto-flag is-enabled">已启用</span>}
      {item.lifecycle === 'disabled' && <span className="proto-flag is-disabled">已禁用</span>}
      {item.integrated && <span className="proto-flag is-integrated">已整合进本体</span>}
      {item.providerDown && <span className="proto-flag is-down">网盘已失效</span>}
    </>
  );
}

function ResourceCard({
  item,
  onOpen,
  onInstall,
  onToggle,
  onUninstall,
}: {
  item: Resource;
  onOpen: (item: Resource) => void;
  onInstall: (item: Resource) => void;
  onToggle: (item: Resource) => void;
  onUninstall: (item: Resource) => void;
}) {
  const installed = item.lifecycle === 'enabled' || item.lifecycle === 'disabled';
  const stop = (event: { stopPropagation: () => void }) => event.stopPropagation();
  return (
    <article
      className="proto-res-card is-clickable"
      role="button"
      tabIndex={0}
      aria-label={`查看「${item.name}」详情`}
      onClick={() => onOpen(item)}
      onKeyDown={(event) => {
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault();
          onOpen(item);
        }
      }}
    >
      <div className="proto-res-main">
        <div className="proto-res-head">
          <span className="proto-addon-name">{item.name}</span>
          <AuthorTag item={item} />
          <StateFlags item={item} />
        </div>
        <div className="proto-res-applies">
          {item.applies.map((value, index) => (
            <span className="proto-ver" key={value}>
              {index > 0 && <span className="proto-ver-sep">·</span>}
              {value}
            </span>
          ))}
        </div>
        <p className="proto-res-intro">{item.intro}</p>
        <p className="proto-res-reason">
          <span className="proto-res-reason-label">推荐</span>
          {item.reason}
        </p>
        {(item.tags.length > 0 || item.avoid.length > 0) && (
          <div className="proto-res-tags">
            {item.tags.map((tag) => (
              <span className="proto-chip" key={tag}>{tag}</span>
            ))}
            {item.avoid.map((tag) => (
              <span className="proto-chip is-avoid" key={tag}>避雷 · {tag}</span>
            ))}
          </div>
        )}
      </div>
      <div className="proto-res-side">
        <div className="proto-res-meta">
          <span>{item.size}</span>
          <span>有效文本 {item.lines}</span>
          <span>更新于 2026-{item.day}</span>
        </div>
        <div className="proto-res-act">
          <ProviderPill name={item.provider} down={item.providerDown} />
          {installed ? (
            <>
              <button
                className="button compact ghost"
                type="button"
                onClick={(event) => {
                  stop(event);
                  onToggle(item);
                }}
              >
                {item.lifecycle === 'enabled' ? '禁用' : '启用'}
              </button>
              <button
                className="button compact danger"
                type="button"
                onClick={(event) => {
                  stop(event);
                  onUninstall(item);
                }}
              >
                卸载
              </button>
            </>
          ) : item.providerDown ? (
            <span className="proto-res-blocked">链接已失效</span>
          ) : (
            <button
              className="button compact"
              type="button"
              onClick={(event) => {
                stop(event);
                onInstall(item);
              }}
            >
              {item.integrated ? '仍要安装' : '安装'}
            </button>
          )}
        </div>
      </div>
    </article>
  );
}

function ResourceDetail({
  item,
  onClose,
  onInstall,
  onToggle,
  onUninstall,
}: {
  item: Resource;
  onClose: () => void;
  onInstall: (item: Resource) => void;
  onToggle: (item: Resource) => void;
  onUninstall: (item: Resource) => void;
}) {
  const installed = item.lifecycle === 'enabled' || item.lifecycle === 'disabled';
  return (
    <div
      className="overlay"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="dialog proto-detail-dialog" role="dialog" aria-modal="true" aria-label={item.name}>
        <div className="install-head">
          <h2>{item.name}</h2>
          <AuthorTag item={item} />
          <button className="button ghost tiny" type="button" onClick={onClose}>关闭</button>
        </div>
        <div className="proto-detail-sub">
          <span>
            {item.applies.map((value, index) => (
              <span key={value}>
                {index > 0 && <span className="proto-ver-sep">·</span>}
                {value}
              </span>
            ))}
          </span>
          <StateFlags item={item} />
        </div>
        {item.integrated && (
          <p className="proto-warn">可能已随本体整合，重复安装会覆盖同名文件。</p>
        )}
        <p className="proto-detail-text">{item.intro}</p>
        <p className="proto-detail-text is-muted">
          <span className="proto-res-reason-label">推荐</span>
          {item.reason}
        </p>
        {(item.tags.length > 0 || item.avoid.length > 0) && (
          <p className="proto-detail-tags">
            {[...item.tags, ...item.avoid.map((tag) => `避雷 · ${tag}`)].join(' / ')}
          </p>
        )}
        <p className="proto-detail-meta">
          <span>{item.size}</span>
          <span>{item.lines}</span>
          <span>更新于 2026-{item.day}</span>
          <ProviderPill name={item.provider} down={item.providerDown} />
        </p>
        <div className="proto-detail-actions">
          {installed ? (
            <>
              <button
                className="button ghost danger"
                type="button"
                onClick={() => onUninstall(item)}
              >
                卸载
              </button>
              <button className="button primary" type="button" onClick={() => onToggle(item)}>
                {item.lifecycle === 'enabled' ? '禁用' : '启用'}
              </button>
            </>
          ) : item.providerDown ? (
            <button className="button primary" type="button" disabled>链接已失效</button>
          ) : (
            <button className="button primary" type="button" onClick={() => onInstall(item)}>
              {item.integrated ? '仍要安装' : '安装'}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}

type FilterKey = 'all' | 'installed' | 'available';

/** 方案 C：本体清单保持纯净，口上资源进实例「内容包」页。 */
function SchemeC() {
  const [layout, setLayout] = useState<'list' | 'grid'>(layoutParam === 'grid' ? 'grid' : 'list');
  const [sort, setSort] = useState<'updated' | 'size'>(sortParam === 'size' ? 'size' : 'updated');
  const [filter, setFilter] = useState<FilterKey>('all');
  const [query, setQuery] = useState('');
  const [detailName, setDetailName] = useState<string | null>(null);
  const [pendingUninstall, setPendingUninstall] = useState<string | null>(null);
  const [lifecycles, setLifecycles] = useState<Record<string, 'enabled' | 'disabled' | undefined>>(() =>
    Object.fromEntries(ORDERED_RESOURCES.map((item) => [item.name, item.lifecycle])),
  );

  const live = ORDERED_RESOURCES.map((item) => ({ ...item, lifecycle: lifecycles[item.name] }));
  const needle = query.trim().toLowerCase();
  const visible = live
    .filter((item) => {
      const installed = item.lifecycle !== undefined;
      if (filter === 'installed' && !installed) return false;
      if (filter === 'available' && installed) return false;
      if (!needle) return true;
      return [item.name, item.author, item.platform, ...item.tags, ...item.avoid]
        .join(' ')
        .toLowerCase()
        .includes(needle);
    })
    .sort((left, right) => {
      if (sort === 'size') {
        return parseFloat(right.size) - parseFloat(left.size) || right.day.localeCompare(left.day);
      }
      return right.day.localeCompare(left.day);
    });

  const install = (item: Resource) =>
    setLifecycles((prev) => ({ ...prev, [item.name]: 'enabled' }));
  const toggle = (item: Resource) =>
    setLifecycles((prev) => ({
      ...prev,
      [item.name]: prev[item.name] === 'enabled' ? 'disabled' : 'enabled',
    }));
  const confirmUninstall = () => {
    if (!pendingUninstall) return;
    const name = pendingUninstall;
    setLifecycles((prev) => ({ ...prev, [name]: undefined }));
    if (detailName === name) setDetailName(null);
    setPendingUninstall(null);
  };

  const detail = detailName ? live.find((item) => item.name === detailName) ?? null : null;
  const pending = pendingUninstall
    ? live.find((item) => item.name === pendingUninstall) ?? null
    : null;

  return (
    <Shell route="library" title="eraTW 画蛇添足">
      <header className="hero">
        <span className="hero-mark" aria-hidden="true">e</span>
        <div className="hero-main">
          <div className="hero-line">
            <h1 className="hero-name">eraTW 画蛇添足</h1>
            <span className="pill state-idle">就绪</span>
            <span className="proto-tag">方案 C · 实例内口上资源</span>
          </div>
          <div className="hero-meta">
            <span>画蛇添足 · 4.980</span>
            <span>已启动 9 次</span>
          </div>
        </div>
        <div className="hero-actions">
          <button className="button primary launch" type="button">启动</button>
        </div>
      </header>

      <nav className="tabs" role="tablist">
        <button className="tab" type="button">概览</button>
        <button className="tab is-active" type="button">内容包</button>
        <button className="tab" type="button">存档</button>
        <button className="tab" type="button">日志</button>
      </nav>

      <div className="tab-body">
        <div className="stack">
          <section className="panel">
            <div className="panel-head">
              <h2 className="panel-title">口上资源</h2>
              <span className="muted">社区整理的口上资源。</span>
            </div>
            <div className="panel-body">
              <div className="proto-res-tools">
                <input
                  className="install-search proto-res-search"
                  placeholder="搜索口上资源、作者或标签"
                  aria-label="搜索口上资源"
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                />
                <div className="segmented" role="group" aria-label="安装状态筛选">
                  {([
                    ['all', '全部'],
                    ['installed', '已安装'],
                    ['available', '未安装'],
                  ] as const).map(([key, label]) => (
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
                <label className="proto-sort-wrap">
                  <span className="muted">排序</span>
                  <select
                    className="proto-sort"
                    aria-label="排序方式"
                    value={sort}
                    onChange={(event) => setSort(event.target.value === 'size' ? 'size' : 'updated')}
                  >
                    <option value="updated">最近更新</option>
                    <option value="size">口上大小</option>
                  </select>
                </label>
                <div className="proto-view-switch" role="group" aria-label="排列方式">
                  <button
                    type="button"
                    className={layout === 'list' ? 'is-active' : ''}
                    aria-pressed={layout === 'list'}
                    aria-label="条状排列"
                    title="条状排列"
                    onClick={() => setLayout('list')}
                  >
                    <ListViewIcon />
                  </button>
                  <button
                    type="button"
                    className={layout === 'grid' ? 'is-active' : ''}
                    aria-pressed={layout === 'grid'}
                    aria-label="方块排列"
                    title="方块排列"
                    onClick={() => setLayout('grid')}
                  >
                    <GridViewIcon />
                  </button>
                </div>
              </div>

              {visible.length === 0 ? (
                <div className="proto-empty">
                  <span>没有符合条件的口上资源。</span>
                  <button
                    type="button"
                    className="button tiny ghost"
                    onClick={() => {
                      setQuery('');
                      setFilter('all');
                    }}
                  >
                    显示全部
                  </button>
                </div>
              ) : (
                <div className={layout === 'grid' ? 'proto-res-grid' : 'proto-res-list'}>
                  {visible.map((item) => (
                    <ResourceCard
                      key={item.name}
                      item={item}
                      onOpen={(target) => setDetailName(target.name)}
                      onInstall={install}
                      onToggle={toggle}
                      onUninstall={(target) => setPendingUninstall(target.name)}
                    />
                  ))}
                </div>
              )}
              <p className="install-note proto-res-note">
                夸克、百度网盘需先在「设置 · 网盘」登录。
              </p>
            </div>
          </section>

          <section className="panel proto-dim">
            <div className="panel-head">
              <h2 className="panel-title">内容包</h2>
              <span className="muted">安装 ZIP 内容包，或前往工坊浏览和安装内容。</span>
            </div>
            <div className="panel-body">
              <p className="install-note">暂无内容包</p>
            </div>
          </section>
        </div>
      </div>
      {detail && (
        <ResourceDetail
          item={detail}
          onClose={() => setDetailName(null)}
          onInstall={install}
          onToggle={toggle}
          onUninstall={(target) => setPendingUninstall(target.name)}
        />
      )}
      {pending && (
        <div className="ask-backdrop proto-confirm">
          <div className="ask" role="alertdialog" aria-modal="true" aria-label="卸载口上">
            <p className="ask-text">
              是否卸载「{pending.name}」？
            </p>
            <div className="ask-actions">
              <button className="button ghost" type="button" onClick={() => setPendingUninstall(null)}>
                取消
              </button>
              <button className="button danger-solid" type="button" onClick={confirmUninstall}>
                卸载
              </button>
            </div>
          </div>
        </div>
      )}
    </Shell>
  );
}

function Proto() {
  return (
    <div className="proto-root" data-proto-ready>
      {variant === 'b' ? <SchemeB /> : variant === 'c' ? <SchemeC /> : <SchemeA />}
    </div>
  );
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Proto />
  </StrictMode>,
);
