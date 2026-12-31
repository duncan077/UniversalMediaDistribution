import assert from "node:assert/strict";
import {readdirSync, readFileSync} from "node:fs";
import test from "node:test";
import {
  ALL_BOOK_PROVIDERS,
  buildBookProviders,
  canonicalChapterKey,
  chapterNumericValue,
  filterEntriesForBookProvider,
  selectBookProvider,
} from "../src/book-providers.ts";
import {catalogGroup, groupMedia} from "../src/catalog-types.ts";
import {recentCatalog, unifyCatalog} from "../src/catalog-union.ts";
import {adultFilterKey, hideAdult, isAdultTitle} from "../src/content-filter.ts";
import {readerEdge} from "../src/reader-navigation.ts";
import {automaticSubtitle, manualSubtitle, preferredSubtitleLanguage, prioritizeVlcTracks, trackLanguage} from "../src/subtitle-language.ts";
import {subtitleCueTiming, subtitleDelay} from "../src/subtitle-timing.ts";
import {
  isHttpsUrl,
  mediaUrl,
  nativeSourceUrl,
  remoteUrl,
  safeEpubImage,
  safeMediaClass,
} from "../src/safety.ts";
import {
  clearProfilePrefs,
  disabledProvidersForProfile,
  getProfilePref,
  preferredProvidersForProfile,
  profilePrefKey,
  providerEnabled,
  setProfilePref,
} from "../src/profile-prefs.ts";

function memoryStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    get length() { return map.size; },
    key(index) { return [...map.keys()][index] ?? null; },
    getItem(key) { return map.has(key) ? map.get(key) : null; },
    setItem(key, value) { map.set(key, String(value)); },
    removeItem(key) { map.delete(key); },
    snapshot() { return Object.fromEntries(map); },
  };
}

test("recent additions include local and online titles with one card per matched edition", () => {
  const title = (syncId, name) => ({syncId, name, mediaType:"book", subtype:"manga"});
  const local = title("local", "Local");
  const saved = title("saved", "Compartido");
  const shared = {...title("remote-copy", "Compartido"), thumbnailRef:"https://catalog.example/cover.jpg"};
  const online = title("remote", "Del servidor");
  const recent = recentCatalog([local, saved], [shared, online], {"remote-copy":saved});
  assert.deepEqual([...recent.keys()], ["saved", "local", "remote"]);
  assert.equal(recent.get("saved").remoteId, "remote-copy");
  assert.equal(recent.get("saved").item.thumbnailRef, shared.thumbnailRef);
  assert.equal(recent.get("remote").local, false);
  assert.deepEqual([...recentCatalog([local, saved], [], {}).keys()], ["local", "saved"]);
});

test("catalog union refreshes server artwork and preserves a cover chosen locally", () => {
  const title = {syncId:"local", name:"Serie", mediaType:"movie", subtype:"series"};
  const prefix = "https://catalog.example.org/api/v1/catalog/thumbnails/123/";
  const remote = {...title, thumbnailRef: prefix + "new.jpg"};
  for (const localCover of [prefix + "old.jpg", "https://images.example.org/manual.jpg"]) {
    const match = unifyCatalog([{...title, thumbnailRef:localCover}], [remote], {}).get("local");
    assert.equal(match.item.thumbnailRef, localCover.startsWith(prefix) ? remote.thumbnailRef : localCover);
  }
});

test("recent additions sort both catalogs by their latest activity and keep the newest matching date", () => {
  const title = (syncId, date) => ({syncId, name:syncId, mediaType:"book", subtype:"manga", recentActivityAt:date});
  const local = title("local", "2026-12-04T12:00:00Z");
  const shared = {...title("saved", "2026-12-01T12:00:00Z"), latestUnit:{kind:"chapter", number:"10"}};
  const updated = {...title("remote-copy", "2026-12-05T12:00:00Z"), latestUnit:{kind:"chapter", number:"2"}};
  const remote = [updated, title("remote", "2026-12-02T12:00:00Z")];
  const recent = recentCatalog([local, shared, title("legacy", null)], remote, {"remote-copy":shared});
  assert.deepEqual([...recent.keys()], ["saved", "local", "remote", "legacy"]);
  assert.equal(recent.get("saved").remoteId, "remote-copy");
  assert.equal(recent.get("saved").item.latestUnit.number, "2");
  const reversed = recentCatalog([{...shared, recentActivityAt:"2026-12-06T12:00:00Z"}], remote, {"remote-copy":shared});
  assert.equal(reversed.get("saved").item.latestUnit.number, "10");
});

