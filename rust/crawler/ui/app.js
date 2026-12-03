"use strict";

const invoke = (cmd, args = {}) => window.__TAURI__.core.invoke(cmd, args);
const byId = id => document.getElementById(id);
const fmt = new Intl.NumberFormat("es-AR");
const fmtDate = value => (value ? new Date(value).toLocaleString("es-AR") : "—");

const LABELS = {
  disabled: "Deshabilitado",
  ready: "Listo",
  running: "Extrayendo",
  ok: "Completado",
  pending: "Pendiente",
  attention: "Revisar",
  backoff: "En espera",
  needs_webview: "Requiere WebView",
  info: "Info",
  warning: "Aviso",
  error: "Error",
  started: "Iniciado",
  completed: "Completado",
  cancelled: "Detenido",
  opened: "Abierto",
  detected: "Detectado",
  reset: "Reiniciado",
  cleared: "Vaciado",
  skipped: "Omitido",
  failed: "Falló",
  run: "Ejecución",
  provider: "Proveedor",
  webview: "WebView",
  manual: "Página manual",
  updates: "Novedades",
  discovery: "Catálogo",
  detail: "Detalle",
  circuit: "Límite de fallos",
  export: "Exportación",
  catalog: "Catálogo",
  challenge_or_access_denied: "Verificación / acceso denegado",
  throttled: "Límite del proveedor",
  timeout: "Tiempo agotado",
  network: "Error de red",
  not_found: "No encontrado",
  parse_or_storage_error: "Lectura / formato",
  unsupported: "No compatible"
};

const label = value => LABELS[value] || value || "—";

function badge(value) {
  const el = document.createElement("span");
  el.className = "badge";
  el.textContent = label(value);
  if (["ok", "completed", "ready", "opened", "detected"].includes(value)) el.dataset.tone = "good";
  else if (["running", "started"].includes(value)) el.dataset.tone = "running";
  else if (["warning", "backoff", "needs_webview", "pending", "cancelled"].includes(value)) el.dataset.tone = "warning";
  else if (["error", "attention", "failed"].includes(value)) el.dataset.tone = "error";
  return el;
}

function showError(message) {
  const el = byId("error-banner");
  el.textContent = message || "";
  el.hidden = !message;
}

function showStatus(message) {
  const el = byId("status-banner");
  el.textContent = message || "";
  el.hidden = !message;
}

let pollTimer = null;
let isRunning = false;
let webviewOpen = false;
let savingParallel = false;
let savingProviders = new Set();
let providerNames = new Map();
let uploadServer;
let savingUpload = false;
let uploadFormError = "";

function bytesText(n) {
  const units = ["B", "KiB", "MiB", "GiB"];
  let i = 0;
  let value = n;
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i++;
  }
  return `${fmt.format(Math.round(value * 10) / 10)} ${units[i]}`;
}

function cell(row, content) {
  const td = document.createElement("td");
  if (content instanceof Node) td.append(content);
  else td.textContent = content;
  row.append(td);
  return td;
}

