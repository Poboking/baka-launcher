import type {
  KoujouFeedbackSchema,
  KoujouResource,
} from '../api/types';

const PROVIDERS = [
  { provider: '百度网盘', kind: 'baidu_pan', host: 'https://pan.baidu.com/s/baidu-' },
  { provider: '夸克网盘', kind: 'quark', host: 'https://pan.quark.cn/s/quark-' },
  { provider: '蓝奏云', kind: 'lanzou', host: 'https://wwts.lanzoub.com/lanzou-' },
];

const CHARACTERS = ['琪露诺', '帕秋莉', '十六夜咲夜', '蕾米莉亚', '芙兰朵露', '魂魄妖梦', '八云紫', '博丽灵梦'];
const AUTHORS = ['琪露诺', '红魔馆主', '夜雀', '八云紫', '博丽巫女', '天狗记者'];
const SUMMARIES = [
  '带版本更新说明与安装方法，覆盖新增角色口上与祭典对话。',
  '帖子内含最新修复说明，可按楼层说明覆盖安装。',
  '作者发布的口上整合包，收录多角色日常与特殊事件口上。',
  '补充角色日常与祭典对话，附带兼容补丁与更新记录。',
];
const STATUSES = ['发布', '更新', '测试版', '发布', 'WIP'];
const GAME_TYPES = ['eratw-snake', 'eratw-original', 'both', ''];

const pad = (value: number) => String(value).padStart(2, '0');

