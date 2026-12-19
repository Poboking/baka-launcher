import type { EraGame, EraGamesCatalog, EraGamesTaxonomy } from '../api/types';
import { mockLinkId } from './koujouMock';

const UPDATED = '2026-12-19T11:39:21+08:00';

export const eraGamesTaxonomyFixture: EraGamesTaxonomy = {
  tags: [
    { id: 'base_game', label: '本体', group: 'type', categories: [], description: 'Era 游戏本体或完整可玩资源' },
    { id: 'translation', label: '汉化', group: 'type', categories: [], description: '明确标注汉化或中文翻译的版本' },
    { id: 'port', label: '移植', group: 'type', categories: [], description: '引擎或平台移植版本' },
    { id: 'modded', label: '魔改', group: 'type', categories: [], description: '基于原游戏修改的改版' },
    { id: 'bundle', label: '整合', group: 'type', categories: [], description: '整合包或多版本打包资源' },
    { id: 'rpg', label: 'RPG', group: 'content', categories: [], description: '角色扮演或 RPG 玩法' },
    { id: 'simulation', label: '模拟经营', group: 'content', categories: [], description: '模拟、经营或养成玩法' },
    { id: 'card', label: '卡牌', group: 'content', categories: [], description: '卡牌对战或卡牌相关玩法' },
    { id: 'battle', label: '战斗', group: 'content', categories: [], description: '含战斗系统或战斗要素' },
    { id: 'story', label: '剧情', group: 'content', categories: [], description: '剧情向或事件剧情为主' },
    { id: 'exploration', label: '探索', group: 'content', categories: [], description: '探索或冒险为主' },
    { id: 'sandbox', label: '沙盒', group: 'content', categories: [], description: '高自由度或沙盒玩法' },
  ],
  gameIds: [
    { value: 'emuera', label: 'Emuera', description: '通用 Emuera 引擎运行的 ERB Era 游戏' },
    { value: 'eratw', label: 'eraTW', description: 'eraTW 本体或相关整包' },
    { value: 'erauma', label: 'EraUma', description: 'EraUma 引擎游戏' },
    { value: '', label: '未知', description: '无法从帖子判定目标引擎' },
  ],
  series: [
    { value: 'touhou', label: '东方Project', description: '东方Project 世界观或角色' },
    { value: 'original', label: '原创', description: 'Era 原创世界观' },
    { value: 'doujin', label: '其他同人', description: '其他 ACGN 同人作品' },
    { value: '', label: '未知', description: '无法从帖子判定' },
  ],
  langs: [
    { value: 'zhFull', label: '中文完整', description: '完整汉化或中文版' },
    { value: 'zhSome', label: '部分汉化', description: '部分汉化或汉化不完全' },
    { value: 'zh', label: '中文（未注明完整度）', description: '帖子只说汉化或中文' },
    { value: '', label: '未知', description: '帖子未说明语言' },
  ],
  statuses: [
    { value: '发布', label: '发布', description: '常规发布或正式版' },
    { value: '更新', label: '更新', description: '明确是更新帖或新版本发布' },
    { value: '测试版', label: '测试版', description: '测试版或早期可玩版' },
    { value: 'WIP', label: 'WIP', description: '制作中或尚未正式发布' },
    { value: '弃坑', label: '弃坑', description: '作者明确表示停更' },
    { value: '', label: '未知', description: '证据不足' },
  ],
  linkKinds: ['http', 'lanzou', 'baidu', 'quark', 'uc', 'pan123', 'aliyun', 'mega', 'external'],
  excludeReasons: [
    { value: 'kojo', label: '口上/角色补丁', desc: '角色口上、口上补丁等非游戏本体资源' },
    { value: 'patch', label: '游戏补丁/素材', desc: '游戏补丁、素材包等非游戏本体资源' },
  ],
};

interface LinkSeed {
  provider: string;
  kind: string;
  url: string;
  codes?: string[];
  floor?: number;
}

interface GameSeed {
  tid: number;
  seq: number;
  name: string;
  version?: string;
  author: string;
  summary: string;
  description?: string;
  tags: string[];
  gameId: string;
  series: string;
  lang: string;
  status: string;
  updatedAt: string;
  unpackPassword?: string | null;
  links: LinkSeed[];
}

