export const ALL_BOOK_PROVIDERS = "all";

export interface BookUnitLike {
  target: {
    unitKind: string | null;
    displayNumber: string | null;
    seasonNumber: number | null;
  };
  sources: unknown[];
}

export interface BookProviderSummary {
  id: string;
  name: string;
  knownChapters: Set<string> | null;
  count: number | null;
  latestNumber: number | null;
  latestDisplay: string | null;
  isLatest: boolean;
}

export function canonicalChapterKey(displayNumber: string | null | undefined): string | null {
  if (!displayNumber) return null;
  const trimmed = displayNumber.trim();
  if (!trimmed) return null;
  if (/^\d+(?:\.\d+)?$/.test(trimmed)) {
    const [wholeRaw, fracRaw = ""] = trimmed.split(".");
    const whole = wholeRaw.replace(/^0+(?=\d)/, "");
    const frac = fracRaw.replace(/0+$/, "");
    return frac ? `${whole}.${frac}` : whole;
  }
  return trimmed.replace(/\s+/g, " ").toLocaleLowerCase();
}

export function chapterNumericValue(displayNumber: string | null | undefined): number | null {
  if (!displayNumber) return null;
  const match = displayNumber.trim().match(/\d+(?:[.,]\d+)?/);
  if (!match) return null;
  const value = Number(match[0].replace(",", "."));
  return Number.isFinite(value) ? value : null;
}

export interface BuildBookProvidersOptions {
  entries: readonly BookUnitLike[];
  onlineProviders?: Record<string, string>;
  providerUnits?: Record<string, string[]>;
  knownNames: ReadonlyMap<string, string>;
  providerOrder: readonly string[];
  preferredOrder?: readonly string[];
  isEnabled: (id: string) => boolean;
  isBookProvider: (id: string) => boolean;
}

export function buildBookProviders(options: BuildBookProvidersOptions): BookProviderSummary[] {
  const {
    entries,
    onlineProviders,
    providerUnits,
    knownNames,
    providerOrder,
    preferredOrder = [],
    isEnabled,
    isBookProvider,
  } = options;

  const candidateIds = new Set<string>();
  for (const [id, ref] of Object.entries(onlineProviders ?? {})) {
    if (typeof ref === "string" && ref.trim() && isEnabled(id) && isBookProvider(id)) {
      candidateIds.add(id);
    }
  }
  for (const [id, units] of Object.entries(providerUnits ?? {})) {
    if (Array.isArray(units) && units.length > 0 && isEnabled(id) && isBookProvider(id)) {
      candidateIds.add(id);
    }
  }
  if (!candidateIds.size) return [];

  const orderRank = (id: string): [number, number, string] => {
    const favIndex = preferredOrder.indexOf(id);
    if (favIndex >= 0) return [0, favIndex, id];
    const knownIndex = providerOrder.indexOf(id);
    if (knownIndex >= 0) return [1, knownIndex, id];
    return [2, 0, id];
  };

  const orderedIds = [...candidateIds].sort((a, b) => {
    const [ag, ai, as] = orderRank(a);
    const [bg, bi, bs] = orderRank(b);
    return ag - bg || ai - bi || as.localeCompare(bs);
  });

  const chapterDisplayByKey = new Map<string, string>();
  for (const entry of entries) {
    if (entry.target.unitKind !== "chapter" || entry.target.seasonNumber !== null) continue;
    const key = canonicalChapterKey(entry.target.displayNumber);
    if (key && !chapterDisplayByKey.has(key) && entry.target.displayNumber) {
      chapterDisplayByKey.set(key, entry.target.displayNumber);
    }
  }

  const summaries: BookProviderSummary[] = orderedIds.map(id => {
    const name = knownNames.get(id) ?? id;
    const rawList = providerUnits?.[id];
    if (!Array.isArray(rawList) || rawList.length === 0) {
      return {
        id,
        name,
        knownChapters: null,
        count: null,
        latestNumber: null,
        latestDisplay: null,
        isLatest: false,
      };
    }

    const knownChapters = new Set<string>();
    const rawDisplayByKey = new Map<string, string>();
    for (const raw of rawList) {
      if (typeof raw !== "string") continue;
      const key = canonicalChapterKey(raw);
      if (!key) continue;
      knownChapters.add(key);
      if (!rawDisplayByKey.has(key)) rawDisplayByKey.set(key, raw.trim());
    }

    let matchedCount = 0;
    let latestNumber: number | null = null;
    let latestDisplay: string | null = null;

    for (const key of knownChapters) {
      const display = chapterDisplayByKey.get(key) ?? rawDisplayByKey.get(key) ?? key;
      if (chapterDisplayByKey.has(key)) matchedCount++;
      const numeric = chapterNumericValue(display);
      if (numeric !== null && (latestNumber === null || numeric > latestNumber)) {
        latestNumber = numeric;
        latestDisplay = display;
      }
    }

    return {
      id,
      name,
      knownChapters,
      count: chapterDisplayByKey.size > 0 ? matchedCount : knownChapters.size,
      latestNumber,
      latestDisplay,
      isLatest: false,
    };
  });

  let maxLatest: number | null = null;
  for (const provider of summaries) {
    if (provider.latestNumber !== null && (maxLatest === null || provider.latestNumber > maxLatest)) {
      maxLatest = provider.latestNumber;
    }
  }
  if (maxLatest !== null) {
    for (const provider of summaries) {
      if (provider.latestNumber === maxLatest) {
        provider.isLatest = true;
      }
    }
  }

  return summaries;
}

export function selectBookProvider(
  providers: readonly BookProviderSummary[],
  current?: string,
  currentAuto = true,
): { id: string | undefined; auto: boolean } {
  if (!providers.length) return { id: undefined, auto: true };
  if (
    current &&
    !currentAuto &&
    (current === ALL_BOOK_PROVIDERS || providers.some(p => p.id === current))
  ) {
    return { id: current, auto: false };
  }
  let best: BookProviderSummary | undefined;
  for (const candidate of providers) {
    const candNum = candidate.latestNumber;
    if (candNum === null) continue;
    if (!best) {
      best = candidate;
      continue;
    }
    const bestNum = best.latestNumber!;
    if (candNum > bestNum) {
      best = candidate;
    } else if (candNum === bestNum && (candidate.count ?? 0) > (best.count ?? 0)) {
      best = candidate;
    }
  }
  if (!best) return { id: ALL_BOOK_PROVIDERS, auto: true };
  return { id: best.id, auto: true };
}

export function filterEntriesForBookProvider<T extends BookUnitLike>(
  entries: readonly T[],
  provider: BookProviderSummary | undefined,
): T[] {
  if (!provider || provider.knownChapters === null) return [...entries];
  return entries.filter(entry => {
    if (entry.target.unitKind === null && entry.sources.length > 0) return true;
    if (entry.target.unitKind !== "chapter" || entry.target.seasonNumber !== null) return false;
    const key = canonicalChapterKey(entry.target.displayNumber);
    return key !== null && provider.knownChapters!.has(key);
  });
}