function render(snapshot) {
  isRunning = Boolean(snapshot.live.running);
  webviewOpen = Boolean(snapshot.webviewHost);
  providerNames = new Map(snapshot.providers.map(p => [p.id, p.name]));

  const enabledCount = snapshot.providers.filter(p => p.enabled).length;
  const dueTotal = snapshot.providers.filter(p => p.enabled).reduce((acc, p) => acc + p.due, 0);
  const failedTotal = snapshot.providers.filter(p => p.enabled).reduce((acc, p) => acc + p.failedTitles, 0);

  byId("stat-titles").textContent = fmt.format(snapshot.catalogTitles);
  byId("stat-revision").textContent = `Revisión ${fmt.format(snapshot.catalogRevision)} · ${fmtDate(snapshot.catalogUpdatedAt)}`;
  byId("stat-enabled").textContent = `${fmt.format(enabledCount)} / ${snapshot.providers.length}`;
  byId("stat-pending").textContent = `${fmt.format(dueTotal)} / ${fmt.format(failedTotal)}`;
  byId("stat-run-counts").textContent = `Pasada actual: ${fmt.format(snapshot.live.updatedInRun)} actualizados · ${fmt.format(snapshot.live.failuresInRun)} fallos`;
  byId("stat-webview").textContent = snapshot.webviewHost ? snapshot.webviewHost : "Cerrada";
  const urlEl = byId("stat-webview-url");
  if (snapshot.webviewUrl) {
    try {
      const parsed = new URL(snapshot.webviewUrl);
      urlEl.textContent = `${parsed.pathname}${parsed.search}`;
    } catch {
      urlEl.textContent = snapshot.webviewUrl;
    }
    urlEl.title = snapshot.webviewUrl;
    urlEl.hidden = false;
  } else {
    urlEl.textContent = "";
    urlEl.title = "";
    urlEl.hidden = true;
  }
  const autoBox = byId("opt-auto-manual");
  if (document.activeElement !== autoBox) {
    autoBox.checked = Boolean(snapshot.autoScrapeManual);
  }
  const adBox = byId("opt-block-ads");
  if (!adBox.disabled) adBox.checked = Boolean(snapshot.blockWebviewAds);
  byId("btn-scrape-page").disabled = !snapshot.webviewHost;
  byId("btn-close-webview").disabled = !snapshot.webviewHost;
  byId("data-dir").textContent = `Datos locales: ${snapshot.dataDirectory}`;

  const parallelSelect = byId("opt-parallel");
  if (!savingParallel) parallelSelect.value = String(snapshot.parallelWebviews);
  parallelSelect.disabled = isRunning || savingParallel;

  const activeProviders = snapshot.live.activeProviders;
  const activeCount = Object.keys(activeProviders).length;
  const runBadge = byId("run-badge");
  if (activeCount > 0) {
    runBadge.textContent = `Extrayendo ${activeCount} ${activeCount === 1 ? "proveedor" : "proveedores"}`;
  } else {
    runBadge.textContent = isRunning ? snapshot.live.activeProviderName || "Extrayendo…" : "En reposo";
  }
  runBadge.dataset.tone = isRunning ? "running" : "neutral";

  byId("btn-start").disabled = isRunning || savingParallel || enabledCount === 0;
  byId("btn-stop").disabled = !isRunning;
  byId("btn-export").disabled = snapshot.catalogTitles === 0;
  byId("btn-clear").disabled = isRunning || snapshot.catalogTitles === 0;
  renderUpload(snapshot.upload);

  if (snapshot.live.message) {
    const suffix = snapshot.live.currentItem ? ` (${snapshot.live.currentItem})` : "";
    showStatus(`${snapshot.live.message}${suffix}`);
  }

  renderProviders(snapshot.providers, activeProviders);
  renderEvents(snapshot.events);
  schedulePoll();
}

function renderUpload(upload) {
  const server = byId("upload-server");
  if (uploadServer !== upload.server && document.activeElement !== server) server.value = upload.server || "";
  uploadServer = upload.server;
  byId("upload-connect").textContent = upload.server ? "Actualizar conexión" : "Conectar";
  byId("upload-disconnect").hidden = !upload.server;
  const status = upload.server
    ? `Envío a ${upload.server} · ${fmt.format(upload.pending)} pendientes`
    : "Envío directo desactivado.";
  const output = byId("upload-status");
  if (output.textContent !== status) output.textContent = status;
  const error = byId("upload-error");
  const message = uploadFormError || upload.error || "";
  if (error.textContent !== message) error.textContent = message;
  error.hidden = !message;
}

async function configureUpload(disconnect) {
  if (savingUpload) return;
  savingUpload = true;
  uploadFormError = "";
  for (const id of ["upload-connect", "upload-disconnect", "upload-server", "upload-key"]) byId(id).disabled = true;
  try {
    await invoke("crawler_set_upload", disconnect
      ? {server: null, key: null}
      : {server: byId("upload-server").value, key: byId("upload-key").value});
    byId("upload-key").value = "";
  } catch (error) {
    uploadFormError = String(error);
  } finally {
    for (const id of ["upload-connect", "upload-disconnect", "upload-server", "upload-key"]) byId(id).disabled = false;
    savingUpload = false;
    await refresh();
  }
}
byId("upload-form").addEventListener("submit", event => { event.preventDefault(); void configureUpload(false); });
byId("upload-disconnect").addEventListener("click", () => void configureUpload(true));

