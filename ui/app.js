const invoke = (cmd, args = {}) => window.__TAURI__.core.invoke(cmd, args);
const el = (id) => document.getElementById(id);

const ui = {
  listing: null,
  downloads: [],
  prev: new Map(),
  loginTimer: null,
  toastTimer: null,
  busy: false,
};

const STATUS_TEXT = {
  queued: "等待中",
  downloading: "下载中",
  pausing: "正在暂停",
  paused: "已暂停",
  done: "已完成",
  skipped: "已存在",
  error: "失败",
};

function fmtBytes(n) {
  if (!Number.isFinite(n) || n < 0) return "—";
  if (n >= 1024 ** 3) return (n / 1024 ** 3).toFixed(2) + " GB";
  if (n >= 1024 ** 2) return (n / 1024 ** 2).toFixed(1) + " MB";
  if (n >= 1024) return (n / 1024).toFixed(0) + " KB";
  return n + " B";
}

function fmtSpeed(bps) {
  if (!bps || bps < 1) return "";
  return fmtBytes(bps) + "/s";
}

function toast(message) {
  const node = el("toast");
  node.textContent = message;
  node.classList.add("show");
  clearTimeout(ui.toastTimer);
  ui.toastTimer = setTimeout(() => node.classList.remove("show"), 3600);
}

function setResolveMsg(message, isError = false) {
  const node = el("resolve-msg");
  node.textContent = message || "";
  node.classList.toggle("error", isError);
}

function renderAccount(account) {
  const dot = el("acc-dot");
  dot.dataset.state = account.state || "unknown";
  const labels = {
    valid: account.nickname || "已登录",
    checking: "检查中…",
    invalid: "未登录",
    unknown: "无法确认",
  };
  el("acc-name").textContent = labels[account.state] || "无法确认";
  el("acc-msg").textContent = account.message || "";
  el("btn-login").textContent = account.state === "valid" ? "重新登录" : "扫码登录";
  el("btn-logout").classList.toggle("hidden", account.state !== "valid");
}

async function refreshAccount() {
  try {
    const account = await invoke("check_account");
    renderAccount(account);
  } catch (error) {
    toast(String(error));
  }
}

function setLoginMessage(message, tone = "") {
  const node = el("login-msg");
  node.textContent = message || "";
  node.classList.toggle("error", tone === "error");
  node.classList.toggle("done", tone === "done");
}

function stopLoginPoll() {
  if (ui.loginTimer) {
    clearInterval(ui.loginTimer);
    ui.loginTimer = null;
  }
}

function renderLogin(view) {
  const panel = el("login-panel");
  if (view.state === "idle") {
    panel.classList.add("hidden");
    return;
  }
  panel.classList.remove("hidden");
  const qr = el("qr");
  if (view.qr_svg) {
    qr.innerHTML = view.qr_svg;
  } else if (view.state === "error" || view.state === "done") {
    qr.innerHTML = "";
  }
  setLoginMessage(
    view.message || "",
    view.state === "error" ? "error" : view.state === "done" ? "done" : ""
  );
  el("btn-login-refresh").textContent =
    view.state === "error" ? "重新生成二维码" : "刷新二维码";

  if (view.state === "done") {
    stopLoginPoll();
    el("login-panel").classList.add("hidden");
    invoke("account_status").then(renderAccount).catch(() => {});
    toast("登录成功");
  } else if (view.state === "error") {
    stopLoginPoll();
  }
}

async function pollLogin() {
  try {
    const view = await invoke("login_status");
    renderLogin(view);
  } catch (error) {
    setLoginMessage(String(error), "error");
    stopLoginPoll();
  }
}

async function beginLogin() {
  stopLoginPoll();
  el("login-panel").classList.remove("hidden");
  el("qr").innerHTML = "";
  setLoginMessage("正在生成二维码…");
  try {
    await invoke("start_login");
  } catch (error) {
    setLoginMessage(String(error), "error");
    return;
  }
  ui.loginTimer = setInterval(pollLogin, 1400);
  setTimeout(pollLogin, 400);
}

function renderFiles(listing) {
  const list = el("file-list");
  list.innerHTML = "";
  for (const file of listing.files) {
    const row = document.createElement("label");
    row.className = "file-row";

    const check = document.createElement("input");
    check.type = "checkbox";
    check.checked = true;
    check.dataset.fid = file.fid;

    const name = document.createElement("span");
    name.className = "file-name";
    name.textContent = file.path;
    name.title = file.path;

    const size = document.createElement("span");
    size.className = "file-size";
    size.textContent = fmtBytes(file.size);

    row.append(check, name, size);
    list.append(row);
  }
  el("files-panel").classList.remove("hidden");
  el("select-all").checked = true;
  updateFileSummary();
}

