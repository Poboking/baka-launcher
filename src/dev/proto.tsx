/**
 * 纯前端方案预览：不编译 Rust、不碰真数据，用 ?variant=a|b|c 在真实样式系统里
 * 搭出网盘资源接入在线安装的三套信息架构。截图走 `node tools/debug.mjs proto a`。
 */
import { StrictMode, useEffect, useId, useRef, useState, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import '../design/tokens.css';
import '../styles.css';
import '../design/motion.css';
import './proto.css';
import brand from '../assets/brand.png';
import { IconChevron, IconGear, IconInfo, IconLibrary, IconTasks, IconWorkshop } from '../components/icons';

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

/* 真实抓取会有几十条口上资源：用确定性夹具补齐到 48 条，专门压分页与筛选/排序的边界。 */
const EXTRA_CHARACTERS = [
  '帕秋莉', '蕾米莉亚', '八云紫', '八云蓝', '橙', '爱丽丝', '铃仙', '因幡帝',
  '上白泽慧音', '藤原妹红', '米斯蒂娅', '莉格露', '露米娅', '琪露诺', '大妖精', '小恶魔',
  '红美铃', '射命丸文', '姬海棠果', '犬走椛', '东风谷早苗', '八坂神奈子', '洩矢诹访子', '比那名居天子',
  '永江衣玖', '伊吹萃香', '星熊勇仪', '古明地觉', '古明地恋', '火焰猫燐', '灵乌路空', '娜兹玲',
  '寅丸星', '封兽鵺', '圣白莲', '丰聪耳神子', '物部布都', '苏我屠自古', '霍青娥', '宫古芳香',
  '秦心', '鬼人正邪',
];
const EXTRA_AUTHORS = ['夜雀食堂', '红魔馆图书室', '永远亭药房', '妖怪之山', '守矢神社', '地灵殿', '星莲船', '神灵庙', '辉针城', '秘封俱乐部', '月都', '古道具屋'];
const EXTRA_REASONS = [
  '文本量大，角色性格贴近原作。',
  '与蛇版主线衔接自然，更新稳定。',
  '事件触发条件宽松，日常存在感强。',
  '补充了不少冷门互动，适合多周目。',
];
const EXTRA_TAGS = [['纯爱'], ['时停'], ['纯爱', '日常'], ['NTR'], ['时停', '猎奇'], [], ['纯爱', '时停']];
const EXTRA_AVOIDS = [[], [], ['角色 OOC'], ['重口'], ['NTR']];

const EXTRA_RESOURCES: Resource[] = EXTRA_CHARACTERS.map((character, index) => {
  const month = String(1 + ((index * 3) % 8)).padStart(2, '0');
  const day = String(1 + ((index * 7) % 27)).padStart(2, '0');
  const provider = ['蓝奏云', '夸克网盘', '百度网盘'][index % 3];
  const lifecycle: Resource['lifecycle'] =
    index % 11 === 4 ? 'enabled' : index % 11 === 7 ? 'disabled' : undefined;
  return {
    name: `${character} 口上${index % 3 === 0 ? '扩充' : index % 3 === 1 ? '日常' : '深夜'}`,
    platform: 'eratw吧',
    author: EXTRA_AUTHORS[index % EXTRA_AUTHORS.length],
    size: `${(1.2 + ((index * 37) % 54) / 10).toFixed(1)} MB`,
    day: `${month}-${day}`,
    provider,
    providerDown: index % 13 === 12,
    integrated: index % 17 === 16,
    lifecycle,
    applies: ['eraTW 画蛇添足', '蛇版 4.980+'],
    intro: `${character}的日常对话与夜间事件口上，新增 ${2 + (index % 6)} 个可触发事件。`,
    reason: EXTRA_REASONS[index % EXTRA_REASONS.length],
    lines: `${(640 + ((index * 173) % 4200)).toLocaleString('en-US')} 行`,
    avoid: EXTRA_AVOIDS[index % EXTRA_AVOIDS.length],
    tags: EXTRA_TAGS[index % EXTRA_TAGS.length],
  };
});

const ALL_RESOURCES = [...ORDERED_RESOURCES, ...EXTRA_RESOURCES];
const BATCH_SIZE = 8;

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
              <div className="install-card is-group">
                <button className="install-pick" type="button">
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
              </div>
            </li>
            <li>
              <div className="install-card">
                <button className="install-pick" type="button">
                  <span className="install-title">
                    <span className="install-name">eraTohoK</span>
                    <span className="lang-pill is-zhFull"><i />简中</span>
                    <span className="proto-net-pill">网盘</span>
                  </span>
                  <span className="install-meta">更新于 2025-08-21 · 480 MB</span>
                </button>
              </div>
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
        <div className="proto-detail-block">
          <span className="proto-detail-label">简介</span>
          <p>{item.intro}</p>
        </div>
        <div className="proto-detail-block">
          <span className="proto-detail-label">推荐理由</span>
          <p>{item.reason}</p>
        </div>
        {(item.tags.length > 0 || item.avoid.length > 0) && (
          <div className="proto-detail-tags">
            {item.tags.map((tag) => (
              <span className="proto-chip" key={tag}>{tag}</span>
            ))}
            {item.avoid.map((tag) => (
              <span className="proto-chip is-avoid" key={tag}>避雷 · {tag}</span>
            ))}
          </div>
        )}
        <p className="proto-detail-meta">
          <span>口上大小 {item.size}</span>
          <span>有效文本行数 {item.lines}</span>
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
const viewParam = new URLSearchParams(location.search).get('view');

type GameRow = {
  id: string;
  name: string;
  tone: string;
  source: string;
  meta: string;
  minutes: number;
  launches: number;
  last: string;
  bars: { day: string; value: number }[];
};

const DAYS = ['12-02', '12-03', '12-04', '12-05', '12-06', '12-07', '12-08', '12-09', '12-10', '12-11', '12-12', '12-13', '12-14', '12-15'];
const barsOf = (values: number[]) => DAYS.map((day, index) => ({ day, value: values[index] ?? 0 }));

const GAMES: GameRow[] = [
  {
    id: 'eratw',
    name: 'eraTW 画蛇添足',
    tone: '#3f6fd8',
    source: 'eratw-sub-modding-main',
    meta: '已启动 9 次 · 上次 12-15 16:15',
    minutes: 42 * 60 + 18,
    launches: 9,
    last: '12-15 16:15',
    bars: barsOf([45, 0, 30, 95, 120, 60, 0, 25, 150, 80, 0, 40, 110, 70]),
  },
  {
    id: 'eraqueen',
    name: 'eraQUEEN A+ 人外拓展版',
    tone: '#3d9b6b',
    source: 'part-0',
    meta: '已启动 1 次 · 上次 12-15 21:49',
    minutes: 3 * 60 + 6,
    launches: 1,
    last: '12-15 21:49',
    bars: barsOf([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 186]),
  },
  {
    id: 'eratw-dev',
    name: 'eraTW 4.981-261017-EAGLOV3',
    tone: '#c58a2a',
    source: 'eratw4.981-261017-EAGLOV3',
    meta: '已启动 3 次 · 上次 12-12 21:00',
    minutes: 5 * 60 + 42,
    launches: 3,
    last: '12-12 21:00',
    bars: barsOf([0, 60, 0, 0, 0, 0, 0, 0, 0, 0, 210, 0, 0, 0]),
  },
];

function PlaytimeStats({ game }: { game: GameRow }) {
  const hours = Math.floor(game.minutes / 60);
  const mins = game.minutes % 60;
  const max = Math.max(...game.bars.map((bar) => bar.value), 1);
  return (
    <section className="proto-stats" aria-label="游戏时长统计">
      <div className="proto-stat-summary">
        <span className="proto-stat-label">累计游玩</span>
        <span className="proto-stat-number">
          {hours}
          <small>小时</small>
          {mins}
          <small>分</small>
        </span>
        <span className="proto-stat-meta">
          启动 {game.launches} 次 · 最近 {game.last}
        </span>
      </div>
      <div className="proto-chart">
        <div className="proto-chart-head">
          <span>最近 14 天</span>
          <span>每日分钟</span>
        </div>
        <div className="proto-bars" role="img" aria-label={`最近 14 天游玩时长柱状图，累计 ${hours} 小时 ${mins} 分`}>
          {game.bars.map((bar, index) => (
            <div className="proto-bar-col" key={bar.day} title={`${bar.day} · ${bar.value} 分钟`}>
              <span
                className="proto-bar"
                data-zero={bar.value === 0 ? 'true' : undefined}
                style={{ height: bar.value === 0 ? undefined : `${Math.max(8, Math.round((bar.value / max) * 100))}%` }}
              />
              {(index % 3 === 0 || index === game.bars.length - 1) && (
                <span className="proto-bar-label">{bar.day}</span>
              )}
            </div>
          ))}
        </div>
      </div>
    </section>
  );
}

function GameAccordion({
  game,
  open,
  onToggle,
  onOpenDetail,
  children,
}: {
  game: GameRow;
  open: boolean;
  onToggle: () => void;
  onOpenDetail: () => void;
  children: ReactNode;
}) {
  const toggleId = useId();
  const panelId = useId();
  const headRef = useRef<HTMLDivElement>(null);
  const toggleRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const prevOpen = useRef(open);
  const restoreFocus = useRef(false);

  // 展开后把条目头部拉回视口内；从面板里触发的收起，在提交后再把焦点还给触发按钮。
  useEffect(() => {
    if (prevOpen.current === open) return;
    prevOpen.current = open;
    if (!open) {
      if (restoreFocus.current) {
        restoreFocus.current = false;
        toggleRef.current?.focus();
      }
      return;
    }
    const raf = requestAnimationFrame(() => {
      const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
      headRef.current?.scrollIntoView({ block: 'nearest', behavior: reduced ? 'auto' : 'smooth' });
    });
    return () => cancelAnimationFrame(raf);
  }, [open]);

  const toggleFromPanel = () => {
    restoreFocus.current = Boolean(panelRef.current?.contains(document.activeElement));
    onToggle();
  };

  const onHeadClick = (event: React.MouseEvent<HTMLDivElement>) => {
    // 行内按钮/输入自己处理事件；拖选文字结束后的 click 也不该误触展开。
    if ((event.target as Element).closest('button, a, input, select, textarea')) return;
    if (window.getSelection()?.toString()) return;
    onToggle();
  };

  return (
    <li
      className={`proto-game${open ? ' is-open' : ''}`}
      style={{ '--tone': game.tone } as React.CSSProperties}
    >
      <div ref={headRef} className="inst proto-game-head proto-detail-style-3" onClick={onHeadClick}>
        <span className="inst-mark" aria-hidden="true">{Array.from(game.name)[0]}</span>
        <div className="inst-main">
          <div className="inst-line">
            <button
              ref={toggleRef}
              id={toggleId}
              type="button"
              className="inst-name proto-game-toggle"
              aria-expanded={open}
              aria-controls={panelId}
              onClick={onToggle}
            >
              {game.name}
            </button>
          </div>
          <div className="inst-meta">
            <span>{game.source}</span>
            <span>{game.meta}</span>
          </div>
        </div>
        <div className="inst-actions">
          <button
            className="button compact primary launch"
            type="button"
            onClick={(event) => {
              // 启动是行内主操作，不触发展开/收起；也不吃掉焦点环。
              event.stopPropagation();
            }}
          >
            启动
          </button>
          <span className="proto-row-arrow" aria-hidden="true">
            <IconChevron size={18} />
          </span>
        </div>
        <button
          type="button"
          className="proto-detail-rail"
          title="详情"
          aria-label={`打开「${game.name}」详情`}
          onClick={(event) => {
            event.stopPropagation();
            onOpenDetail();
          }}
        >
          <IconInfo size={17} />
          <span>详情</span>
        </button>
      </div>
      <div
        ref={panelRef}
        id={panelId}
        className={`proto-jelly${open ? ' is-open' : ''}`}
        role="region"
        aria-labelledby={toggleId}
        aria-hidden={!open}
        inert={!open}
        onKeyDown={(event) => {
          if (event.key !== 'Escape' || event.defaultPrevented) return;
          if ((event.target as HTMLElement).matches('input, textarea, select')) return;
          if (document.querySelector('.overlay, .ask-backdrop')) return;
          event.stopPropagation();
          toggleFromPanel();
        }}
      >
        <div className="proto-jelly-inner">
          <div className="proto-expand">{children}</div>
        </div>
      </div>
    </li>
  );
}

function DetailContentPack() {
  const packs = [
    {
      name: 'Emuera 运行时',
      version: '1.2.0',
      enabled: true,
      meta: '128 个文件 · 36.4 MB · 安装于 2026-12-10',
    },
    {
      name: 'eraTW 汉化补丁',
      version: '1.0.2',
      enabled: false,
      meta: '12 个文件 · 4.8 MB · 安装于 2026-12-08',
    },
  ];
  return (
    <Shell route="library" title="eraTW 画蛇添足">
      <header className="hero">
        <span className="hero-mark" aria-hidden="true">e</span>
        <div className="hero-main">
          <div className="hero-line">
            <h1 className="hero-name">eraTW 画蛇添足</h1>
            <span className="pill state-idle">就绪</span>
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
              <h2 className="panel-title">内容包</h2>
              <span className="muted">仅显示当前已安装的内容包。</span>
            </div>
            <div className="panel-body">
              <div className="proto-pack-tools">
                <button className="button compact primary" type="button">安装 ZIP 内容包</button>
              </div>
              <ul className="rows">
                {packs.map((pack) => (
                  <li key={pack.name} className={pack.enabled ? 'row-item' : 'row-item is-off'}>
                    <div className="row-main">
                      <div className="row-title">
                        <span>{pack.name}</span>
                        <span className="mono muted">{pack.version}</span>
                        <span className={pack.enabled ? 'proto-flag is-enabled' : 'proto-flag is-disabled'}>
                          {pack.enabled ? '已启用' : '已禁用'}
                        </span>
                      </div>
                      <div className="row-sub">
                        <span>{pack.meta}</span>
                      </div>
                    </div>
                    <div className="row-actions">
                      <button className="button tiny" type="button">
                        {pack.enabled ? '禁用' : '启用'}
                      </button>
                      <button className="button tiny danger" type="button">卸载</button>
                    </div>
                  </li>
                ))}
              </ul>
              <p className="install-note proto-pack-note">
                口上资源已移至库页：展开对应实例后管理。
              </p>
            </div>
          </section>
        </div>
      </div>
    </Shell>
  );
}

/** 方案 C：口上资源从实例详情抽到库页，点开实例条目就地展开统计与口上管理。 */
function SchemeC() {
  const [view, setView] = useState<'library' | 'detail'>(viewParam === 'detail' ? 'detail' : 'library');
  const [expanded, setExpanded] = useState<string | null>('eratw');
  const [layout, setLayout] = useState<'list' | 'grid'>(layoutParam === 'grid' ? 'grid' : 'list');
  const [sort, setSort] = useState<'updated' | 'size'>(sortParam === 'size' ? 'size' : 'updated');
  const [filter, setFilter] = useState<FilterKey>('all');
  const [query, setQuery] = useState('');
  const [resOpen, setResOpen] = useState(true);
  const [loadedCount, setLoadedCount] = useState(BATCH_SIZE);
  const [loadingMore, setLoadingMore] = useState(false);
  const resBodyId = useId();
  const resScrollRef = useRef<HTMLDivElement>(null);
  const loadTimer = useRef<number | null>(null);
  const [detailName, setDetailName] = useState<string | null>(null);
  const [pendingUninstall, setPendingUninstall] = useState<string | null>(null);
  const [lifecycles, setLifecycles] = useState<Record<string, 'enabled' | 'disabled' | undefined>>(() =>
    Object.fromEntries(ALL_RESOURCES.map((item) => [item.name, item.lifecycle])),
  );

  const live = ALL_RESOURCES.map((item) => ({ ...item, lifecycle: lifecycles[item.name] }));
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
  const shown = visible.slice(0, loadedCount);
  const hasMore = shown.length < visible.length;

  useEffect(
    () => () => {
      if (loadTimer.current !== null) window.clearTimeout(loadTimer.current);
    },
    [],
  );

  const resetFeed = () => {
    if (loadTimer.current !== null) {
      window.clearTimeout(loadTimer.current);
      loadTimer.current = null;
    }
    setLoadingMore(false);
    setLoadedCount(BATCH_SIZE);
    if (resScrollRef.current) resScrollRef.current.scrollTop = 0;
  };

  const loadMore = () => {
    if (loadingMore || loadTimer.current !== null || shown.length >= visible.length) return;
    setLoadingMore(true);
    // 保留一小段加载态：真接后端时这里换成下一次请求；连续滚动不会重复发。
    loadTimer.current = window.setTimeout(() => {
      loadTimer.current = null;
      setLoadedCount((count) => Math.min(visible.length, count + BATCH_SIZE));
      setLoadingMore(false);
    }, 320);
  };

  const onResScroll = (event: React.UIEvent<HTMLDivElement>) => {
    const box = event.currentTarget;
    if (box.scrollTop + box.clientHeight >= box.scrollHeight - 120) loadMore();
  };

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

  const resources = (
    <section className="proto-res-section" aria-label="口上资源">
      <div className="proto-res-section-head">
        <h3 className="proto-sub-title">口上资源</h3>
        <span className="muted">社区整理的口上资源。</span>
        <span className="proto-res-count">共 {visible.length} 个</span>
        <button
          type="button"
          className={`proto-res-collapse${resOpen ? ' is-open' : ''}`}
          aria-expanded={resOpen}
          aria-controls={resBodyId}
          onClick={() => setResOpen((value) => !value)}
        >
          <span>{resOpen ? '收起' : '展开'}</span>
          <IconChevron size={14} />
        </button>
      </div>
      <div
        id={resBodyId}
        className={`proto-res-body${resOpen ? ' is-open' : ''}`}
        aria-hidden={!resOpen}
        inert={!resOpen}
      >
        <div className="proto-res-body-inner">
      <div className="proto-res-tools">
        <input
          className="install-search proto-res-search"
          placeholder="搜索口上资源、作者或标签"
          aria-label="搜索口上资源"
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
            resetFeed();
          }}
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
              onClick={() => {
                setFilter(key);
                resetFeed();
              }}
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
            onChange={(event) => {
              setSort(event.target.value === 'size' ? 'size' : 'updated');
              resetFeed();
            }}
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
              resetFeed();
            }}
          >
            显示全部
          </button>
        </div>
      ) : (
        <div
          ref={resScrollRef}
          className="proto-res-scroll"
          tabIndex={0}
          role="region"
          aria-label={`口上资源列表，已显示 ${shown.length} / ${visible.length} 个`}
          onScroll={onResScroll}
        >
          <div className={layout === 'grid' ? 'proto-res-grid' : 'proto-res-list'}>
            {shown.map((item) => (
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
          <div className={`proto-res-more${loadingMore ? ' is-loading' : ''}`} role="status" aria-live="polite">
            {loadingMore ? (
              <>
                <span className="proto-res-spinner" aria-hidden="true" />
                正在加载更多…
              </>
            ) : hasMore ? (
              `下滑加载更多（已显示 ${shown.length} / ${visible.length}）`
            ) : (
              `已加载全部 ${visible.length} 个`
            )}
          </div>
        </div>
      )}
      <p className="install-note proto-res-note">
        夸克、百度网盘需先在「设置 · 网盘」登录。
      </p>
        </div>
      </div>
    </section>
  );

  return (
    <>
      {view === 'detail' ? (
        <DetailContentPack />
      ) : (
        <Shell route="library" title="库">
          <header className="view-head">
            <span className="view-sub">{GAMES.length} 个实例</span>
            <div className="view-head-actions">
              <button className="button ghost" type="button">检查本体更新</button>
              <button className="button ghost" type="button">添加游戏</button>
              <button className="button primary" type="button">在线安装</button>
            </div>
          </header>
          <ul className="proto-games">
            {GAMES.map((game) => (
              <GameAccordion
                key={game.id}
                game={game}
                open={expanded === game.id}
                onToggle={() => setExpanded(expanded === game.id ? null : game.id)}
                onOpenDetail={() => setView('detail')}
              >
                <PlaytimeStats game={game} />
                {game.id === 'eratw' ? (
                  resources
                ) : (
                  <p className="proto-no-res">该实例暂未适配口上资源。</p>
                )}
              </GameAccordion>
            ))}
          </ul>
        </Shell>
      )}
      {detail && !pending && (
        <ResourceDetail
          item={detail}
          onClose={() => setDetailName(null)}
          onInstall={install}
          onToggle={toggle}
          onUninstall={(target) => setPendingUninstall(target.name)}
        />
      )}
      {pending && (
        <div
          className="ask-backdrop proto-confirm"
          onMouseDown={(event) => {
            if (event.target === event.currentTarget) setPendingUninstall(null);
          }}
        >
          <div
            className="ask proto-uninstall"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="proto-uninstall-title"
            aria-describedby="proto-uninstall-desc"
          >
            <h2 className="proto-uninstall-title" id="proto-uninstall-title">
              卸载「{pending.name}」？
            </h2>
            <p className="proto-uninstall-desc" id="proto-uninstall-desc">
              将移除该口上的文件，并从游戏中停用。
            </p>
            <div className="ask-actions">
              <button
                className="button ghost"
                type="button"
                onClick={() => setPendingUninstall(null)}
              >
                取消
              </button>
              <button className="button danger-solid" type="button" onClick={confirmUninstall}>
                卸载
              </button>
            </div>
          </div>
        </div>
      )}
    </>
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