function renderProviders(providers, activeProviders) {
  const activeEl = document.activeElement;
  if (activeEl?.dataset.providerEdit || savingProviders.size > 0) return;

  const frag = document.createDocumentFragment();
  for (const p of providers) {
    const tr = document.createElement("tr");
    const progress = activeProviders[p.id];

    const toggleWrap = document.createElement("label");
    toggleWrap.className = "check";
    const toggle = document.createElement("input");
    toggle.type = "checkbox";
    toggle.checked = p.enabled;
    toggle.disabled = isRunning;
    toggle.ariaLabel = `Habilitar WebView para ${p.name}`;
    const toggleText = document.createElement("span");
    toggleText.textContent = p.enabled ? "Activo" : "No";
    toggleWrap.append(toggle, toggleText);
    cell(tr, toggleWrap);

    const nameCell = cell(tr, p.name);
    if (p.backfillComplete) {
      const sub = document.createElement("span");
      sub.className = "sub";
      sub.textContent = "Catálogo recorrido";
      nameCell.append(sub);
    }

    const statusCell = cell(tr, badge(p.status));
    if (progress || p.failureKind) {
      const sub = document.createElement("span");
      sub.className = "sub";
      sub.textContent = progress
        ? [label(progress.stage), progress.currentItem].filter(Boolean).join(" · ")
        : label(p.failureKind);
      statusCell.append(sub);
    }

    cell(tr, `${fmt.format(p.discovered)} / ${fmt.format(p.loaded)}`);
    cell(tr, `${fmt.format(p.due)} / ${fmt.format(p.failedTitles)}`);

    const intervalInput = document.createElement("input");
    intervalInput.type = "number";
    intervalInput.min = "1";
    intervalInput.max = "60";
    intervalInput.value = String(p.intervalSeconds);
    intervalInput.disabled = isRunning;
    intervalInput.dataset.providerEdit = p.id;
    intervalInput.ariaLabel = `Intervalo de ${p.name}`;
    cell(tr, intervalInput);

    const pagesInput = document.createElement("input");
    pagesInput.type = "number";
    pagesInput.min = "1";
    pagesInput.max = "100";
    pagesInput.value = String(p.pagesPerRun);
    pagesInput.disabled = isRunning;
    pagesInput.dataset.providerEdit = p.id;
    pagesInput.ariaLabel = `Páginas por pasada de ${p.name}`;
    cell(tr, pagesInput);

    const saveRow = async () => {
      const interval = Math.max(1, Math.min(60, Number(intervalInput.value) || 2));
      const pages = Math.max(1, Math.min(100, Number(pagesInput.value) || 2));
      savingProviders.add(p.id);
      try {
        await invoke("crawler_set_provider", {
          providerId: p.id,
          enabled: toggle.checked,
          intervalSeconds: interval,
          pagesPerRun: pages
        });
        showError("");
      } catch (err) {
        showError(String(err));
      } finally {
        savingProviders.delete(p.id);
        await refresh();
      }
    };
    toggle.addEventListener("change", saveRow);
    intervalInput.addEventListener("change", saveRow);
    pagesInput.addEventListener("change", saveRow);

    const actions = document.createElement("div");
    actions.className = "row-actions";

    const openBtn = document.createElement("button");
    openBtn.type = "button";
    openBtn.className = "secondary small";
    openBtn.textContent = progress ? "Mostrar WebView" : "Abrir WebView";
    openBtn.addEventListener("click", async () => {
      openBtn.disabled = true;
      try {
        await invoke("crawler_open_webview", { providerId: p.id });
        showError("");
        await refresh();
      } catch (err) {
        showError(String(err));
      } finally {
        openBtn.disabled = false;
      }
    });

    const runOneBtn = document.createElement("button");
    runOneBtn.type = "button";
    runOneBtn.className = "small";
    runOneBtn.textContent = "Extraer";
    runOneBtn.disabled = isRunning || savingParallel || !p.enabled;
    runOneBtn.title = p.enabled ? "Extraer solo este proveedor" : "Habilitalo primero en la columna Usar WebView";
    runOneBtn.addEventListener("click", () => startCrawl(p.id));

    const resetBtn = document.createElement("button");
    resetBtn.type = "button";
    resetBtn.className = "secondary small";
    resetBtn.textContent = "Reiniciar";
    resetBtn.disabled = isRunning;
    resetBtn.addEventListener("click", async () => {
      try {
        await invoke("crawler_reset_provider", { providerId: p.id });
        showError("");
        await refresh();
      } catch (err) {
        showError(String(err));
      }
    });

    actions.append(openBtn, runOneBtn, resetBtn);
    cell(tr, actions);
    frag.append(tr);
  }
  byId("providers-body").replaceChildren(frag);
}