function selectedFids() {
  return Array.from(document.querySelectorAll("#file-list input[type=checkbox]"))
    .filter((node) => node.checked)
    .map((node) => node.dataset.fid);
}

function updateFileSummary() {
  if (!ui.listing) return;
  const selected = new Set(selectedFids());
  let size = 0;
  for (const file of ui.listing.files) {
    if (selected.has(file.fid)) size += file.size;
  }
  el("files-summary").textContent =
    `已选 ${selected.size} / ${ui.listing.files.length} 个文件 · ${fmtBytes(size)}`;
}

async function resolveShare() {
  if (ui.busy) return;
  const input = el("share-url").value.trim();
  if (!input) {
    setResolveMsg("请输入夸克分享链接", true);
    el("share-url").focus();
    return;
  }
  ui.busy = true;
  const button = el("btn-resolve");
  button.disabled = true;
  button.textContent = "解析中…";
  setResolveMsg("正在读取分享目录…");
  el("passcode").classList.remove("warn");
  try {
    const listing = await invoke("resolve_share", {
      input,
      passcode: el("passcode").value.trim() || null,
    });
    ui.listing = listing;
    renderFiles(listing);
    setResolveMsg(
      `解析成功：${listing.files.length} 个文件，共 ${fmtBytes(listing.total_size)}`
    );
  } catch (error) {
    const message = String(error);
    if (message.includes("PASSCODE_REQUIRED")) {
      el("passcode").classList.add("warn");
      setResolveMsg("该分享需要提取码，请填写后重新解析", true);
      el("passcode").focus();
    } else {
      setResolveMsg(message, true);
    }
  } finally {
    ui.busy = false;
    button.disabled = false;
    button.textContent = "解析文件";
  }
}

function jobCard(job) {
  const card = document.createElement("div");
  card.className = "job";

  const top = document.createElement("div");
  top.className = "job-top";

  const name = document.createElement("span");
  name.className = "job-name";
  name.textContent = job.name;
  name.title = job.path;

  const chip = document.createElement("span");
  chip.className = "chip";
  chip.dataset.state = job.status;
  chip.textContent = STATUS_TEXT[job.status] || job.status;

  const actions = document.createElement("span");
  actions.className = "job-actions";
  if (["queued", "downloading", "pausing"].includes(job.status)) {
    const pause = document.createElement("button");
    pause.className = "ghost small";
    pause.textContent = "暂停";
    pause.disabled = job.status === "pausing";
    pause.addEventListener("click", () => cancelJob(job.fid));
    actions.append(pause);
  } else if (["paused", "error"].includes(job.status)) {
    const retry = document.createElement("button");
    retry.className = "ghost small";
    retry.textContent = "重试";
    retry.addEventListener("click", () => startDownload([job.fid]));
    actions.append(retry);
  }

  top.append(name, chip, actions);

  const path = document.createElement("p");
  path.className = "job-path";
  path.textContent = job.error || job.path;
  path.title = job.path;

  const percent = job.total > 0 ? Math.min(100, (job.downloaded / job.total) * 100) : 0;
  const bar = document.createElement("div");
  bar.className = "bar";
  if (job.status === "error") bar.classList.add("error");
  if (job.status === "done" || job.status === "skipped") bar.classList.add("done");
  if (job.status === "paused" || job.status === "pausing") bar.classList.add("paused");
  const fill = document.createElement("span");
  fill.style.width = percent.toFixed(1) + "%";
  bar.append(fill);

  const meta = document.createElement("span");
  meta.className = "job-meta";
  const speed = fmtSpeed(job._speed);
  const sizeText =
    job.status === "queued"
      ? fmtBytes(job.total)
      : `${fmtBytes(job.downloaded)} / ${fmtBytes(job.total)}`;
  meta.textContent = speed
    ? `${sizeText} · ${speed} · ${percent.toFixed(0)}%`
    : `${sizeText} · ${percent.toFixed(0)}%`;

  card.append(top, path, bar, meta);
  return card;
}