/** 与导出器同形的确定性 linkId：`l` + 12 位小写 hex（mock 不做 URL 规范化，仅保证形状）。 */
export function mockLinkId(n: number, linkIndex: number): string {
  const seed = `mock-link-${n}-${linkIndex}`;
  let hash = 0x811c9dc5;
  for (let i = 0; i < seed.length; i += 1) {
    hash ^= seed.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  const tail = ((n * 7 + linkIndex * 13) & 0xffff).toString(16).padStart(4, '0');
  return `l${hash.toString(16).padStart(8, '0')}${tail}`;
}

/** 48 条确定性夹具：覆盖多链接、提取码、补丁分类和分页。 */
export function createKoujouFixtures(): KoujouResource[] {
  return Array.from({ length: 48 }, (_, index) => {
    const n = index + 1;
    const isPatch = n % 9 === 0;
    const code = `${pad((n * 7) % 100)}${String.fromCharCode(97 + (n % 26))}`;
    const links = Array.from({ length: index % 5 === 0 ? 2 : 1 }, (_, linkIndex) => {
      const current = PROVIDERS[(index + linkIndex) % PROVIDERS.length];
      return {
        provider: current.provider,
        kind: current.kind,
        url: `${current.host}${n}-${linkIndex}?pwd=${code}`,
        codes: [code],
        floor: 2 + (index % 8) + linkIndex,
        linkId: mockLinkId(n, linkIndex),
      };
    });
    return {
      id: `${isPatch ? 'patch' : 'kojo'}:${10000000 + n}`,
      name: isPatch ? `4.980 修复补丁 ${pad(n)}` : `${CHARACTERS[index % CHARACTERS.length]}口上 ${pad(n)}`,
      character: isPatch ? '修复补丁' : CHARACTERS[index % CHARACTERS.length],
      category: isPatch ? 'patch' : 'kojo',
      author: AUTHORS[index % AUTHORS.length],
      platform: '百度贴吧',
      sourceUrl: `https://tieba.baidu.com/p/${10000000 + n}`,
      summary: SUMMARIES[index % SUMMARIES.length],
      characters: isPatch ? [] : [CHARACTERS[index % CHARACTERS.length]],
      tags: isPatch
        ? ['补丁', index % 2 === 0 ? '修复' : '兼容']
        : ['口上', index % 3 === 0 ? '日常' : index % 3 === 1 ? '剧情' : '恋爱'],
      status: STATUSES[index % STATUSES.length],
      version: n % 3 === 0 ? `${4 + (n % 2)}.98${n % 10}` : '',
      updatedAt: `2026-12-${pad(1 + ((index * 3) % 18))}`,
      gameType: isPatch ? '' : GAME_TYPES[index % GAME_TYPES.length],
      gameVersion: isPatch && n % 4 === 0 ? '4.980' : '',
      unpackPassword: n % 7 === 0 ? 'eratw' : null,
      links,
    };
  });
}

/* ------------------------------ 反馈夹具（P9-4） ------------------------------ */

/** 对应 eratw-kojo-links 生成的 dist/feedback-schema.v1.json（camelCase 版本）。 */
export const feedbackSchemaFixture: KoujouFeedbackSchema = {
  schemaVersion: 1,
  vocabVersion: 3,
  categories: [
    {
      id: 'kojo',
      label: '口上',
      tags: [
        { id: 'pure_love', label: '纯爱', group: '题材', mode: 'multi' },
        { id: 'ntr', label: 'NTR', group: '题材', mode: 'multi' },
        { id: 'harem', label: '后宫', group: '题材', mode: 'multi' },
        { id: 'daily', label: '日常', group: '题材', mode: 'multi' },
        { id: 'plot', label: '剧情', group: '题材', mode: 'multi' },
        { id: 'gameplay', label: '玩法扩展', group: '题材', mode: 'multi' },
        { id: 'other', label: '其他', group: '题材', mode: 'multi' },
      ],
    },
    {
      id: 'patch',
      label: '补丁',
      tags: [
        { id: 'patch_recommended', label: '推荐', group: '质量', mode: 'multi' },
        { id: 'patch_good', label: '好用', group: '质量', mode: 'multi' },
        { id: 'patch_stable', label: '稳定', group: '质量', mode: 'multi' },
        { id: 'patch_bug', label: 'BUG多', group: '质量', mode: 'multi' },
        { id: 'patch_compat', label: '兼容性好', group: '质量', mode: 'multi' },
      ],
    },
    {
      id: 'link',
      label: '链接',
      tags: [
        { id: 'valid', label: '有效', group: '状态', mode: 'single' },
        { id: 'dead', label: '已失效', group: '状态', mode: 'single' },
      ],
    },
  ],
  targets: [
    { id: 'kojo', category: 'kojo', prefix: 'kojo:' },
    { id: 'patch', category: 'patch', prefix: 'patch:' },
    { id: 'link', category: 'link', prefix: 'link:' },
  ],
};

/** 对应 R2 上的 kojo/feedback.v1.json 公开快照：targets 为 targetKey → 聚合结果的记录。 */
export interface FeedbackSnapshotFixture {
  schemaVersion: number;
  vocabVersion: number;
  generatedAt: string;
  targets: Record<
    string,
    {
      tags: { id: string; n: number }[];
      reviewTotal?: number;
      reviews?: { id: string; body: string; createdAt: number }[];
    }
  >;
}

const reviewTime = (daysAgo: number, hour = 10) => Date.UTC(2026, 11, 17 - daysAgo, hour, 30, 0);

export const feedbackSnapshotFixture: FeedbackSnapshotFixture = {
  schemaVersion: 1,
  vocabVersion: 3,
  generatedAt: '2026-12-17T12:00:00.000Z',
  targets: {
    'kojo:10000001': {
      tags: [
        { id: 'pure_love', n: 12 },
        { id: 'daily', n: 5 },
        { id: 'ntr', n: 3 },
      ],
      reviewTotal: 8,
      reviews: [
        {
          id: 'mock-review-pub-1',
          body: '对话量很足，角色语气贴合原作，日常部分写得很用心。',
          createdAt: reviewTime(6, 21),
        },
        {
          id: 'mock-review-pub-2',
          body: '安装按帖子说明覆盖即可，目前没遇到报错。',
          createdAt: reviewTime(3, 9),
        },
      ],
    },
    'kojo:10000002': {
      tags: [
        { id: 'harem', n: 4 },
        { id: 'plot', n: 2 },
      ],
      reviewTotal: 3,
      reviews: [
        {
          id: 'mock-review-pub-3',
          body: '剧情线完整，推荐配合最新版蛇版使用。',
          createdAt: reviewTime(1, 22),
        },
      ],
    },
    'patch:10000009': {
      tags: [
        { id: 'patch_good', n: 6 },
        { id: 'patch_stable', n: 4 },
        { id: 'patch_bug', n: 2 },
      ],
      reviewTotal: 1,
      reviews: [
        {
          id: 'mock-review-pub-4',
          body: '修复了几个旧版本的小问题，稳定性不错。',
          createdAt: reviewTime(2, 14),
        },
      ],
    },
    // 样本 6 人、失效占比 17%：只显示计数，不触发疑似失效提示。
    [`link:kojo:10000001:${mockLinkId(1, 0)}`]: {
      tags: [
        { id: 'valid', n: 5 },
        { id: 'dead', n: 1 },
      ],
    },
    // 样本 7 人、失效占比约 71%：达到阈值，详情显示疑似失效提示，但不阻断打开。
    [`link:kojo:10000002:${mockLinkId(2, 0)}`]: {
      tags: [
        { id: 'valid', n: 2 },
        { id: 'dead', n: 5 },
      ],
    },
    // 样本 3 人、失效占比 33%：未达 70%，不提示。
    [`link:kojo:10000001:${mockLinkId(1, 1)}`]: {
      tags: [
        { id: 'valid', n: 2 },
        { id: 'dead', n: 1 },
      ],
    },
  },
};
