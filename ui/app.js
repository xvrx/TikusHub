const { invoke } = window.__TAURI__.core;

const CANVAS_SCALE = 0.08;
const SNAP_DIST = 18;

let appConfig = null;
let brandConfig = null;
let localIps = [];
let runningAsAdmin = false;
let startupEnabled = false;
let selectedClientId = null;
let ctxClientId = null;
let currentLang = "en";

let hostStatus = {
  running: false,
  port: 24800,
  active_screen: "Host",
  cursor_locked: false,
  packets_per_sec: 0,
  connected_clients: [],
  logs: [],
};

let clientStatus = {
  connected: false,
  connecting: false,
  active_here: false,
  status_message: "Disconnected",
  screen_width: 1920,
  screen_height: 1080,
  packets_per_sec: 0,
  keep_awake_active: false,
  active_transport: "--",
  logs: [],
};

const $ = (id) => document.getElementById(id);

function t(key) {
  const dict = (window.TIKUSHUB_I18N && window.TIKUSHUB_I18N[currentLang]) || window.TIKUSHUB_I18N.en;
  return (dict && dict[key]) || (window.TIKUSHUB_I18N.en && window.TIKUSHUB_I18N.en[key]) || key;
}

function applyLanguage(lang) {
  currentLang = lang === "id" ? "id" : "en";
  $("btn-lang-en").classList.toggle("active", currentLang === "en");
  $("btn-lang-id").classList.toggle("active", currentLang === "id");

  document.querySelectorAll("[data-i18n]").forEach((el) => {
    const key = el.getAttribute("data-i18n");
    el.textContent = t(key);
  });
  document.querySelectorAll("[data-i18n-tip]").forEach((el) => {
    const key = el.getAttribute("data-i18n-tip");
    el.title = t(key);
  });
  document.querySelectorAll("[data-i18n-ph]").forEach((el) => {
    const key = el.getAttribute("data-i18n-ph");
    el.placeholder = t(key);
  });

  updateAdminBadge();
  updateAutostartButtons();
  refreshServiceStatus();
  syncQuickMousePanel();
  renderWhitelist();
  refreshLogButtons();
}

function refreshLogButtons() {
  $("btn-host-log-toggle").textContent = $("host-log-panel").classList.contains("collapsed")
    ? t("expand")
    : t("collapse");
  $("btn-client-log-toggle").textContent = $("client-log-panel").classList.contains("collapsed")
    ? t("expand")
    : t("collapse");
}

function enhanceNumberInputs() {
  document.querySelectorAll('input[type="number"]').forEach((input) => {
    if (input.parentElement && input.parentElement.classList.contains("num-wrap")) return;
    const wrap = document.createElement("div");
    wrap.className = "num-wrap";
    if (input.disabled) wrap.classList.add("is-disabled");

    input.parentNode.insertBefore(wrap, input);
    wrap.appendChild(input);

    const steppers = document.createElement("div");
    steppers.className = "num-steppers";

    const btnUp = document.createElement("button");
    btnUp.type = "button";
    btnUp.className = "num-step";
    btnUp.tabIndex = -1;
    btnUp.innerHTML = "&#9650;";
    btnUp.disabled = input.disabled;

    const btnDown = document.createElement("button");
    btnDown.type = "button";
    btnDown.className = "num-step";
    btnDown.tabIndex = -1;
    btnDown.innerHTML = "&#9660;";
    btnDown.disabled = input.disabled;

    const adjust = (dir) => {
      if (input.disabled) return;
      const step = parseFloat(input.step) || 1;
      const min = input.min !== "" ? parseFloat(input.min) : -Infinity;
      const max = input.max !== "" ? parseFloat(input.max) : Infinity;
      const cur = input.value === "" ? 0 : parseFloat(input.value);
      const decimals = (String(step).split(".")[1] || "").length;
      const raw = (isNaN(cur) ? 0 : cur) + dir * step;
      const clamped = Math.max(min, Math.min(max, raw));
      input.value = decimals > 0 ? clamped.toFixed(decimals) : String(Math.round(clamped));
      input.dispatchEvent(new Event("change", { bubbles: true }));
    };

    btnUp.onclick = () => adjust(1);
    btnDown.onclick = () => adjust(-1);

    steppers.appendChild(btnUp);
    steppers.appendChild(btnDown);
    wrap.appendChild(steppers);
  });
}

function setNumberInputDisabled(input, disabled) {
  input.disabled = disabled;
  const wrap = input.closest(".num-wrap");
  if (!wrap) return;
  wrap.classList.toggle("is-disabled", disabled);
  wrap.querySelectorAll(".num-step").forEach((b) => (b.disabled = disabled));
}

async function logUiError(err) {
  const scope = appConfig && appConfig.mode === "client" ? "client" : "host";
  try {
    await invoke("log_activity", { scope, message: `[Error] ${String(err)}` });
  } catch (_) {}
  await pollStatus();
}

async function init() {
  enhanceNumberInputs();

  brandConfig = await invoke("get_brand_config");
  const iconDataUrl = await invoke("get_brand_icon_data_url");
  applyBrandConfig(brandConfig, iconDataUrl);

  appConfig = await invoke("get_config");
  const cfgPath = await invoke("get_config_path");
  localIps = await invoke("get_local_ips");
  runningAsAdmin = await invoke("is_admin");
  startupEnabled = (await invoke("get_startup_enabled")) || !!appConfig.auto_start_in_tray;

  $("config-path-label").textContent = cfgPath;

  if (appConfig.host.host_screen.x === 0 && appConfig.host.host_screen.y === 0) {
    appConfig.host.host_screen.x = 180;
    appConfig.host.host_screen.y = 110;
  }

  if (appConfig.host.clients.length > 0) {
    selectedClientId = appConfig.host.clients[0].id;
  }

  populateInputs();
  updateLanBar();
  buildSegmentedMeters();
  buildPpsMeters();
  bindEvents();
  applyLanguage(appConfig.language || "en");
  setMode(appConfig.mode || "host");
  renderCanvas();
  renderWhitelist();
  syncQuickMousePanel();

  await pollStatus();
  setInterval(() => {
    if (!document.hidden) pollStatus();
  }, 650);
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) pollStatus();
  });
}