function renderJobs() {
  const panel = el("jobs-panel");
  const list = el("job-list");
  if (!ui.downloads.length) {
    panel.classList.add("hidden");
    list.innerHTML = "";
    return;
  }
  panel.classList.remove("hidden");
  const active = ui.downloads.filter((j) => j.status === "downloading").length;
  const done = ui.downloads.filter((j) => ["done", "skipped"].includes(j.status)).length;
  const failed = ui.downloads.filter((j) => j.status === "error").length;
  el("jobs-summary").textContent =
    `共 ${ui.downloads.length} 个 · 进行中 ${active} · 完成 ${done}` +
    (failed ? ` · 失败 ${failed}` : "");
  list.innerHTML = "";
  for (const job of ui.downloads) list.append(jobCard(job));
}

async function pollDownloads() {
  try {
    const list = await invoke("get_downloads");
    const now = Date.now();
    const samples = new Map();
    for (const job of list) {
      const previous = ui.prev.get(job.fid);
      let speed = 0;
      if (
        previous &&
        job.status === "downloading" &&
        job.downloaded >= previous.bytes &&
        now > previous.time
      ) {
        speed = ((job.downloaded - previous.bytes) * 1000) / (now - previous.time);
      }
      job._speed = speed;
      samples.set(job.fid, { bytes: job.downloaded, time: now });
    }
    ui.prev = samples;
    ui.downloads = list;
    renderJobs();
  } catch (_) {
    // The app is exiting or the command is temporarily unavailable.
  }
}

async function startDownload(onlyFids) {
  if (!ui.listing) {
    toast("请先解析分享链接");
    return;
  }
  const fids = onlyFids || selectedFids();
  if (!fids.length) {
    toast("请至少选择一个文件");
    return;
  }
  const dest = el("dest").value.trim();
  if (!dest) {
    toast("请选择下载目录");
    return;
  }
  try {
    await invoke("start_download", {
      pwdId: ui.listing.pwd_id,
      dest,
      connections: Number(el("conns").value),
      fids,
    });
    toast("已加入下载队列");
    pollDownloads();
  } catch (error) {
    toast(String(error));
  }
}

async function cancelJob(fid) {
  try {
    await invoke("cancel_download", { fid });
    pollDownloads();
  } catch (error) {
    toast(String(error));
  }
}

async function pickFolder() {
  try {
    const path = await invoke("pick_folder");
    if (path) el("dest").value = path;
  } catch (error) {
    toast(String(error));
  }
}

function wire() {
  el("btn-resolve").addEventListener("click", resolveShare);
  el("share-url").addEventListener("keydown", (event) => {
    if (event.key === "Enter") resolveShare();
  });
  el("passcode").addEventListener("keydown", (event) => {
    if (event.key === "Enter") resolveShare();
  });

  el("select-all").addEventListener("change", (event) => {
    for (const box of document.querySelectorAll("#file-list input[type=checkbox]")) {
      box.checked = event.target.checked;
    }
    updateFileSummary();
  });
  el("file-list").addEventListener("change", updateFileSummary);

  el("btn-start").addEventListener("click", () => startDownload());
  el("btn-pick").addEventListener("click", pickFolder);
  el("btn-open").addEventListener("click", async () => {
    try {
      await invoke("open_folder", { path: el("dest").value.trim() });
    } catch (error) {
      toast(String(error));
    }
  });
  el("btn-login").addEventListener("click", beginLogin);
  el("btn-login-refresh").addEventListener("click", beginLogin);
  el("btn-logout").addEventListener("click", async () => {
    try {
      renderAccount(await invoke("logout"));
      toast("已退出登录");
    } catch (error) {
      toast(String(error));
    }
  });
  el("btn-check").addEventListener("click", async () => {
    const button = el("btn-check");
    button.disabled = true;
    button.textContent = "检查中";
    try {
      renderAccount(await invoke("check_account"));
    } catch (error) {
      toast(String(error));
    } finally {
      button.disabled = false;
      button.textContent = "检查";
    }
  });
}

async function init() {
  if (!window.__TAURI__) {
    document.body.innerHTML =
      '<p style="padding:40px;font-family:sans-serif">请通过 Tauri 桌面应用启动。</p>';
    return;
  }
  wire();
  try {
    el("dest").value = await invoke("default_download_dir");
  } catch (_) {}
  try {
    renderAccount(await invoke("account_status"));
  } catch (_) {}
  pollDownloads();
  setInterval(pollDownloads, 900);
  refreshAccount();
}

init();