test("wheel momentum reaches the reader edge without turning the page", () => {
  const edge = readerEdge();
  let turns = 0;
  let atBottom = false;
  let edgeChecks = 0;
  const checkBottom = () => { edgeChecks++; return atBottom; };
  const advance = () => {
    turns++;
    edge.observe(false);
    return true;
  };

  assert.equal(edge.wheel(0, checkBottom, advance), false);
  atBottom = true;
  edge.observe(true);
  assert.equal(edge.wheel(60, checkBottom, advance), false);
  assert.equal(edge.wheel(215, checkBottom, advance), false);
  assert.equal(turns, 0);

  assert.equal(edge.wheel(450, checkBottom, advance), true);
  atBottom = false;
  assert.equal(edge.wheel(500, checkBottom, advance), false);
  atBottom = true;
  edge.observe(true);
  assert.equal(edge.wheel(550, checkBottom, advance), false);
  assert.equal(turns, 1);
  assert.equal(edgeChecks, 2);
});

test("an image that fits the reader still requires two downward gestures", () => {
  const edge = readerEdge();
  const advance = () => true;
  const atBottom = () => true;

  assert.equal(edge.wheel(0, atBottom, advance), false);
  assert.equal(edge.wheel(90, atBottom, advance), false);
  assert.equal(edge.wheel(350, atBottom, advance), true);
});

test("a swipe only turns the page if it starts at an already reached edge", () => {
  const edge = readerEdge();
  const startedAtEdge = edge.atArmedEdge();
  edge.observe(true);
  assert.equal(edge.turn(true, startedAtEdge), false);
  assert.equal(edge.turn(true, edge.atArmedEdge()), true);

  edge.observe(false);
  assert.equal(edge.turn(true), false);
  assert.equal(edge.turn(true), true);
});

test("automatic subtitles use the configured language or the device locale", () => {
  assert.equal(preferredSubtitleLanguage(null, "es-AR"), "es-AR");
  assert.equal(preferredSubtitleLanguage("system", "fr-CA"), "fr-CA");
  assert.equal(preferredSubtitleLanguage("en-GB", "es-AR"), "en-GB");
  assert.equal(preferredSubtitleLanguage("off", "es-AR"), undefined);
  assert.equal(trackLanguage("jpn"), "ja");
  assert.equal(trackLanguage("und", "Track 2 - [Spanish]"), "es");
});

test("subtitle offsets apply to original timings and to newly loaded cues", () => {
  const cue = {startTime:3,endTime:7};
  const track = {cues:[cue]};
  const apply = subtitleCueTiming();
  apply(track, subtitleDelay(undefined, -5000));
  assert.deepEqual(cue, {startTime:0,endTime:2});
  apply(track, 1000);
  assert.deepEqual(cue, {startTime:4,endTime:8});
  const later = {startTime:12,endTime:14};
  track.cues.push(later);
  apply(track, 1000);
  assert.deepEqual(later, {startTime:13,endTime:15});
  apply(track, 0);
  assert.deepEqual(track.cues, [{startTime:3,endTime:7},{startTime:12,endTime:14}]);
});

test("automatic subtitles require a different known audio language and a compatible track", () => {
  const spanish = {language: "spa"};
  const regional = {language: "es-AR"};
  const english = {language: "eng"};
  const tracks = [english, spanish, regional];
  assert.equal(automaticSubtitle(tracks, "jpn", "es-AR"), regional);
  assert.equal(automaticSubtitle(tracks, "eng", "es-MX"), spanish);
  assert.equal(automaticSubtitle(tracks, "es-MX", "es-AR"), undefined);
  assert.equal(automaticSubtitle(tracks, "und", "es"), undefined);
  assert.equal(automaticSubtitle(tracks, "zzz", "es"), undefined);
  assert.equal(automaticSubtitle(tracks, "eng", "de"), undefined);
  assert.equal(automaticSubtitle(tracks, "eng", undefined), undefined);
  assert.equal(automaticSubtitle([], "eng", "es"), undefined);
  assert.equal(automaticSubtitle([{language: "zh-CN"}], "en", "zh-Hant"), undefined);
});

