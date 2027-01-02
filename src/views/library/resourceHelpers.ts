import type { KoujouLink } from '../../api/types';

/** 链接自动下载形态：direct=免助手（直链/蓝奏）；helper=需助手（含内置 MEGA）；unsupported=只读打开。 */
export type LinkSupport = 'direct' | 'helper' | 'unsupported';

const DIRECT_KINDS = new Set(['http', 'direct', 'lanzou', 'lanzou_pan', 'lanzouyun']);
const HELPER_KINDS = new Set([
  'baidu',
  'baidu_pan',
  'quark',
  'quark_pan',
  'uc',
  'uc_pan',
  'pan123',
  '123pan',
  '123pan_pan',
  'xunlei',
  'xunlei_pan',
  'xl',
  'c139',
  '139',
  '139pan',
  '139yun',
  'm139',
  'pan115',
  '115',
  '115pan',
  '115_pan',
  '115cloud',
  'guangya',
  'guangyapan',
  'guangya_pan',
  'ilanzou',
  'ilanzou_pan',
  'lanzouy',
  'lanzou_y',
  'mega',
]);

/** 目录探测确认失效的链接：界面标“已失效”并禁止再走自动下载。 */
export function linkDead(link: KoujouLink): boolean {
  return link.flags?.includes('dead') === true;
}

export function linkSupport(link: KoujouLink): LinkSupport {
  const kind = (link.kind ?? '').trim().toLowerCase();
  if (kind) {
    if (DIRECT_KINDS.has(kind)) return 'direct';
    if (HELPER_KINDS.has(kind)) return 'helper';
    // 与后端 source_for_link 对齐：已知 kind 优先；未知/缺失时按蓝奏域名族兜底。
    return isLanzouShareUrl(link.url) ? 'direct' : 'unsupported';
  }
  const provider = (link.provider ?? '').trim().toLowerCase();
  if (
    provider.includes('百度') ||
    provider.includes('夸克') ||
    provider.includes('uc') ||
    provider.includes('123') ||
    provider.includes('139') ||
    provider.includes('和彩云') ||
    provider.includes('移动云盘') ||
    provider.includes('115') ||
    provider.includes('迅雷') ||
    provider.includes('光鸭') ||
    provider.includes('mega')
  ) {
    return 'helper';
  }
  if (provider.includes('蓝奏')) {
    return provider.includes('优享') ? 'helper' : 'direct';
  }
  if (provider.includes('直链') || provider.includes('http') || provider.includes('direct')) {
    return 'direct';
  }
  return isLanzouShareUrl(link.url) ? 'direct' : 'unsupported';
}

function isLanzouShareUrl(url: string | undefined): boolean {
  if (!url) return false;
  try {
    const parsed = new URL(url);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return false;
    const labels = parsed.hostname.toLowerCase().replace(/\.$/, '').split('.');
    if (labels.length < 2 || labels.some((label) => !label)) return false;
    const tld = labels[labels.length - 1];
    const parent = labels[labels.length - 2];
    if (!['com', 'net', 'org', 'cn'].includes(tld)) return false;
    return (
      parent === 'woozooo' ||
      parent === 'lanzn' ||
      parent === 'lansou' ||
      parent === 'lansox' ||
      parent === 'lanzox' ||
      parent === 'lanzou' ||
      /^lanzou[a-z]$/.test(parent)
    );
  } catch {
    return false;
  }
}

export function helperIdForLink(link: KoujouLink): 'yunx' | 'mega' | null {
  if (linkSupport(link) !== 'helper') return null;
  const key = `${link.kind ?? ''} ${link.provider ?? ''}`.toLowerCase();
  if (key.includes('mega')) return 'mega';
  return 'yunx';
}

export function providerClass(provider: string, kind?: string): string {
  const key = `${kind ?? ''} ${provider}`.toLowerCase();
  if (key.includes('baidu') || provider.includes('百度')) return 'is-baidu';
  if (key.includes('quark') || provider.includes('夸克')) return 'is-quark';
  if (key.includes('lanzou') || provider.includes('蓝奏')) return 'is-lanzou';
  if (key.includes('mega') || provider.includes('mega')) return 'is-mega';
  if (key.includes('aliyun') || key.includes('aliyundrive') || provider.includes('阿里')) {
    return 'is-aliyun';
  }
  if (key.includes('uc') || provider.includes('uc')) return 'is-uc';
  if (key.includes('pan123') || key.includes('123pan') || provider.includes('123')) {
    return 'is-pan123';
  }
  return '';
}

const pad = (value: number) => String(value).padStart(2, '0');

export function formatTime(iso: string | number): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return String(iso);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

export async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // 浏览器权限被拒时走下面的兼容路径。
  }
  let area: HTMLTextAreaElement | null = null;
  try {
    area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.select();
    return document.execCommand('copy');
  } catch {
    return false;
  } finally {
    area?.remove();
  }
}