function applyBrandConfig(brand, iconDataUrl) {
  if (iconDataUrl && $("brand-icon")) {
    $("brand-icon").src = iconDataUrl;
  }
  if (!brand) return;
  const root = document.documentElement;
  if (brand.theme) {
    for (const [key, val] of Object.entries(brand.theme)) {
      root.style.setProperty(key, val);
    }
  }
  if (brand.fonts) {
    if (brand.fonts.mono) root.style.setProperty("--font-mono", brand.fonts.mono);
    if (brand.fonts.display) root.style.setProperty("--font-display", brand.fonts.display);
  }
  if (brand.windowTitle) document.title = brand.windowTitle;
  if (brand.appName) $("brand-name").textContent = brand.appName;
}

function updateAdminBadge() {
  const el = $("admin-notice");
  if (!el) return;
  if (runningAsAdmin) {
    el.textContent = t("adminOk");
    el.className = "admin-badge ok";
    el.disabled = true;
  } else {
    el.textContent = t("adminReq");
    el.className = "admin-badge warn";
    el.disabled = false;
  }
}

function updateAutostartButtons() {
  const label = startupEnabled ? t("startupOn") : t("startupOff");
  ["btn-host-autostart", "btn-client-autostart", "btn-settings-autostart"].forEach((id) => {
    const btn = $(id);
    if (!btn) return;
    btn.textContent = label;
    btn.classList.toggle("active-toggle", startupEnabled);
  });
}

function updateTransportButtons() {
  const mode = appConfig.client.transport || "udp";
  $("btn-tr-udp").classList.toggle("active", mode === "udp");
  $("btn-tr-tcp").classList.toggle("active", mode === "tcp");
  $("btn-tr-auto").classList.toggle("active", mode === "auto");
}

function populateInputs() {
  $("host-port").value = appConfig.host.port || 24800;
  $("host-password").value = appConfig.host.password || "";
  $("host-dead-corner").value = appConfig.host.dead_corner_px ?? 24;
  $("host-switch-delay").value = appConfig.host.switch_delay_ms ?? 0;
  $("host-clipboard").checked = appConfig.host.clipboard_sync !== false;

  $("client-ip").value = appConfig.client.server_ip || "127.0.0.1";
  $("client-port").value = appConfig.client.port || 24800;
  $("client-password").value = appConfig.client.password || "";
  $("client-name").value = appConfig.client.screen_name || "";
  $("client-clipboard").checked = appConfig.client.clipboard_sync !== false;
  $("client-reconnect").checked = appConfig.client.auto_reconnect !== false;
  $("client-keep-awake").checked = appConfig.client.keep_awake !== false;
  $("client-auto-accept").checked = appConfig.client.auto_accept_files !== false;
  $("client-retry-sec").value = appConfig.client.retry_interval_secs ?? 3;
  updateTransportButtons();
}

function updateLanBar() {
  const port = parseInt($("host-port").value, 10) || 24800;
  if (localIps.length > 0) {
    $("host-lan-ips").textContent = localIps.map((ip) => `${ip}:${port}`).join(" · ");
  } else {
    $("host-lan-ips").textContent = `127.0.0.1:${port}`;
  }
}

async function saveConfig() {
  appConfig.language = currentLang;
  appConfig.host.port = parseInt($("host-port").value, 10) || 24800;
  appConfig.host.password = $("host-password").value || null;
  appConfig.host.dead_corner_px = parseInt($("host-dead-corner").value, 10) || 0;
  appConfig.host.switch_delay_ms = parseInt($("host-switch-delay").value, 10) || 0;
  appConfig.host.clipboard_sync = $("host-clipboard").checked;

  appConfig.client.server_ip = $("client-ip").value.trim();
  appConfig.client.port = parseInt($("client-port").value, 10) || 24800;
  appConfig.client.password = $("client-password").value || null;
  appConfig.client.screen_name = $("client-name").value.trim();
  appConfig.client.clipboard_sync = $("client-clipboard").checked;
  appConfig.client.auto_reconnect = $("client-reconnect").checked;
  appConfig.client.keep_awake = $("client-keep-awake").checked;
  appConfig.client.auto_accept_files = $("client-auto-accept").checked;
  const retryVal = parseInt($("client-retry-sec").value, 10);
  appConfig.client.retry_interval_secs = Math.max(1, Math.min(300, isNaN(retryVal) ? 3 : retryVal));

  updateLanBar();
  updateSegmentedMeters();
  try {
    await invoke("save_app_config", { newConfig: appConfig });
  } catch (err) {
    await pollStatus();
  }
}

function setMode(mode) {
  appConfig.mode = mode;
  $("btn-mode-host").classList.toggle("active", mode === "host");
  $("btn-mode-client").classList.toggle("active", mode === "client");
  $("view-host").classList.toggle("active", mode === "host");
  $("view-client").classList.toggle("active", mode === "client");
}

function syncQuickMousePanel() {
  if (!appConfig) return;
  const client = appConfig.host.clients.find((c) => c.id === selectedClientId) || null;
  const inputs = [$("quick-sens"), $("quick-accel"), $("quick-smooth"), $("quick-scroll")];
  if (!client) {
    $("sel-client-label").textContent = t("selectClient");
    inputs.forEach((inp) => setNumberInputDisabled(inp, true));
    return;
  }
  $("sel-client-label").textContent = client.name;
  inputs.forEach((inp) => setNumberInputDisabled(inp, false));
  $("quick-sens").value = client.mouse_sensitivity ?? 1.6;
  $("quick-accel").value = client.mouse_acceleration ?? 0.35;
  $("quick-smooth").value = client.mouse_smoothing ?? 0.0;
  $("quick-scroll").value = client.scroll_sensitivity ?? 1.0;
}