test("subtitle selection survives a playback engine changing track IDs", () => {
  const picked = {url: "https://example.org/alternative.srt", language: "es", label: "Spanish (2)"};
  const original = {id: 12, language: "spa", label: "Spanish"};
  const alternative = {...picked, id: -9};
  assert.equal(manualSubtitle([original, alternative], picked), alternative);
  assert.equal(manualSubtitle([original], picked), original);
  assert.equal(manualSubtitle([original], null), undefined);
});

test("prioritizeVlcTracks caps large subtitle lists while prioritizing preferred language and English", () => {
  const tracks = [];
  for (let i = 0; i < 40; i++) {
    tracks.push({url: `https://subs.example/ar-${i}.srt`, language: "ar", label: `Arabic ${i}`});
  }
  for (let i = 0; i < 5; i++) {
    tracks.push({url: `https://subs.example/en-${i}.srt`, language: "en", label: `English ${i}`});
  }
  for (let i = 0; i < 5; i++) {
    tracks.push({url: `https://subs.example/es-${i}.srt`, language: "es", label: `Spanish ${i}`});
  }
  tracks.push({url: "https://subs.example/fr-0.srt", language: "fr", label: "French"});
  tracks.push({url: "https://subs.example/pt-0.srt", language: "pt", label: "Portuguese"});

  const picked = prioritizeVlcTracks(tracks, "es-AR", 10);
  assert.equal(picked.length, 10);
  assert.deepEqual(picked.slice(0, 3).map(t => t.language), ["es", "es", "es"]);
  assert.deepEqual(picked.slice(3, 5).map(t => t.language), ["en", "en"]);
  assert.ok(picked.some(t => t.language === "ar"));
  assert.ok(picked.some(t => t.language === "fr"));
  assert.ok(picked.some(t => t.language === "pt"));
});

test("catalog filters preserve the type when opening same-name books", () => {
  assert.equal(catalogGroup("book", "book.manga"), "manga");
  assert.equal(catalogGroup("book", "book.manhwa"), "manga");
  assert.equal(catalogGroup("book", "book.light_novel"), "prose");
  assert.equal(catalogGroup("book", "book.comic"), "comic");
  assert.equal(groupMedia("prose"), "book");
});

test("the adult filter defaults to hidden and recognizes preview ratings and accented labels", () => {
  const storage = memoryStorage({"umd-profile:old:umd-hide-adult":"false"});
  assert.equal(hideAdult(storage),true);
  assert.equal(isAdultTitle({genres:["ERÓTICO"]}),true);
  assert.equal(isAdultTitle({categories:["Hentai"]}),true);
  assert.equal(isAdultTitle({contentRating:"NC-17"}),true);
  assert.equal(isAdultTitle({genres:["Romance"],contentRating:"PG-13"}),false);
  storage.setItem(adultFilterKey,"false");
  assert.equal(hideAdult(storage),false);
});

test("combined catalog uses local IDs and complements them with the server data", () => {
  const local = {syncId:"local", name:"La luna", mediaType:"book", subtype:"manga", description:"Local", genres:["mystery"]};
  const laterLocal = {...local, syncId:"later", name:"Otra obra"};
  const remote = {...local, syncId:"remote", description:"Remota", thumbnailRef:"/cover.webp", genres:["adventure"]};
  const novel = {...remote, syncId:"novel", subtype:"novel"};
  const laterRemote = {...remote, syncId:"next", name:"Otra obra"};
  const titleMap = unifyCatalog([local], [remote, remote, novel, laterRemote], {remote:local,next:laterLocal});
  assert.deepEqual([...titleMap.keys()], ["local","novel","later"]);
  assert.deepEqual(titleMap.get("local"), {
    local:true, remoteId:"remote", item:{...local,thumbnailRef:"/cover.webp",genres:["mystery","adventure"]},
  });
  assert.equal(titleMap.get("novel").local,false);
  assert.equal(titleMap.get("later").local,true);
});