const SEEDS: GameSeed[] = [
  {
    tid: 11304523264,
    seq: 1,
    name: 'eraKanon现代化适配',
    author: '___正人君子___',
    summary:
      '将 era 鼻祖作品 erakanon 用 eratw 新引擎翻新为可在新系统运行的现代化适配版，压缩包内含原版、日文现代化适配版与汉化现代化适配版。',
    description: '作者提示原作游戏性不及现代 era，体验更多为考古；适配版主要解决旧系统乱码问题。',
    tags: ['本体', '移植', '汉化'],
    gameId: 'emuera',
    series: 'original',
    lang: 'zh',
    status: '发布',
    updatedAt: '2026-12-17',
    links: [{ provider: '百度网盘', kind: 'baidu', url: 'https://pan.baidu.com/s/mock-erakanon', codes: ['983e'], floor: 2 }],
  },
  {
    tid: 11293543590,
    seq: 1,
    name: '反R安卓移植版',
    author: 'Echo',
    summary: '发布反R安卓移植内测版，通过中国移动云盘分享原链接和失效后的补档，EraPorter 脚手架已开源。',
    description: '两个云盘链接为同一内测移植资源的原链接与补档；GitHub 工具未并入游戏链接。',
    tags: ['移植', '本体'],
    gameId: 'emuera',
    series: '',
    lang: '',
    status: '测试版',
    updatedAt: '2026-12-17',
    links: [
      { provider: '139云盘', kind: 'external', url: 'https://yun.139.com/shareweb/#/w/i/mock-1', floor: 2 },
      { provider: '139云盘', kind: 'external', url: 'https://yun.139.com/shareweb/#/w/i/mock-2', floor: 2 },
    ],
  },
  {
    tid: 11261600130,
    seq: 1,
    name: 'Era游戏王',
    version: '26.11.22(1206)',
    author: '古明地・恋',
    summary: 'Era游戏王 / EraOCG2 发布 2026.11.22(1206) 汉化更新测试版，仍有部分卡片和大量口上待翻译。',
    description: '本次为 1206 更新，帖内反馈包括任务角色消失和旧存档更新后数据重置等问题。',
    tags: ['汉化', '卡牌'],
    gameId: 'emuera',
    series: 'doujin',
    lang: 'zhSome',
    status: '更新',
    updatedAt: '2026-12-17',
    links: [{ provider: '百度网盘', kind: 'baidu', url: 'https://pan.baidu.com/s/mock-ocg2', codes: ['514w'], floor: 4 }],
  },
  {
    tid: 11112991665,
    seq: 1,
    name: 'eraGVT',
    version: '0.396',
    author: '魔剑·懒惰',
    summary: '基于开源半成品 eraJS 修复并魔改 eraGVT，加入大幅口上汉化、界面魔改、900 号预设角色和浏览器运行支持。',
    description: '资源基于 0.396 版本，需改后缀为 zip 并处理第二层 rar；测试中仍有 bug。',
    tags: ['本体', '汉化', '移植', '魔改'],
    gameId: 'emuera',
    series: '',
    lang: 'zh',
    status: '测试版',
    updatedAt: '2026-11-18',
    unpackPassword: '大肥鱼',
    links: [
      { provider: '百度网盘', kind: 'baidu', url: 'https://pan.baidu.com/s/mock-gvt-1', codes: ['tq47'], floor: 2 },
      { provider: '百度网盘', kind: 'baidu', url: 'https://pan.baidu.com/s/mock-gvt-2', codes: ['w4d5'], floor: 2 },
    ],
  },
  {
    tid: 11145575986,
    seq: 1,
    name: 'eraTW 安卓直装版（蛇版4.980）',
    version: 'v0.2.486',
    author: 'Echo',
    summary: '用 Kotlin 复刻 era 运行时、将 ERB 预编译为字节码，制作 eraTW 蛇版 4.980 的安卓原生直装版 APK，支持一键导入存档与三语界面。',
    description: '首次加载较慢；v0.2.39 起实验性兼容蛇版 4.981；GitHub 仓库为 Poboking/eratw-pocket。',
    tags: ['本体', '移植'],
    gameId: 'eratw',
    series: 'touhou',
    lang: 'zh',
    status: '更新',
    updatedAt: '2026-12-17',
    links: [
      { provider: '139云盘', kind: 'external', url: 'https://yun.139.com/shareweb/#/w/i/mock-tw-1', floor: 2 },
      { provider: '139云盘', kind: 'external', url: 'https://yun.139.com/shareweb/#/w/i/mock-tw-2', floor: 2 },
      { provider: '外部链接', kind: 'external', url: 'https://github.com/Poboking/eratw-pocket/releases/tag/v0.2.486', floor: 98 },
    ],
  },
  {
    tid: 11025465249,
    seq: 1,
    name: 'eratk 魔改版',
    version: '9.15',
    author: '丨Priscilla',
    summary: '发布 eratk 魔改版 9.15，修复 bug、优化显示防闪、重制科技系统并关联建筑，新增军事通行权与决议系统。',
    description: '帖内提供百度网盘与夸克网盘链接；后续楼层记录 bug 修复和版本更新。',
    tags: ['本体', '魔改'],
    gameId: 'emuera',
    series: 'touhou',
    lang: '',
    status: '更新',
    updatedAt: '2026-12-09',
    links: [
      { provider: '百度网盘', kind: 'baidu', url: 'https://pan.baidu.com/s/mock-tk', codes: ['1234'], floor: 2 },
      { provider: '夸克网盘', kind: 'quark', url: 'https://pan.quark.cn/s/mock-ratk', floor: 2 },
    ],
  },
  {
    tid: 9625223311,
    seq: 1,
    name: 'era真女神转生CN',
    version: 'Var.157',
    author: 'Sakar682',
    summary: '发布 era 真女神转生（eraMegaten）CN Var.157 汉化版，提供天翼云、MEGA、百度网盘三个下载链接。',
    description: '标题标注 CN/汉化版，未说明完整度；评论讨论模拟器运行性能。',
    tags: ['本体', '汉化'],
    gameId: 'emuera',
    series: 'doujin',
    lang: 'zh',
    status: '发布',
    updatedAt: '2025-07-24',
    links: [
      { provider: '天翼云盘', kind: 'external', url: 'https://cloud.189.cn/t/mock-megaten', floor: 2 },
      { provider: 'MEGA', kind: 'mega', url: 'https://mega.nz/file/mock-megaten-key', floor: 2 },
      { provider: '百度网盘', kind: 'baidu', url: 'https://pan.baidu.com/s/mock-megaten', floor: 2 },
    ],
  },
  {
    tid: 9871923265,
    seq: 1,
    name: 'eraUma',
    author: 'Shiningcomet',
    summary: '分享安卓端赛马娘主题 eraUma 资源，后更新整合包，将 erauma 文件夹放到根目录并用 ERE 启动。',
    description: '早期资源需在 erauma/res 中放置解压文件并保留 sav 与 JSON 文件；后续整合包简化为根目录放置 erauma 文件夹。',
    tags: ['本体', '移植'],
    gameId: 'erauma',
    series: 'doujin',
    lang: '',
    status: '更新',
    updatedAt: '2026-07-25',
    unpackPassword: 'era',
    links: [
      { provider: '百度网盘', kind: 'baidu', url: 'https://pan.baidu.com/s/mock-uma-1', codes: ['yigf'], floor: 1 },
      { provider: '百度网盘', kind: 'baidu', url: 'https://pan.baidu.com/s/mock-uma-2', codes: ['3djt'], floor: 3 },
    ],
  },
  {
    tid: 9850362236,
    seq: 1,
    name: 'era游戏整合包',
    author: '莫lily',
    summary: '将手头拥有的 era 游戏整合为 era游戏.zip（约 1.1G），通过微云分享，三楼提供有效分享链接。',
    description: '帖中未列出具体游戏清单；评论询问其中某作解压密码，楼主未公开。',
    tags: ['整合', '本体'],
    gameId: '',
    series: '',
    lang: '',
    status: '发布',
    updatedAt: '2025-09-16',
    links: [{ provider: '微云', kind: 'external', url: 'https://share.weiyun.com/mock-era-pack', floor: 3 }],
  },
  {
    tid: 9588358037,
    seq: 1,
    name: 'eraFL',
    author: '--|--',
    summary: '在 eraFL 吐槽帖中分享从 TG era 档案室下载到的 eraFL 网盘资源，作品仍在开发、属于未完工状态。',
    description: '7 楼评论给出下载链接和提取码 pork；11 楼另有玩家分享 sound 音频包。',
    tags: ['本体'],
    gameId: 'emuera',
    series: 'original',
    lang: '',
    status: 'WIP',
    updatedAt: '2026-03-07',
    links: [{ provider: '百度网盘', kind: 'baidu', url: 'https://pan.baidu.com/s/mock-erafl', codes: ['pork'], floor: 7 }],
  },
  {
    tid: 12345678901,
    seq: 1,
    name: 'era直链样例',
    version: '1.0',
    author: '开源作者',
    summary: '用于验证直链与蓝奏链接绝不触发网盘助手门控的样例条目，可直接打开下载。',
    description: '条目仅存在于开发夹具，用于验证来源分类与交互状态。',
    tags: ['本体', '模拟经营', 'RPG'],
    gameId: 'emuera',
    series: 'original',
    lang: 'zhFull',
    status: '发布',
    updatedAt: '2026-12-18',
    unpackPassword: null,
    links: [
      { provider: '直链', kind: 'http', url: 'https://example.com/mock-era-direct.zip', floor: 2 },
      { provider: '蓝奏云', kind: 'lanzou', url: 'https://wwts.lanzoub.com/mock-era-lanzou', codes: ['era1'], floor: 3 },
    ],
  },
  {
    tid: 12345678902,
    seq: 1,
    name: 'era弃坑样例',
    author: '旧坑作者',
    summary: '用于验证弃坑状态、未知类型与不可用链接禁用文案的样例条目。',
    description: '包含一个空地址的外部链接，详情页应禁用该入口并给出可执行文案。',
    tags: ['整合', '探索'],
    gameId: '',
    series: '',
    lang: '',
    status: '弃坑',
    updatedAt: '2025-01-02',
    links: [
      { provider: '外部链接', kind: 'external', url: 'https://github.com/mock-era/archived', floor: 5 },
      { provider: '外部链接', kind: 'external', url: '', floor: 6 },
    ],
  },
];