function buildSegmentedMeters() {
  const makeBlocks = (containerId, onSelect) => {
    const el = $(containerId);
    el.innerHTML = "";
    for (let i = 1; i <= 10; i++) {
      const b = document.createElement("div");
      b.className = "seg-block";
      b.dataset.idx = i;
      b.onclick = () => onSelect(i);
      el.appendChild(b);
    }
  };

  makeBlocks("meter-delay", async (idx) => {
    const current = parseInt($("host-switch-delay").value, 10) || 0;
    const next = idx === 1 && current === 20 ? 0 : idx * 20;
    $("host-switch-delay").value = next;
    await saveConfig();
  });

  makeBlocks("meter-dead", async (idx) => {
    const current = parseInt($("host-dead-corner").value, 10) || 0;
    const next = idx === 1 && current === 10 ? 0 : idx * 10;
    $("host-dead-corner").value = next;
    await saveConfig();
    renderCanvas();
  });

  updateSegmentedMeters();
}

function updateSegmentedMeters() {
  const delayMs = parseInt($("host-switch-delay").value, 10) || 0;
  const deadPx = parseInt($("host-dead-corner").value, 10) || 0;
  $("meter-delay-val").textContent = `${delayMs} ms`;
  $("meter-dead-val").textContent = `${deadPx} px`;

  const delayLit = Math.min(10, Math.round(delayMs / 20));
  $("meter-delay")
    .querySelectorAll(".seg-block")
    .forEach((b, i) => b.classList.toggle("filled", i < delayLit));

  const deadLit = Math.min(10, Math.round(deadPx / 10));
  $("meter-dead")
    .querySelectorAll(".seg-block")
    .forEach((b, i) => {
      b.classList.toggle("filled", i < deadLit);
      b.classList.toggle("warn", i < deadLit && i >= 6);
    });
}

function buildPpsMeters() {
  ["host-pps-bars", "client-pps-bars"].forEach((id) => {
    const el = $(id);
    el.innerHTML = "";
    for (let i = 0; i < 12; i++) {
      const bar = document.createElement("div");
      bar.className = "pps-bar";
      bar.style.height = `${4 + Math.round((i / 11) * 10)}px`;
      el.appendChild(bar);
    }
  });
}

function updatePpsMeter(id, pps) {
  const el = $(id);
  if (!el) return;
  const lit = pps <= 0 ? 0 : Math.min(12, Math.max(1, Math.ceil(Math.log2(pps + 1) * 1.6)));
  el.querySelectorAll(".pps-bar").forEach((bar, i) => {
    bar.classList.toggle("active", i < lit);
  });
}

function showClientContextMenu(e, client) {
  e.preventDefault();
  e.stopPropagation();
  ctxClientId = client.id;
  selectedClientId = client.id;
  syncQuickMousePanel();

  const conn = hostStatus.connected_clients.find((cc) => cc.client_id === client.id);
  const menu = $("ctx-menu");
  $("ctx-header").textContent = `${client.name} (${conn ? conn.transport : "Offline"})`;
  const sendBtn = $("ctx-send-file");
  sendBtn.disabled = !conn;
  sendBtn.textContent = conn ? t("ctxSendFile") : t("ctxSendOffline");
  $("ctx-edit").textContent = t("ctxEdit");
  $("ctx-delete").textContent = t("ctxDelete");

  menu.classList.remove("hidden");
  const mw = menu.offsetWidth || 210;
  const mh = menu.offsetHeight || 130;
  const x = Math.min(e.clientX, window.innerWidth - mw - 8);
  const y = Math.min(e.clientY, window.innerHeight - mh - 8);
  menu.style.left = `${Math.max(4, x)}px`;
  menu.style.top = `${Math.max(4, y)}px`;
}

function hideContextMenu() {
  $("ctx-menu").classList.add("hidden");
  ctxClientId = null;
}

async function handleRegisterFirewall(triggerBtn) {
  const port = parseInt($("host-port").value, 10) || 24800;
  const appName = (brandConfig && brandConfig.appName) || "TikusHub";
  if (!runningAsAdmin) {
    const promptMsg = t("fwConfirm")
      .replace("{port}", String(port))
      .replace("{app}", appName);
    if (!window.confirm(promptMsg)) return;
  }
  try {
    const msg = await invoke("register_firewall_rule", { port });
    $("settings-fw-feedback").textContent = msg;
    $("settings-fw-feedback").className = "feedback-line";
    if (triggerBtn) flashButton(triggerBtn, t("fwApplied"));
    await pollStatus();
  } catch (err) {
    $("settings-fw-feedback").textContent = String(err);
    $("settings-fw-feedback").className = "feedback-line err";
    if (triggerBtn) flashButton(triggerBtn, t("adminReq"));
    await pollStatus();
  }
}

async function refreshServiceStatus() {
  const badge = $("settings-svc-status");
  const btnInstall = $("btn-settings-svc-install");
  const btnRemove = $("btn-settings-svc-remove");
  if (!badge) return;
  try {
    const st = await invoke("get_service_status");
    if (!st.supported) {
      badge.textContent = "Windows Only";
      badge.className = "admin-badge warn";
      btnInstall.disabled = true;
      btnRemove.disabled = true;
      return;
    }
    if (st.running && st.agent_connected) {
      badge.textContent = t("svcRunning");
      badge.className = "admin-badge ok";
      btnInstall.textContent = t("reinstallSvc");
      btnRemove.disabled = false;
    } else if (st.running) {
      badge.textContent = t("svcStarting");
      badge.className = "admin-badge warn";
      btnInstall.textContent = t("reinstallSvc");
      btnRemove.disabled = false;
    } else if (st.installed) {
      badge.textContent = t("svcStopped");
      badge.className = "admin-badge warn";
      btnInstall.textContent = t("reinstallSvc");
      btnRemove.disabled = false;
    } else {
      badge.textContent = t("svcNotInstalled");
      badge.className = "admin-badge warn";
      btnInstall.textContent = t("installSvc");
      btnRemove.disabled = true;
    }
  } catch (_) {}
}

async function handleInstallService() {
  if (!runningAsAdmin) {
    if (!window.confirm(t("svcConfirmInstall"))) return;
  }
  try {
    const msg = await invoke("install_lockscreen_service");
    $("settings-svc-feedback").textContent = msg;
    $("settings-svc-feedback").className = "feedback-line";
    setTimeout(refreshServiceStatus, 1800);
    setTimeout(refreshServiceStatus, 4000);
    await pollStatus();
  } catch (err) {
    $("settings-svc-feedback").textContent = String(err);
    $("settings-svc-feedback").className = "feedback-line err";
    await pollStatus();
  }
}