test("two server editions mapped to one local title keep their own artwork and release year", () => {
  const local = {syncId:"local", name:"Dune", mediaType:"movie", subtype:"movie"};
  const original = {...local, syncId:"original", releaseYear:1984, thumbnailRef:"/1984.webp"};
  const remake = {...local, syncId:"remake", releaseYear:2021, thumbnailRef:"/2021.webp"};
  const matches = {original:local, remake:local};
  for (const editions of [[original, remake], [remake, original]]) {
    const results = unifyCatalog([], editions, matches);
    assert.equal(results.size, 2);
    assert.deepEqual(results.get("original").item, original);
    assert.deepEqual(results.get("remake").item, remake);
  }
  const exact = {...original, syncId:"local"};
  const results = unifyCatalog([local], [remake, exact], matches);
  assert.equal(results.get("local").local, true);
  assert.equal(results.get("local").item.thumbnailRef, original.thumbnailRef);
  assert.equal(results.get("remake").remoteId, "remake");
});

test("remoteUrl rejects credentials and non-HTTP(S) schemes", () => {
  assert.equal(remoteUrl("https://example.com/poster.jpg"), "https://example.com/poster.jpg");
  assert.equal(remoteUrl("http://127.0.0.1:9005/a.png"), "http://127.0.0.1:9005/a.png");
  assert.equal(remoteUrl("https://user:pass@example.com/poster.jpg"), null);
  assert.equal(remoteUrl("https://user@example.com/poster.jpg"), null);
  assert.equal(remoteUrl("javascript:alert(1)"), null);
  assert.equal(remoteUrl("data:image/png;base64,AAAA"), null);
  assert.equal(remoteUrl("asset://localhost/file.mp4"), null);
  assert.equal(remoteUrl(null), null);
});

test("mediaUrl allows HTTP(S), asset, and umdstream URLs without credentials", () => {
  assert.equal(mediaUrl("https://cdn.example.com/video.m3u8"), "https://cdn.example.com/video.m3u8");
  assert.equal(mediaUrl("http://asset.localhost/C%3A%5Cvideo.mp4"), "http://asset.localhost/C%3A%5Cvideo.mp4");
  assert.equal(mediaUrl("http://umdstream.localhost/1/0"), "http://umdstream.localhost/1/0");
  assert.equal(mediaUrl("asset://localhost/%2Ftmp%2Fbook.pdf"), "asset://localhost/%2Ftmp%2Fbook.pdf");
  assert.equal(mediaUrl("umdstream://localhost/stream/1"), "umdstream://localhost/stream/1");
  assert.equal(mediaUrl("https://secret:token@cdn.example.com/v.mp4"), null);
  assert.equal(mediaUrl("asset://user@localhost/tmp/v.mp4"), null);
  assert.equal(mediaUrl("file:///etc/passwd"), null);
  assert.equal(mediaUrl("javascript:void(0)"), null);
});

test("safeEpubImage only accepts non-SVG data:image/ URIs", () => {
  assert.equal(safeEpubImage("data:image/png;base64,iVBORw0KGgo="), "data:image/png;base64,iVBORw0KGgo=");
  assert.equal(safeEpubImage("DATA:IMAGE/JPEG;base64,/9j/4AAQ"), "DATA:IMAGE/JPEG;base64,/9j/4AAQ");
  assert.equal(safeEpubImage("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4="), null);
  assert.equal(safeEpubImage("data:image/svg+xml,<svg onload=alert(1)>"), null);
  assert.equal(safeEpubImage("https://example.com/image.png"), null);
  assert.equal(safeEpubImage("javascript:alert(1)"), null);
});

