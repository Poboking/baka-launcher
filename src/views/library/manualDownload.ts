import type { CatalogEntry, KoujouResource } from '../../api/types';
import { copy } from '../../copy';
import { linkDead } from './resourceHelpers';

/** 手动下载弹窗的一行：网盘链接与其提取码；不依赖助手、登录或自动安装链路。 */
export interface ManualDownloadLink {
  key: string;
  provider: string;
  kind?: string;
  url: string;
  codes: string[];
  label?: string | null;
  dead: boolean;
  deadReason?: string | null;
}

function providers(): Record<string, string> {
  return copy.netdisk.providers as Record<string, string>;
}

function providerText(provider: string, kind?: string): string {
  const raw = (provider ?? '').trim();
  const key = (kind ?? raw).trim().toLowerCase();
  if (key === 'mega' || raw.toLowerCase() === 'mega') return 'MEGA';
  return providers()[raw.toLowerCase()] ?? raw;
}

/** 游戏条目：按后端 sources 顺序展示（含 MEGA / 直链）；没有 sources 时退回直链与分卷。 */
export function manualLinksFromEntry(entry: CatalogEntry, entryDead: boolean): ManualDownloadLink[] {
  const dead = entryDead;
  const deadReason = dead ? entry.deadReason ?? null : null;
  const out: ManualDownloadLink[] = [];
  for (const [index, source] of (entry.sources ?? []).entries()) {
    const code = (source.passcode ?? '').trim();
    const kind = source.kind === 'mega' ? 'mega' : source.provider;
    out.push({
      key: `${entry.id}:source:${source.id}:${index}`,
      provider: providerText(source.provider, kind),
      kind,
      url: source.url,
      codes: code ? [code] : [],
      label: source.label?.trim() || null,
      dead,
      deadReason,
    });
  }
  if (out.length > 0) return out;
  if (entry.parts?.length) {
    for (const [index, part] of entry.parts.entries()) {
      out.push({
        key: `${entry.id}:part:${index}`,
        provider: providers().http,
        kind: 'http',
        url: part.url,
        codes: [],
        label: part.label?.trim() || null,
        dead,
        deadReason,
      });
      for (const [mirrorIndex, mirror] of (part.mirrors ?? []).entries()) {
        out.push({
          key: `${entry.id}:part:${index}:mirror:${mirrorIndex}`,
          provider: providers().http,
          kind: 'http',
          url: mirror,
          codes: [],
          label: copy.manualDownload.mirror,
          dead,
          deadReason,
        });
      }
    }
    return out;
  }
  if (entry.downloadUrl) {
    out.push({
      key: `${entry.id}:direct`,
      provider: providers().http,
      kind: 'http',
      url: entry.downloadUrl,
      codes: [],
      label: null,
      dead,
      deadReason,
    });
  }
  return out;
}

/** 口上 / 补丁：保留目录里的全部链接与提取码；失效链接仍展示但标“已失效”。 */
export function manualLinksFromResource(resource: KoujouResource): ManualDownloadLink[] {
  return resource.links.map((link, index) => ({
    key: `${resource.id}:link:${link.linkId ?? index}:${index}`,
    provider: link.provider?.trim() || providers().http,
    kind: link.kind,
    url: link.url,
    codes: (link.codes ?? []).map((code) => code.trim()).filter(Boolean),
    label: null,
    dead: linkDead(link),
    deadReason: link.deadReason ?? null,
  }));
}