async function handleRemoveService() {
  if (!runningAsAdmin) {
    if (!window.confirm(t("svcConfirmRemove"))) return;
  }
  try {
    const msg = await invoke("uninstall_lockscreen_service");
    $("settings-svc-feedback").textContent = msg;
    $("settings-svc-feedback").className = "feedback-line";
    setTimeout(refreshServiceStatus, 1800);
    await pollStatus();
  } catch (err) {
    $("settings-svc-feedback").textContent = String(err);
    $("settings-svc-feedback").className = "feedback-line err";
    await pollStatus();
  }
}

async function handleToggleAutostart() {
  const next = !startupEnabled;
  try {
    startupEnabled = await invoke("set_auto_start_in_tray", { enabled: next });
    appConfig.auto_start_in_tray = startupEnabled;
    updateAutostartButtons();
    await pollStatus();
  } catch (err) {
    await logUiError(`Startup update failed: ${err}`);
  }
}

function bindEvents() {
  window.addEventListener("click", (e) => {
    if (!e.target.closest("#ctx-menu")) hideContextMenu();
  });
  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape") hideContextMenu();
  });

  $("ctx-send-file").onclick = async () => {
    const cid = ctxClientId;
    hideContextMenu();
    if (!cid) return;
    try {
      await invoke("host_pick_and_send_file", { clientId: cid });
      await pollStatus();
    } catch (err) {
      await pollStatus();
    }
  };
  $("ctx-edit").onclick = () => {
    const c = appConfig.host.clients.find((x) => x.id === ctxClientId);
    hideContextMenu();
    if (c) openClientModal(c);
  };
  $("ctx-delete").onclick = () => {
    const cid = ctxClientId;
    hideContextMenu();
    if (cid) deleteClient(cid);
  };

  $("btn-win-tray").onclick = () => invoke("win_hide_to_tray");
  $("btn-win-min").onclick = () => invoke("win_minimize");
  $("btn-win-max").onclick = () => invoke("win_toggle_maximize");
  $("btn-win-close").onclick = () => invoke("win_close");

  document.querySelector(".hud-topbar").addEventListener("dblclick", (e) => {
    if (e.target.closest(".no-drag")) return;
    invoke("win_toggle_maximize");
  });

  $("btn-lang-en").onclick = () => {
    applyLanguage("en");
    saveConfig();
  };
  $("btn-lang-id").onclick = () => {
    applyLanguage("id");
    saveConfig();
  };

  $("btn-mode-host").onclick = () => {
    setMode("host");
    saveConfig();
  };
  $("btn-mode-client").onclick = () => {
    setMode("client");
    saveConfig();
  };

  const setTransport = async (mode) => {
    appConfig.client.transport = mode;
    updateTransportButtons();
    await saveConfig();
  };
  $("btn-tr-udp").onclick = () => setTransport("udp");
  $("btn-tr-tcp").onclick = () => setTransport("tcp");
  $("btn-tr-auto").onclick = () => setTransport("auto");

  ["host-port", "host-password", "host-dead-corner", "host-switch-delay", "host-clipboard"].forEach(
    (id) => {
      $(id).addEventListener("change", async () => {
        await saveConfig();
        renderCanvas();
      });
    }
  );

  [
    "client-ip",
    "client-port",
    "client-password",
    "client-name",
    "client-clipboard",
    "client-reconnect",
    "client-keep-awake",
    "client-auto-accept",
    "client-retry-sec",
  ].forEach((id) => {
    $(id).addEventListener("change", saveConfig);
  });

  ["quick-sens", "quick-accel", "quick-smooth", "quick-scroll"].forEach((id) => {
    $(id).addEventListener("change", async () => {
      const c = appConfig.host.clients.find((x) => x.id === selectedClientId);
      if (!c) return;
      c.mouse_sensitivity = parseFloat($("quick-sens").value) || 1.6;
      c.mouse_acceleration = Math.max(0, parseFloat($("quick-accel").value) || 0);
      c.mouse_smoothing = Math.max(0, Math.min(0.85, parseFloat($("quick-smooth").value) || 0));
      c.scroll_sensitivity = parseFloat($("quick-scroll").value) || 1.0;
      await saveConfig();
      renderWhitelist();
    });
  });

  $("btn-host-autostart").onclick = handleToggleAutostart;
  $("btn-client-autostart").onclick = handleToggleAutostart;
  $("btn-settings-autostart").onclick = handleToggleAutostart;

  $("btn-reg-fw").onclick = () => handleRegisterFirewall($("btn-reg-fw"));
  $("btn-settings-fw-reg").onclick = () => handleRegisterFirewall($("btn-settings-fw-reg"));
  $("admin-notice").onclick = async () => {
    if (runningAsAdmin) return;
    try {
      await invoke("restart_as_admin");
    } catch (err) {
      await pollStatus();
    }
  };

  $("btn-copy-ip").onclick = () => {
    const port = appConfig.host.port || 24800;
    navigator.clipboard.writeText(`${localIps[0] || "127.0.0.1"}:${port}`);
    flashButton($("btn-copy-ip"), t("copied"));
  };

  $("btn-settings-fw-copy").onclick = () => {
    const port = appConfig.host.port || 24800;
    const cmd = `netsh advfirewall firewall add rule name="TikusHub (UDP)" dir=in action=allow protocol=UDP localport=${port} profile=any & netsh advfirewall firewall add rule name="TikusHub (TCP)" dir=in action=allow protocol=TCP localport=${port} profile=any`;
    navigator.clipboard.writeText(cmd);
    flashButton($("btn-settings-fw-copy"), t("copied"));
  };

  const openFolder = async () => {
    try {
      await invoke("open_received_folder");
    } catch (err) {
      await logUiError(`Open folder failed: ${err}`);
    }
  };
  $("btn-host-open-recv").onclick = openFolder;
  $("btn-host-tx-folder").onclick = openFolder;
  $("btn-client-open-recv").onclick = openFolder;

  const clearTx = async () => {
    await invoke("clear_completed_transfers");
    await pollStatus();
  };
  $("btn-host-tx-clear").onclick = clearTx;
  $("btn-client-tx-clear").onclick = clearTx;

  $("btn-client-send-file").onclick = async () => {
    await saveConfig();
    try {
      const res = await invoke("client_pick_and_send_file");
      if (res !== "CANCELLED") {
        flashButton($("btn-client-send-file"), "...");
      }
      await pollStatus();
    } catch (err) {
      await logUiError(`File send failed: ${err}`);
    }
  };

  $("btn-host-refresh-res").onclick = async () => {
    const [w, h] = await invoke("refresh_host_resolution");
    appConfig.host.host_screen.width = w;
    appConfig.host.host_screen.height = h;
    renderCanvas();
    flashButton($("btn-host-refresh-res"), `${w}×${h}`);
  };

  $("btn-center-canvas").onclick = async () => {
    const canvas = $("layout-canvas");
    const h = appConfig.host.host_screen;
    const hw = h.width * CANVAS_SCALE;
    const hh = h.height * CANVAS_SCALE;
    const targetX = Math.round((canvas.clientWidth - hw) / 2);
    const targetY = Math.round((canvas.clientHeight - hh) / 2);
    const dx = targetX - h.x;
    const dy = targetY - h.y;
    h.x = targetX;
    h.y = targetY;
    for (const c of appConfig.host.clients) {
      c.x = Math.round(c.x + dx);
      c.y = Math.round(c.y + dy);
    }
    await saveConfig();
    renderCanvas();
  };

  $("btn-cursor-lock").onclick = async () => {
    await invoke("toggle_cursor_lock");
    await pollStatus();
  };

  $("btn-host-toggle").onclick = async () => {
    await saveConfig();
    try {
      if (hostStatus.running) {
        await invoke("stop_host");
      } else {
        await invoke("start_host");
      }
    } catch (err) {
      // Backend already logs bind/port/hook error into Activity Log; refresh immediately
    }
    await pollStatus();
  };

  $("btn-client-toggle").onclick = async () => {
    await saveConfig();
    try {
      if (clientStatus.connected || clientStatus.connecting) {
        await invoke("disconnect_client");
      } else {
        await invoke("connect_client", { cfg: appConfig.client });
      }
    } catch (err) {
      // Backend logs connection errors into Activity Log
    }
    await pollStatus();
  };

  $("btn-client-sync-res").onclick = async () => {
    const [w, h] = await invoke("sync_client_resolution");
    $("client-res-readout").textContent = `${w}×${h}`;
    flashButton($("btn-client-sync-res"), `${w}×${h}`);
    await pollStatus();
  };

  $("btn-host-log-toggle").onclick = () => {
    $("host-log-panel").classList.toggle("collapsed");
    refreshLogButtons();
  };
  $("btn-client-log-toggle").onclick = () => {
    $("client-log-panel").classList.toggle("collapsed");
    refreshLogButtons();
  };

  $("btn-add-client").onclick = () => openClientModal(null);
  $("btn-modal-cancel").onclick = closeClientModal;
  $("btn-modal-x").onclick = closeClientModal;
  $("btn-modal-save").onclick = saveClientModal;

  $("btn-settings").onclick = () => {
    $("settings-modal").classList.remove("hidden");
    refreshServiceStatus();
  };
  $("btn-settings-close").onclick = () => $("settings-modal").classList.add("hidden");
  $("btn-settings-ok").onclick = () => $("settings-modal").classList.add("hidden");
  $("btn-settings-svc-install").onclick = handleInstallService;
  $("btn-settings-svc-remove").onclick = handleRemoveService;
}