test("isHttpsUrl matches case-insensitively", () => {
  assert.equal(isHttpsUrl("https://example.com"), true);
  assert.equal(isHttpsUrl("HTTPS://example.com/live"), true);
  assert.equal(isHttpsUrl("  HtTpS://example.com "), true);
  assert.equal(isHttpsUrl("http://example.com"), false);
  assert.equal(isHttpsUrl("javascript:https://example.com"), false);
});

test("safeMediaClass allowlists known media types", () => {
  assert.equal(safeMediaClass("movie"), "movie");
  assert.equal(safeMediaClass("BOOK"), "book");
  assert.equal(safeMediaClass(" audio "), "audio");
  assert.equal(safeMediaClass("movie injected-class"), "other");
  assert.equal(safeMediaClass("__proto__"), "other");
  assert.equal(safeMediaClass(undefined), "other");
});

test("nativeSourceUrl converts local and Windows UNC asset paths properly", () => {
  assert.equal(
    nativeSourceUrl("http://asset.localhost/C%3A%5CUsers%5Ctest%20user%5Cvideo.mp4"),
    "file:///C:/Users/test%20user/video.mp4",
  );
  assert.equal(
    nativeSourceUrl("http://asset.localhost/%5C%5Cserver%5Cshare%5Cmy%20file.mp4"),
    "file://server/share/my%20file.mp4",
  );
  assert.equal(
    nativeSourceUrl("http://asset.localhost/%5C%5C%3F%5CUNC%5Cnas%5Cmovies%5Cclip.mkv"),
    "file://nas/movies/clip.mkv",
  );
  assert.equal(
    nativeSourceUrl("asset://localhost/%2Fhome%2Fuser%2Ffilm.mp4"),
    "file:///home/user/film.mp4",
  );
  assert.equal(
    nativeSourceUrl("https://example.com/stream.m3u8"),
    "https://example.com/stream.m3u8",
  );
});

test("per-profile preferences isolate profiles, preserve legacy fallback, and clean up on delete", () => {
  const storage = memoryStorage({
    "umd-ui-language": "en",
    "umd-hide-adult": "true",
    "provider-favorite-jkanime": "true",
  });

  // Fallback read of legacy global key when profile-scoped key is unset.
  assert.equal(getProfilePref("p1", "umd-hide-adult", storage), "true");
  assert.deepEqual(preferredProvidersForProfile("p1", storage), ["jkanime"]);

  // Writes target only the active profile and do not leak to other profiles.
  setProfilePref("p1", "umd-hide-adult", "false", storage);
  setProfilePref("p1", "provider-favorite-jkanime", "false", storage);
  setProfilePref("p1", "provider-favorite-manhwaweb", "true", storage);
  setProfilePref("p1", "umd-video-engine", "vlc", storage);
  setProfilePref("p1", "reader-speed", "2", storage);

  assert.equal(getProfilePref("p1", "umd-hide-adult", storage), "false");
  assert.equal(getProfilePref("p2", "umd-hide-adult", storage), "true");
  assert.deepEqual(preferredProvidersForProfile("p1", storage), ["manhwaweb"]);
  assert.deepEqual(preferredProvidersForProfile("p2", storage), ["jkanime"]);
  assert.equal(getProfilePref("p1", "umd-video-engine", storage), "vlc");
  assert.equal(getProfilePref("p2", "umd-video-engine", storage), null);
  assert.equal(storage.getItem(profilePrefKey("p1", "reader-speed")), "2");

  // Deleting p1 removes all p1 keys without touching global or p2 keys.
  setProfilePref("p2", "reader-speed", "3", storage);
  clearProfilePrefs("p1", storage);
  assert.equal(storage.getItem(profilePrefKey("p1", "umd-hide-adult")), null);
  assert.equal(storage.getItem(profilePrefKey("p1", "umd-video-engine")), null);
  assert.equal(storage.getItem(profilePrefKey("p1", "reader-speed")), null);
  assert.equal(storage.getItem(profilePrefKey("p2", "reader-speed")), "3");
  assert.equal(storage.getItem("umd-ui-language"), "en");
});