function renderEvents(events) {
  const frag = document.createDocumentFragment();
  for (const ev of events) {
    const tr = document.createElement("tr");
    cell(tr, fmtDate(ev.occurredAt));
    cell(tr, badge(ev.level));
    cell(tr, ev.providerId ? (providerNames.get(ev.providerId) || ev.providerId) : "Extractor");
    cell(tr, label(ev.stage));
    cell(tr, `${label(ev.status)}${ev.httpStatus ? ` · HTTP ${ev.httpStatus}` : ""}`);
    cell(tr, ev.message);
    frag.append(tr);
  }
  byId("events-body").replaceChildren(frag);
  byId("no-events").hidden = events.length > 0;
}

async function refresh() {
  try {
    const snap = await invoke("crawler_snapshot");
    render(snap);
  } catch (err) {
    showError(String(err));
  }
}

function schedulePoll() {
  clearTimeout(pollTimer);
  pollTimer = setTimeout(() => {
    void refresh();
  }, isRunning ? 1500 : (webviewOpen ? 2000 : 8000));
}

async function startCrawl(providerId = null) {
  if (savingParallel) return;
  showError("");
  try {
    await invoke("crawler_start", {
      providerId,
      retryFailures: byId("opt-retry").checked
    });
    await refresh();
  } catch (err) {
    showError(String(err));
  }
}

byId("btn-start").addEventListener("click", () => startCrawl(null));

byId("opt-parallel").addEventListener("change", async event => {
  const select = event.currentTarget;
  savingParallel = true;
  select.disabled = true;
  byId("btn-start").disabled = true;
  try {
    await invoke("crawler_set_parallel_webviews", { count: Number(select.value) });
    showError("");
  } catch (err) {
    showError(String(err));
  } finally {
    savingParallel = false;
    select.disabled = isRunning;
    await refresh();
  }
});

byId("btn-stop").addEventListener("click", async () => {
  try {
    await invoke("crawler_stop");
    await refresh();
  } catch (err) {
    showError(String(err));
  }
});

byId("opt-auto-manual").addEventListener("change", async () => {
  const enabled = byId("opt-auto-manual").checked;
  try {
    await invoke("crawler_set_auto_scrape_manual", { enabled });
    showError("");
    showStatus(enabled
      ? "Extracción automática al cambiar de página activada."
      : "Extracción automática al cambiar de página desactivada.");
  } catch (err) {
    showError(String(err));
  }
});

byId("opt-block-ads").addEventListener("change", async event => {
  const checkbox = event.currentTarget;
  checkbox.disabled = true;
  try {
    await invoke("crawler_set_block_webview_ads", { enabled: checkbox.checked });
    showError("");
    showStatus("El cambio se aplica al abrir las ventanas WebView.");
  } catch (err) {
    checkbox.checked = !checkbox.checked;
    showError(String(err));
  } finally {
    checkbox.disabled = false;
  }
});

byId("btn-scrape-page").addEventListener("click", async () => {
  const btn = byId("btn-scrape-page");
  btn.disabled = true;
  showError("");
  try {
    const msg = await invoke("crawler_scrape_current_page");
    showStatus(msg);
    await refresh();
  } catch (err) {
    showError(String(err));
  } finally {
    btn.disabled = !webviewOpen;
  }
});

byId("btn-close-webview").addEventListener("click", async () => {
  try {
    await invoke("crawler_close_webview");
    await refresh();
  } catch (err) {
    showError(String(err));
  }
});

byId("btn-export").addEventListener("click", async () => {
  const btn = byId("btn-export");
  btn.disabled = true;
  showError("");
  try {
    const res = await invoke("crawler_export_json", {
      pretty: byId("opt-pretty").checked
    });
    if (res.saved) {
      showStatus(`Exportados ${fmt.format(res.items)} títulos y ${fmt.format(res.thumbnails)} miniaturas adjuntas (${bytesText(res.bytes)}) en ${res.path}. Ya podés importarlo desde /admin.`);
    }
  } catch (err) {
    showError(String(err));
  } finally {
    await refresh();
  }
});

byId("btn-clear").addEventListener("click", async () => {
  if (!window.confirm("¿Vaciar el catálogo local y el progreso del extractor? No afecta al servidor.")) return;
  try {
    await invoke("crawler_clear_catalog");
    showStatus("Catálogo local vaciado.");
    await refresh();
  } catch (err) {
    showError(String(err));
  }
});

void refresh();