function flashButton(btn, label) {
  const prev = btn.textContent;
  btn.textContent = label;
  setTimeout(() => {
    btn.textContent = prev;
  }, 1400);
}

function openClientModal(client) {
  $("modal-title").textContent = client ? t("modalEditTitle") : t("modalAddTitle");
  $("edit-id").value = client ? client.id : "";
  $("edit-name").value = client ? client.name : "Client-PC";
  $("edit-host").value = client ? client.host_or_ip : "192.168.1.";
  $("edit-width").value = client ? client.width : 1920;
  $("edit-height").value = client ? client.height : 1080;
  $("edit-dead-corner").value =
    client && client.dead_corner_px != null ? client.dead_corner_px : "";
  $("edit-sens").value = client && client.mouse_sensitivity != null ? client.mouse_sensitivity : 1.6;
  $("edit-accel").value =
    client && client.mouse_acceleration != null ? client.mouse_acceleration : 0.35;
  $("edit-smooth").value =
    client && client.mouse_smoothing != null ? client.mouse_smoothing : 0.0;
  $("edit-scroll").value =
    client && client.scroll_sensitivity != null ? client.scroll_sensitivity : 1.0;
  $("edit-enabled").checked = client ? client.enabled : true;
  $("client-modal").classList.remove("hidden");
}

function closeClientModal() {
  $("client-modal").classList.add("hidden");
}

async function saveClientModal() {
  const id = $("edit-id").value;
  const dcVal = $("edit-dead-corner").value.trim();
  const payload = {
    id: id || `client-${Date.now()}`,
    name: $("edit-name").value.trim() || "Client",
    host_or_ip: $("edit-host").value.trim() || "*",
    width: parseInt($("edit-width").value, 10) || 1920,
    height: parseInt($("edit-height").value, 10) || 1080,
    dead_corner_px: dcVal === "" ? null : parseInt(dcVal, 10),
    mouse_sensitivity: parseFloat($("edit-sens").value) || 1.6,
    mouse_acceleration: Math.max(0, parseFloat($("edit-accel").value) || 0),
    mouse_smoothing: Math.max(0, Math.min(0.85, parseFloat($("edit-smooth").value) || 0)),
    scroll_sensitivity: parseFloat($("edit-scroll").value) || 1.0,
    enabled: $("edit-enabled").checked,
    x: Math.round(appConfig.host.host_screen.x + appConfig.host.host_screen.width * CANVAS_SCALE),
    y: Math.round(appConfig.host.host_screen.y),
  };

  if (id) {
    const idx = appConfig.host.clients.findIndex((c) => c.id === id);
    if (idx >= 0) {
      payload.x = appConfig.host.clients[idx].x;
      payload.y = appConfig.host.clients[idx].y;
      appConfig.host.clients[idx] = payload;
    }
  } else {
    appConfig.host.clients.push(payload);
  }
  selectedClientId = payload.id;

  closeClientModal();
  await saveConfig();
  renderCanvas();
  renderWhitelist();
  syncQuickMousePanel();
}