test("provider availability respects profile overrides and keeps priority when re-enabled", () => {
  const storage = memoryStorage({
    "provider-enabled-jkanime": "false",
    "provider-favorite-jkanime": "true",
  });
  assert.equal(providerEnabled("p1", "manhwaweb", storage), true);
  assert.deepEqual(preferredProvidersForProfile("p1", storage), []);

  setProfilePref("p1", "provider-enabled-jkanime", "true", storage);
  setProfilePref("p1", "provider-enabled-json-example", "false", storage);
  assert.deepEqual(disabledProvidersForProfile("p1", storage), ["json-example"]);
  assert.deepEqual(disabledProvidersForProfile("p2", storage), ["jkanime"]);
  assert.deepEqual(preferredProvidersForProfile("p1", storage), ["jkanime"]);

  setProfilePref(null, "provider-enabled-torrent-feed", "false", storage);
  setProfilePref("p1", "provider-enabled-torrent-feed-archivo", "false", storage);
  assert.equal(providerEnabled("p1", "torrent-feed-videos", storage), true);
  assert.equal(providerEnabled("p2", "torrent-feed-archivo", storage), true);
  assert.deepEqual(disabledProvidersForProfile(null, storage), ["jkanime", "torrent-feed"]);
  assert.ok(disabledProvidersForProfile("p1", storage).includes("torrent-feed-archivo"));

  setProfilePref("p1", "provider-enabled-capibaratraductor", "true", storage);
  setProfilePref("p1", "provider-favorite-capibaratraductor", "true", storage);
  assert.equal(providerEnabled("p1", "capibaratraductor", storage), false);
  assert.ok(!preferredProvidersForProfile("p1", storage).includes("capibaratraductor"));
});

test("book provider selector defaults to the newest numeric chapter, flags latest, and filters per provider", () => {
  assert.equal(canonicalChapterKey("01.50"), "1.5");
  assert.equal(canonicalChapterKey("007"), "7");
  assert.equal(chapterNumericValue("12.5"), 12.5);
  assert.equal(chapterNumericValue("Cap. 498"), 498);

  const makeEntry = (displayNumber) => ({
    target: { unitKind: "chapter", displayNumber, seasonNumber: null },
    sources: [],
  });
  const entries = ["1", "2", "10", "10.5", "11", "120", "498"].map(makeEntry);
  const knownNames = new Map([
    ["olympusxyz", "OlympusXYZ"],
    ["manhwaweb", "ManhwaWeb"],
    ["zonatmo", "ZonaTMO"],
    ["jkanime", "JKAnime"],
  ]);
  const providers = buildBookProviders({
    entries,
    onlineProviders: {
      olympusxyz: "hero",
      manhwaweb: "hero-mw",
      zonatmo: "hero-tmo",
      jkanime: "ignored-video",
    },
    providerUnits: {
      olympusxyz: ["1", "2", "10", "120"],
      manhwaweb: ["1", "2", "10", "10.5", "11", "120", "498"],
    },
    knownNames,
    providerOrder: ["olympusxyz", "manhwaweb", "zonatmo", "jkanime"],
    isEnabled: () => true,
    isBookProvider: id => id !== "jkanime",
  });

  assert.deepEqual(providers.map(p => p.id), ["olympusxyz", "manhwaweb", "zonatmo"]);
  const olympus = providers.find(p => p.id === "olympusxyz");
  const manhwaweb = providers.find(p => p.id === "manhwaweb");
  const zonatmo = providers.find(p => p.id === "zonatmo");

  assert.equal(olympus.count, 4);
  assert.equal(olympus.latestNumber, 120);
  assert.equal(olympus.isLatest, false);

  assert.equal(manhwaweb.count, 7);
  assert.equal(manhwaweb.latestNumber, 498);
  assert.equal(manhwaweb.latestDisplay, "498");
  assert.equal(manhwaweb.isLatest, true);

  assert.equal(zonatmo.knownChapters, null);
  assert.equal(zonatmo.isLatest, false);

  // Default auto-selection picks the provider with the highest numeric chapter.
  assert.deepEqual(selectBookProvider(providers, undefined, true), { id: "manhwaweb", auto: true });
  // If previously auto-selected on "all" or an older provider before providerUnits arrived, upgrades to newest.
  assert.deepEqual(selectBookProvider(providers, ALL_BOOK_PROVIDERS, true), { id: "manhwaweb", auto: true });
  assert.deepEqual(selectBookProvider(providers, "olympusxyz", true), { id: "manhwaweb", auto: true });
  // Manual user choice (including "all") is preserved.
  assert.deepEqual(selectBookProvider(providers, "olympusxyz", false), { id: "olympusxyz", auto: false });
  assert.deepEqual(selectBookProvider(providers, ALL_BOOK_PROVIDERS, false), { id: ALL_BOOK_PROVIDERS, auto: false });

  // Filtering returns only the selected provider's chapters, or all chapters when "all" is active.
  assert.deepEqual(
    filterEntriesForBookProvider(entries, olympus).map(e => e.target.displayNumber),
    ["1", "2", "10", "120"],
  );
  assert.deepEqual(
    filterEntriesForBookProvider(entries, manhwaweb).map(e => e.target.displayNumber),
    ["1", "2", "10", "10.5", "11", "120", "498"],
  );
  assert.equal(filterEntriesForBookProvider(entries, undefined).length, entries.length);
  // Unrefreshed provider without providerUnits falls back to all entries until refreshed.
  assert.equal(filterEntriesForBookProvider(entries, zonatmo).length, entries.length);

  // When no provider has numeric chapters assigned yet, defaults to "all" (Todos).
  const unindexed = buildBookProviders({
    entries,
    onlineProviders: { olympusxyz: "hero", manhwaweb: "hero-mw" },
    knownNames,
    providerOrder: ["olympusxyz", "manhwaweb"],
    isEnabled: () => true,
    isBookProvider: () => true,
  });
  assert.deepEqual(selectBookProvider(unindexed, undefined, true), { id: ALL_BOOK_PROVIDERS, auto: true });
});

