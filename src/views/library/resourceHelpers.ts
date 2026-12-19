import type { KoujouLink } from '../../api/types';

/** 链接自动下载形态：direct=免助手（直链/蓝奏）；helper=需助手（含内置 MEGA）；unsupported=只读打开。 */
export type LinkSupport = 'direct' | 'helper' | 'unsupported';

const DIRECT_KINDS = new Set(['http', 'direct', 'lanzou', 'lanzou_pan']);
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
  'aliyun',
  'aliyundrive',
  'ali_pan',
  'mega',
]);

export function linkSupport(link: KoujouLink): LinkSupport {
  const kind = (link.kind ?? '').trim().toLowerCase();
  if (kind) {
    if (DIRECT_KINDS.has(kind)) return 'direct';
    if (HELPER_KINDS.has(kind)) return 'helper';
    // 与后端 source_for_link 对齐：未知 kind 一律降级为只读打开，不误走下载。
    return 'unsupported';
  }
  const provider = (link.provider ?? '').trim().toLowerCase();
  if (
    provider.includes('百度') ||
    provider.includes('夸克') ||
    provider.includes('uc') ||
    provider.includes('123') ||
    provider.includes('阿里') ||
    provider.includes('mega')
  ) {
    return 'helper';
  }
  if (
    provider.includes('蓝奏') ||
    provider.includes('直链') ||
    provider.includes('http') ||
    provider.includes('direct')
  ) {
    return 'direct';
  }
  return 'unsupported';
}

/** 网盘游戏链接对应的来源助手 id；直链/蓝奏/外部链接恒为 null，绝不查助手。 */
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

function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export async function openExternal(url: string): Promise<void> {
  if (!url) return;
  if (!isTauriHost()) {
    window.open(url, '_blank', 'noopener,noreferrer');
    return;
  }
  try {
    const { openUrl } = await import('@tauri-apps/plugin-opener');
    await openUrl(url);
  } catch {
    window.open(url, '_blank', 'noopener,noreferrer');
  }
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