async function deleteClient(id) {
  appConfig.host.clients = appConfig.host.clients.filter((c) => c.id !== id);
  if (selectedClientId === id) {
    selectedClientId = appConfig.host.clients[0] ? appConfig.host.clients[0].id : null;
  }
  await saveConfig();
  renderCanvas();
  renderWhitelist();
  syncQuickMousePanel();
}

let lastWhitelistSig = "";

function renderWhitelist(force = false) {
  if (!appConfig) return;
  const sig =
    currentLang +
    "|" +
    (selectedClientId || "") +
    "|" +
    appConfig.host.clients
      .map((c) => {
        const conn = hostStatus.connected_clients.find((cc) => cc.client_id === c.id);
        return [
          c.id,
          c.name,
          c.host_or_ip,
          c.width,
          c.height,
          c.enabled ? 1 : 0,
          c.mouse_sensitivity ?? 1.6,
          c.mouse_acceleration ?? 0.35,
          conn ? `${conn.transport}:${conn.width}x${conn.height}:${conn.rtt_ms}` : "off",
        ].join(":");
      })
      .join("|");
  if (!force && sig === lastWhitelistSig) return;
  lastWhitelistSig = sig;

  const container = $("whitelist-list");
  container.innerHTML = "";
  if (appConfig.host.clients.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty-whitelist";
    empty.innerHTML = `
      <div>${escapeHtml(t("noClients"))}</div>
      <button id="btn-empty-add" class="hud-btn small cyan">${escapeHtml(t("addClient"))}</button>
    `;
    empty.querySelector("#btn-empty-add").onclick = () => openClientModal(null);
    container.appendChild(empty);
    return;
  }

  for (const c of appConfig.host.clients) {
    const conn = hostStatus.connected_clients.find((cc) => cc.client_id === c.id);
    const sens = (c.mouse_sensitivity ?? 1.6).toFixed(1);
    const acc = (c.mouse_acceleration ?? 0.35).toFixed(2);
    const item = document.createElement("div");
    item.className = `client-item ${conn ? "online" : ""} ${selectedClientId === c.id ? "selected" : ""}`;
    item.onclick = (e) => {
      if (e.target.closest("button")) return;
      selectedClientId = c.id;
      syncQuickMousePanel();
      renderWhitelist();
    };
    item.oncontextmenu = (e) => showClientContextMenu(e, c);
    item.innerHTML = `
      <div class="client-item-info">
        <div class="client-item-name">${escapeHtml(c.name)} ${conn ? `<span class="sub">(${conn.transport})</span>` : ""}</div>
        <div class="client-item-meta">
          ${escapeHtml(c.host_or_ip)} · ${conn ? `${conn.width}×${conn.height}` : `${c.width}×${c.height}`}
          ${conn ? ` · ${conn.rtt_ms}ms` : ""} · ${sens}x / ${acc}
          ${!c.enabled ? " · Off" : ""}
        </div>
      </div>
      <div class="client-item-actions">
        ${conn ? `<button class="hud-btn tiny cyan" data-send="${c.id}">${escapeHtml(t("sendBtn"))}</button>` : ""}
        <button class="hud-btn tiny" data-edit="${c.id}">${escapeHtml(t("editBtn"))}</button>
        <button class="hud-btn tiny danger" data-del="${c.id}">${escapeHtml(t("delBtn"))}</button>
      </div>
    `;
    const sendBtn = item.querySelector("[data-send]");
    if (sendBtn) {
      sendBtn.onclick = async () => {
        try {
          await invoke("host_pick_and_send_file", { clientId: c.id });
          await pollStatus();
        } catch (err) {
          await pollStatus();
        }
      };
    }
    item.querySelector("[data-edit]").onclick = () => openClientModal(c);
    item.querySelector("[data-del]").onclick = () => deleteClient(c.id);
    container.appendChild(item);
  }
}

function renderCanvas() {
  const container = $("canvas-nodes");
  container.innerHTML = "";

  const h = appConfig.host.host_screen;
  const hw = h.width * CANVAS_SCALE;
  const hh = h.height * CANVAS_SCALE;

  const hostEl = document.createElement("div");
  hostEl.className = `screen-box host ${hostStatus.active_screen === "Host" ? "active-screen" : ""}`;
  hostEl.style.left = `${h.x}px`;
  hostEl.style.top = `${h.y}px`;
  hostEl.style.width = `${hw}px`;
  hostEl.style.height = `${hh}px`;
  hostEl.innerHTML = `
    <span class="screen-coord">${Math.round(h.x)}, ${Math.round(h.y)}</span>
    <div class="screen-title">Host</div>
    <div class="screen-sub">${h.width}×${h.height}</div>
  `;
  makeHostDraggable(hostEl, h);
  container.appendChild(hostEl);

  for (const c of appConfig.host.clients) {
    const conn = hostStatus.connected_clients.find((cc) => cc.client_id === c.id);
    const wPx = conn ? conn.width : c.width;
    const hPx = conn ? conn.height : c.height;
    const cw = wPx * CANVAS_SCALE;
    const ch = hPx * CANVAS_SCALE;

    const el = document.createElement("div");
    el.className = [
      "screen-box",
      conn ? "online" : "",
      !c.enabled ? "disabled" : "",
      hostStatus.active_screen === c.id ? "active-screen" : "",
    ]
      .filter(Boolean)
      .join(" ");
    el.style.left = `${c.x}px`;
    el.style.top = `${c.y}px`;
    el.style.width = `${cw}px`;
    el.style.height = `${ch}px`;
    el.innerHTML = `
      <span class="screen-coord">${conn ? `${conn.transport} ${conn.rtt_ms}ms` : `${Math.round(c.x)}, ${Math.round(c.y)}`}</span>
      <div class="screen-title">${escapeHtml(c.name)}</div>
      <div class="screen-sub">${wPx}×${hPx}</div>
    `;

    el.oncontextmenu = (e) => showClientContextMenu(e, c);
    makeClientDraggable(el, c, cw, ch, h, hw, hh);
    container.appendChild(el);

    if (c.enabled) {
      drawActiveBorders(container, h, hw, hh, c, cw, ch);
    }
  }
}