test("locale.ts ui() guards prototype keys with Object.hasOwn and translates English strings", async () => {
  const prevStorage = globalThis.localStorage;
  const prevNav = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  globalThis.localStorage = memoryStorage({"umd-ui-language": "en"});
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: {languages: ["en-US"], language: "en-US"},
  });
  try {
    const {ui, localizeDiagnostic} = await import("../src/locale.ts");
    for (const protoKey of ["toString", "constructor", "valueOf", "hasOwnProperty", "__proto__"]) {
      assert.equal(ui(protoKey), protoKey);
    }
    assert.equal(ui("Ver en UMD"), "Watch in UMD");
    assert.equal(ui("Audio"), "Audio");
    assert.equal(ui("El filtro +18 ocultó esta ficha."), "The +18 filter hid this title.");
    assert.equal(ui("En progreso"), "In progress");
    assert.equal(ui("Pista ") + "3", "Track 3");
    assert.equal(ui("Capítulo de audio ") + "2", "Audio chapter 2");
    assert.equal(ui("Se importó 1 título."), "Imported 1 title.");
    assert.equal(ui("Se importaron {0} títulos.", 4), "Imported 4 titles.");
    assert.equal(localizeDiagnostic("El archivo no es un instalador MSI válido."), "This file is not a valid MSI installer.");
    assert.equal(localizeDiagnostic("toString"), "toString");
  } finally {
    if (prevStorage === undefined) delete globalThis.localStorage;
    else globalThis.localStorage = prevStorage;
    if (prevNav) Object.defineProperty(globalThis, "navigator", prevNav);
  }
});

test("every dialog.showModal() in desktop src is guarded against already-open dialogs", () => {
  const srcDir = new URL("../src/", import.meta.url);
  for (const file of readdirSync(srcDir)) {
    if (!file.endsWith(".ts")) continue;
    const text = readFileSync(new URL(file, srcDir), "utf8");
    const lines = text.split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      if (!line.includes(".showModal()")) continue;
      const context = lines.slice(Math.max(0, i - 3), i + 1).join(" ");
      assert.match(context, /if\s*\(\s*!?\w+\.open\s*\)/, `Unchecked showModal() in ${file}:${i + 1}`);
    }
  }
});
