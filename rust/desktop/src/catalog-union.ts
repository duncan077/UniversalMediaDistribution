import type {CatalogItem} from "./main";

export interface CatalogTitle {
  item: CatalogItem;
  local: boolean;
  remoteId?: string;
}

function cachedCoverOrigin(value: unknown): string | undefined {
  if (typeof value !== "string") return;
  try {
    const url = new URL(value);
    if (url.protocol === "https:" && url.pathname.startsWith("/api/v1/catalog/thumbnails/")) return url.origin;
  } catch { /* A local or embedded cover has no server origin. */ }
}

function complement(local: CatalogItem, remote: CatalogItem): CatalogItem {
  const additions: Partial<CatalogItem> = {};
  if (!local.latestUnit && remote.latestUnit) additions.latestUnit = remote.latestUnit;
  for (const field of ["description", "thumbnailRef", "backdropRef", "releaseYear", "releaseDate", "publicationStatus"] as const) {
    const value = remote[field];
    const current = local[field];
    const currentOrigin = field === "thumbnailRef" ? cachedCoverOrigin(current) : undefined;
    const refreshedCover = currentOrigin && currentOrigin === cachedCoverOrigin(value);
    if (value && (!current || refreshedCover || (field === "publicationStatus" && current === "unknown"))) {
      Object.assign(additions, {[field]:value});
    }
  }
  for (const field of ["genres", "categories"] as const) {
    const existing = local[field] ?? [];
    const values = [...new Set([...existing, ...(remote[field] ?? [])])];
    if (values.length > existing.length) additions[field] = values;
  }
  const links = Object.entries(remote.onlineProviders ?? {}).filter(([site]) => !local.onlineProviders?.[site]);
  if (links.length) additions.onlineProviders = {...Object.fromEntries(links), ...local.onlineProviders};
  return Object.keys(additions).length ? {...local,...additions} : local;
}

export function unifyCatalog(
  library: readonly CatalogItem[],
  online: readonly CatalogItem[],
  localMatches: Readonly<Record<string, CatalogItem>>,
): Map<string, CatalogTitle> {
  const titles = new Map(library.map(item => [item.syncId, {item, local:true} as CatalogTitle]));
  const remoteIds = new Set(online.map(item => item.syncId));
  const matchCounts = new Map<string, number>();
  for (const id of remoteIds) {
    const localId = titles.get(id)?.item.syncId ?? localMatches[id]?.syncId;
    if (localId) matchCounts.set(localId, (matchCounts.get(localId) ?? 0) + 1);
  }
  for (const remote of online) {
    const remoteId = remote.syncId;
    if (!remoteIds.delete(remoteId)) continue;
    const existing = titles.get(remoteId);
    const local = existing?.local ? existing.item : localMatches[remoteId];
    if (!local || (local.syncId !== remoteId && (matchCounts.get(local.syncId) ?? 0) > 1)) {
      titles.set(remoteId, {item:remote, local:false, remoteId});
      continue;
    }
    const item = titles.get(local.syncId)?.item ?? local;
    titles.set(local.syncId, {item:complement(item,remote), local:true, remoteId});
  }
  return titles;
}

export function recentCatalog(
  local: readonly CatalogItem[],
  online: readonly CatalogItem[],
  localMatches: Readonly<Record<string, CatalogItem>>,
): Map<string, CatalogTitle> {
  const titles = unifyCatalog(local, online, localMatches);
  const byRemoteId = new Map([...titles.values()].flatMap(title =>
    title.remoteId ? [[title.remoteId, title] as const] : []));
  const ordered = new Map<string, {title: CatalogTitle; activity: number}>();
  const add = (title: CatalogTitle | undefined, from: CatalogItem | undefined) => {
    if (!title) return;
    const id = title.item.syncId;
    const previous = ordered.get(id);
    const activity = Date.parse(from?.recentActivityAt ?? "") || 0;
    if (previous && activity <= previous.activity) {
      if (!previous.title.item.latestUnit && from?.latestUnit) {
        previous.title = {...previous.title, item: {...previous.title.item, latestUnit: from.latestUnit}};
      }
      return;
    }
    const latestUnit = from?.latestUnit ?? previous?.title.item.latestUnit ?? title.item.latestUnit;
    ordered.set(id, {title: {...title, item: {...title.item, latestUnit, recentActivityAt: from?.recentActivityAt ?? null}}, activity});
  };
  for (let index = 0; index < Math.max(local.length, online.length); index++) {
    add(byRemoteId.get(online[index]?.syncId), online[index]);
    add(titles.get(local[index]?.syncId), local[index]);
  }
  return new Map([...ordered].sort(([, a], [, b]) => b.activity - a.activity)
    .map(([id, {title}]) => [id, title]));
}