function drawActiveBorders(parent, h, hw, hh, c, cw, ch) {
  const deadPx = c.dead_corner_px != null ? c.dead_corner_px : appConfig.host.dead_corner_px || 0;
  const deadCanvas = Math.max(2, deadPx * CANVAS_SCALE);

  const rightTouch = Math.abs(c.x - (h.x + hw)) <= SNAP_DIST;
  const leftTouch = Math.abs(c.x + cw - h.x) <= SNAP_DIST;
  if (rightTouch || leftTouch) {
    const edgeX = rightTouch ? h.x + hw - 2 : h.x - 2;
    const y0 = Math.max(h.y + deadCanvas, c.y);
    const y1 = Math.min(h.y + hh - deadCanvas, c.y + ch);
    if (y1 > y0) {
      addLine(parent, "active-border-line", edgeX, y0, 4, y1 - y0);
      addLine(parent, "dead-corner-line", edgeX, h.y, 4, Math.min(deadCanvas, hh / 2));
      addLine(
        parent,
        "dead-corner-line",
        edgeX,
        h.y + hh - Math.min(deadCanvas, hh / 2),
        4,
        Math.min(deadCanvas, hh / 2)
      );
    }
  }

  const bottomTouch = Math.abs(c.y - (h.y + hh)) <= SNAP_DIST;
  const topTouch = Math.abs(c.y + ch - h.y) <= SNAP_DIST;
  if (bottomTouch || topTouch) {
    const edgeY = bottomTouch ? h.y + hh - 2 : h.y - 2;
    const x0 = Math.max(h.x + deadCanvas, c.x);
    const x1 = Math.min(h.x + hw - deadCanvas, c.x + cw);
    if (x1 > x0) {
      addLine(parent, "active-border-line", x0, edgeY, x1 - x0, 4);
      addLine(parent, "dead-corner-line", h.x, edgeY, Math.min(deadCanvas, hw / 2), 4);
      addLine(
        parent,
        "dead-corner-line",
        h.x + hw - Math.min(deadCanvas, hw / 2),
        edgeY,
        Math.min(deadCanvas, hw / 2),
        4
      );
    }
  }
}

function addLine(parent, cls, x, y, w, h) {
  const d = document.createElement("div");
  d.className = cls;
  d.style.left = `${x}px`;
  d.style.top = `${y}px`;
  d.style.width = `${w}px`;
  d.style.height = `${h}px`;
  parent.appendChild(d);
}

let activeDrag = null;

window.addEventListener("mousemove", (e) => {
  if (!activeDrag) return;
  if (activeDrag.kind === "host") {
    const { el, host, startX, startY, origX, origY } = activeDrag;
    host.x = Math.round(origX + (e.clientX - startX));
    host.y = Math.round(origY + (e.clientY - startY));
    el.style.left = `${host.x}px`;
    el.style.top = `${host.y}px`;
  } else {
    const { el, client, cw, ch, host, hw, hh, startX, startY, origX, origY } = activeDrag;
    let nx = origX + (e.clientX - startX);
    let ny = origY + (e.clientY - startY);

    if (Math.abs(nx - (host.x + hw)) < SNAP_DIST) nx = host.x + hw;
    if (Math.abs(nx + cw - host.x) < SNAP_DIST) nx = host.x - cw;
    if (Math.abs(ny - (host.y + hh)) < SNAP_DIST) ny = host.y + hh;
    if (Math.abs(ny + ch - host.y) < SNAP_DIST) ny = host.y - ch;

    client.x = Math.round(nx);
    client.y = Math.round(ny);
    el.style.left = `${client.x}px`;
    el.style.top = `${client.y}px`;
  }
});

window.addEventListener("mouseup", async () => {
  if (!activeDrag) return;
  const drag = activeDrag;
  activeDrag = null;
  drag.el.style.cursor = "grab";
  await saveConfig();
  renderCanvas();
  if (drag.kind === "client") {
    renderWhitelist(true);
  }
});

function makeHostDraggable(el, host) {
  el.addEventListener("mousedown", (e) => {
    if (e.button !== 0) return;
    activeDrag = {
      kind: "host",
      el,
      host,
      startX: e.clientX,
      startY: e.clientY,
      origX: host.x,
      origY: host.y,
    };
    el.style.cursor = "grabbing";
  });
}

function makeClientDraggable(el, client, cw, ch, host, hw, hh) {
  el.addEventListener("mousedown", (e) => {
    if (e.button !== 0) return;
    selectedClientId = client.id;
    syncQuickMousePanel();
    activeDrag = {
      kind: "client",
      el,
      client,
      cw,
      ch,
      host,
      hw,
      hh,
      startX: e.clientX,
      startY: e.clientY,
      origX: client.x,
      origY: client.y,
    };
    el.style.cursor = "grabbing";
  });
}

function formatBytes(n) {
  if (n >= 1024 * 1024 * 1024) return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  if (n >= 1024) return `${(n / 1024).toFixed(0)} KB`;
  return `${n} B`;
}

function renderLogs(boxEl, lines) {
  const sig = lines.join("\n");
  if (boxEl.dataset.sig === sig) return;
  boxEl.dataset.sig = sig;
  boxEl.innerHTML = "";
  for (const line of lines) {
    const div = document.createElement("div");
    const lower = line.toLowerCase();
    const cls =
      lower.includes("[error]") || lower.includes("err") || lower.includes("rejected") || lower.includes("failed")
        ? "log-line err"
        : lower.includes("[warning]") || lower.includes("timed out")
        ? "log-line warn"
        : "log-line";
    div.className = cls;
    div.textContent = line;
    boxEl.appendChild(div);
  }
  boxEl.scrollTop = boxEl.scrollHeight;
}