export function createEraGamesFixtures(): EraGame[] {
  return SEEDS.map((seed) => ({
    id: `era-game:${seed.tid}:${seed.seq}`,
    tid: seed.tid,
    forum: seed.tid > 11000000000 ? 'eratw' : 'era',
    name: seed.name,
    version: seed.version ?? '',
    author: seed.author,
    summary: seed.summary,
    description: seed.description ?? '',
    tags: seed.tags,
    gameId: seed.gameId,
    series: seed.series,
    lang: seed.lang,
    status: seed.status,
    updatedAt: seed.updatedAt,
    sourceUrl: `https://tieba.baidu.com/p/${seed.tid}`,
    unpackPassword: seed.unpackPassword ?? null,
    links: seed.links.map((link, index) => ({
      linkId: mockLinkId(seed.tid % 100000 + seed.seq, index),
      provider: link.provider,
      kind: link.kind,
      url: link.url,
      codes: link.codes ?? [],
      floor: link.floor ?? null,
    })),
  }));
}

export function eraGamesCatalogFixture(
  games: EraGame[],
  source = 'bundled',
  stale = true,
): EraGamesCatalog {
  const links = games.reduce((sum, game) => sum + game.links.length, 0);
  const unique = new Set(games.flatMap((game) => game.links.map((link) => link.url))).size;
  return {
    supported: true,
    games,
    generatedAt: UPDATED,
    source,
    stale,
    counts: {
      reviewedThreads: 247,
      includedThreads: 42,
      excludedThreads: 205,
      games: games.length,
      links,
      uniqueLinks: unique,
    },
    taxonomy: eraGamesTaxonomyFixture,
  };
}