function renderTransfers(transfers, offers) {
  const renderRows = (listEl, items) => {
    listEl.innerHTML = "";
    for (const tItem of items) {
      const pct =
        tItem.total_bytes > 0
          ? Math.min(100, Math.round((tItem.transferred_bytes / tItem.total_bytes) * 100))
          : 100;
      const isErr = tItem.status === "ERROR";
      const isDone = tItem.status === "VERIFIED";
      const row = document.createElement("div");
      row.className = "tx-row";
      row.innerHTML = `
        <div class="tx-top">
          <span class="tx-name">${tItem.direction === "SEND" ? "↑" : "↓"} ${escapeHtml(tItem.filename)} (${escapeHtml(tItem.peer_name)})</span>
          <span class="tx-meta ${isErr ? "err" : ""}">
            ${isErr ? escapeHtml(tItem.error || "Error") : `${pct}% · ${formatBytes(tItem.total_bytes)}${tItem.status === "TRANSFERRING" ? ` · ${tItem.speed_mbps.toFixed(1)} MB/s` : ` · ${tItem.status}`}`}
          </span>
        </div>
        <div class="tx-bar-track">
          <div class="tx-bar-fill ${isDone ? "done" : ""} ${isErr ? "err" : ""}" style="width:${pct}%"></div>
        </div>
      `;
      listEl.appendChild(row);
    }
  };

  if (appConfig.mode === "host") {
    const panel = $("host-transfer-panel");
    panel.classList.toggle("hidden", transfers.length === 0);
    if (transfers.length > 0) renderRows($("host-transfer-list"), transfers);
  } else {
    const txBox = $("client-transfer-box");
    txBox.classList.toggle("hidden", transfers.length === 0);
    if (transfers.length > 0) renderRows($("client-transfer-list"), transfers);

    const offersBox = $("client-offers-box");
    offersBox.classList.toggle("hidden", offers.length === 0);
    offersBox.innerHTML = "";
    for (const o of offers) {
      const card = document.createElement("div");
      card.className = "offer-card";
      card.innerHTML = `
        <span>${escapeHtml(t("incomingFile"))} <strong>${escapeHtml(o.filename)}</strong> (${formatBytes(o.size)})</span>
        <div class="header-actions">
          <button class="hud-btn tiny cyan" data-acc="${o.transfer_id}">${escapeHtml(t("accept"))}</button>
          <button class="hud-btn tiny danger" data-dec="${o.transfer_id}">${escapeHtml(t("decline"))}</button>
        </div>
      `;
      card.querySelector("[data-acc]").onclick = async () => {
        await invoke("client_accept_file_offer", { transferId: o.transfer_id });
        await pollStatus();
      };
      card.querySelector("[data-dec]").onclick = async () => {
        await invoke("client_decline_file_offer", { transferId: o.transfer_id });
        await pollStatus();
      };
      offersBox.appendChild(card);
    }
  }
}

let lastCanvasSig = "";

async function pollStatus() {
  if (!appConfig) return;
  const [transfers, offers] = await invoke("get_file_transfers");
  renderTransfers(transfers || [], offers || []);

  if (appConfig.mode === "host") {
    hostStatus = await invoke("get_host_status");

    $("host-status-label").textContent = hostStatus.running
      ? `${t("serverRunning")} (:${hostStatus.port})`
      : t("serverStopped");
    $("host-status-label").className = `status-text ${hostStatus.running ? "online" : "offline"}`;
    $("host-status-led").className = `led ${hostStatus.running ? "online" : "offline"}`;
    $("btn-host-toggle").textContent = hostStatus.running ? t("stopServer") : t("startServer");

    const lockBtn = $("btn-cursor-lock");
    lockBtn.textContent = hostStatus.cursor_locked ? t("cursorLocked") : t("cursorUnlocked");
    lockBtn.classList.toggle("locked", hostStatus.cursor_locked);

    $("host-net-state").textContent = hostStatus.running
      ? hostStatus.connected_clients.length > 0
        ? t("netStable")
        : t("netListening")
      : t("netOffline");

    const minRtt =
      hostStatus.connected_clients.length > 0
        ? Math.min(...hostStatus.connected_clients.map((c) => c.rtt_ms))
        : null;
    $("host-latency-val").textContent = minRtt != null ? `${minRtt} ms` : "-- ms";
    updatePpsMeter("host-pps-bars", hostStatus.packets_per_sec || 0);

    renderLogs($("host-logs"), hostStatus.logs || []);
    renderWhitelist();

    const sig =
      hostStatus.active_screen +
      "|" +
      hostStatus.connected_clients
        .map((c) => `${c.client_id}:${c.width}x${c.height}:${c.rtt_ms}:${c.transport}`)
        .join(",");
    if (sig !== lastCanvasSig) {
      lastCanvasSig = sig;
      for (const cc of hostStatus.connected_clients) {
        const local = appConfig.host.clients.find((c) => c.id === cc.client_id);
        if (local) {
          local.width = cc.width;
          local.height = cc.height;
        }
      }
      renderCanvas();
    }
  } else {
    clientStatus = await invoke("get_client_status");
    const msg =
      clientStatus.status_message === "DISCONNECTED" || clientStatus.status_message === "Disconnected"
        ? t("disconnected")
        : clientStatus.status_message;
    $("client-status-text").textContent = msg;
    $("client-status-text").className = `status-text ${clientStatus.connected ? "online" : "offline"}`;
    $("client-status-led").className = `led ${clientStatus.connected ? "online" : "offline"}`;

    $("btn-client-toggle").textContent =
      clientStatus.connected || clientStatus.connecting ? t("disconnect") : t("connectHost");
    $("client-active-badge").textContent = clientStatus.active_here
      ? t("controlActive")
      : t("controlStandby");
    $("client-awake-badge").textContent = clientStatus.keep_awake_active
      ? t("keepAwakeOn")
      : t("keepAwakeOff");
    $("client-tr-badge").textContent = `${t("linkLabel")}: ${clientStatus.active_transport || "--"}`;
    $("client-res-readout").textContent = `${clientStatus.screen_width}×${clientStatus.screen_height}`;
    updatePpsMeter("client-pps-bars", clientStatus.packets_per_sec || 0);

    renderLogs($("client-logs"), clientStatus.logs || []);
  }
}

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (m) =>
    ({
      "&": "&amp;",
      "<": "&lt;",
      ">": "&gt;",
      '"': "&quot;",
      "'": "&#39;",
    })[m]
  );
}

init();
