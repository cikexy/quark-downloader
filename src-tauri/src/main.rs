#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::{Manager, State};
use tauri_plugin_dialog::DialogExt;

use quark_downloader::download::{self, DownloadError};
use quark_downloader::model::{
    AccountView, DownloadView, LoginView, ShareFile, ShareListing,
};
use quark_downloader::quark::{self, AccountState, QuarkClient};
use quark_downloader::share_url;
use quark_downloader::store;

#[derive(Clone)]
struct ShareSession {
    pwd_id: String,
    stoken: String,
    files: Vec<ShareFile>,
}

struct JobEntry {
    seq: u64,
    fid: String,
    name: String,
    path: String,
    total: u64,
    downloaded: Arc<AtomicU64>,
    status: Mutex<String>,
    error: Mutex<Option<String>>,
}

struct Inner {
    http: reqwest::Client,
    cookie: Mutex<Option<String>>,
    account: Mutex<AccountView>,
    login: Mutex<LoginView>,
    login_gen: AtomicU64,
    shares: Mutex<HashMap<String, ShareSession>>,
    jobs: Mutex<HashMap<String, Arc<JobEntry>>>,
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    seq: AtomicU64,
}

impl Inner {
    fn new() -> Self {
        let cookie = store::load_cookie();
        let account = if cookie.is_some() {
            AccountView {
                state: "checking".into(),
                nickname: None,
                message: "正在检查登录状态".into(),
            }
        } else {
            AccountView {
                state: "invalid".into(),
                nickname: None,
                message: "未登录".into(),
            }
        };
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(60))
            .user_agent(quark::UA)
            .build()
            .expect("failed to build HTTP client");
        Self {
            http,
            cookie: Mutex::new(cookie),
            account: Mutex::new(account),
            login: Mutex::new(LoginView::idle()),
            login_gen: AtomicU64::new(0),
            shares: Mutex::new(HashMap::new()),
            jobs: Mutex::new(HashMap::new()),
            cancels: Mutex::new(HashMap::new()),
            seq: AtomicU64::new(0),
        }
    }
}

#[derive(Clone)]
struct AppState {
    inner: Arc<Inner>,
}

fn account_view(state: AccountState) -> AccountView {
    match state {
        AccountState::Valid(nickname) => AccountView {
            state: "valid".into(),
            nickname: Some(nickname),
            message: "夸克登录有效".into(),
        },
        AccountState::Invalid => AccountView {
            state: "invalid".into(),
            nickname: None,
            message: "登录已失效，请重新扫码".into(),
        },
        AccountState::Unknown => AccountView {
            state: "unknown".into(),
            nickname: None,
            message: "暂时无法确认登录状态，请检查网络后重试".into(),
        },
    }
}

async fn refresh_account(inner: &Arc<Inner>) -> AccountView {
    let cookie = inner.cookie.lock().unwrap().clone();
    let view = match cookie {
        Some(cookie) if !cookie.trim().is_empty() => {
            account_view(quark::account_state(&inner.http, &cookie).await)
        }
        _ => AccountView {
            state: "invalid".into(),
            nickname: None,
            message: "未登录".into(),
        },
    };
    *inner.account.lock().unwrap() = view.clone();
    view
}

fn set_login(inner: &Inner, state: &str, message: &str, qr_svg: Option<String>) {
    *inner.login.lock().unwrap() = LoginView {
        state: state.into(),
        message: message.into(),
        qr_svg,
        nickname: None,
    };
}

fn build_qr_url(token: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("token", token)
        .append_pair("client_id", "532")
        .append_pair("ssb", "weblogin")
        .append_pair("uc_param_str", "")
        .append_pair(
            "uc_biz_str",
            "S:custom|OPT:SAREA@0|OPT:IMMERSIVE@1|OPT:BACK_BTN_STYLE@0",
        )
        .finish();
    format!("{}?{}", quark::QR_BASE, query)
}

async fn run_login(inner: Arc<Inner>, generation: u64) {
    let alive = |inner: &Inner| inner.login_gen.load(Ordering::SeqCst) == generation;
    let mut jar = quark::CookieJar::default();
    let token = match quark::qr_login_token(&inner.http, &mut jar).await {
        Ok(token) => token,
        Err(err) => {
            if alive(&inner) {
                set_login(&inner, "error", &err.to_frontend(), None);
            }
            return;
        }
    };
    if !alive(&inner) {
        return;
    }
    let svg = match quark::qr_svg(&build_qr_url(&token)) {
        Ok(svg) => svg,
        Err(_) => {
            if alive(&inner) {
                set_login(&inner, "error", "二维码生成失败，请重试", None);
            }
            return;
        }
    };
    set_login(
        &inner,
        "waiting",
        "请用夸克 App 扫码，并在手机上确认登录",
        Some(svg),
    );

    for _ in 0..90 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if !alive(&inner) {
            return;
        }
        match quark::qr_login_poll(&inner.http, &mut jar, &token).await {
            Ok(Some(ticket)) => {
                if !alive(&inner) {
                    return;
                }
                set_login(&inner, "checking", "已扫码，正在验证账号", None);
                match quark::qr_login_finish(&inner.http, &mut jar, &ticket).await {
                    Ok((cookie, nickname)) => {
                        if !alive(&inner) {
                            return;
                        }
                        if let Err(err) = store::save_cookie(&cookie) {
                            set_login(&inner, "error", &err, None);
                            return;
                        }
                        *inner.cookie.lock().unwrap() = Some(cookie);
                        *inner.account.lock().unwrap() = AccountView {
                            state: "valid".into(),
                            nickname: Some(nickname.clone()),
                            message: "夸克登录有效".into(),
                        };
                        *inner.login.lock().unwrap() = LoginView {
                            state: "done".into(),
                            message: "登录成功，登录信息已保存到本机".into(),
                            qr_svg: None,
                            nickname: Some(nickname),
                        };
                    }
                    Err(err) => {
                        if alive(&inner) {
                            set_login(&inner, "error", &err.to_frontend(), None);
                        }
                    }
                }
                return;
            }
            Ok(None) => {}
            Err(_) => {
                // Transient polling failures are expected; keep waiting until the
                // QR code deadline expires.
            }
        }
    }
    if alive(&inner) {
        set_login(&inner, "error", "二维码已过期，请重新生成", None);
    }
}

#[tauri::command]
fn account_status(state: State<'_, AppState>) -> AccountView {
    state.inner.account.lock().unwrap().clone()
}

#[tauri::command]
async fn check_account(state: State<'_, AppState>) -> Result<AccountView, String> {
    Ok(refresh_account(&state.inner).await)
}

#[tauri::command]
fn start_login(state: State<'_, AppState>) -> Result<(), String> {
    let inner = state.inner.clone();
    // Refresh always starts a new generation; any older polling loop notices
    // the generation change and exits without touching the UI state.
    let generation = inner.login_gen.fetch_add(1, Ordering::SeqCst) + 1;
    set_login(&inner, "starting", "正在生成二维码", None);
    tauri::async_runtime::spawn(async move {
        run_login(inner, generation).await;
    });
    Ok(())
}

#[tauri::command]
fn login_status(state: State<'_, AppState>) -> LoginView {
    state.inner.login.lock().unwrap().clone()
}

#[tauri::command]
fn logout(state: State<'_, AppState>) -> AccountView {
    store::clear_cookie();
    *state.inner.cookie.lock().unwrap() = None;
    let view = AccountView {
        state: "invalid".into(),
        nickname: None,
        message: "已退出登录".into(),
    };
    *state.inner.account.lock().unwrap() = view.clone();
    view
}

#[tauri::command]
async fn resolve_share(
    state: State<'_, AppState>,
    input: String,
    passcode: Option<String>,
) -> Result<ShareListing, String> {
    let parsed = share_url::parse_share_url(&input)?;
    let provided = passcode.unwrap_or_default().trim().to_string();
    let pass = if provided.is_empty() {
        parsed.passcode.clone().unwrap_or_default()
    } else {
        provided
    };
    let cookie = state.inner.cookie.lock().unwrap().clone();
    let client = QuarkClient::new(state.inner.http.clone(), cookie);
    let stoken = client
        .share_token(&parsed.pwd_id, &pass)
        .await
        .map_err(|e| e.to_frontend())?;
    let root = parsed.sub_fid.clone().unwrap_or_else(|| "0".to_string());
    let files = client
        .list_share(&parsed.pwd_id, &stoken, &root)
        .await
        .map_err(|e| e.to_frontend())?;
    if files.is_empty() {
        return Err("这个分享里没有可下载的文件".into());
    }
    let total_size = files.iter().map(|f| f.size).sum();
    let listing = ShareListing {
        pwd_id: parsed.pwd_id.clone(),
        files: files.clone(),
        total_size,
    };
    state.inner.shares.lock().unwrap().insert(
        parsed.pwd_id,
        ShareSession {
            pwd_id: listing.pwd_id.clone(),
            stoken,
            files,
        },
    );
    Ok(listing)
}

#[tauri::command]
async fn start_download(
    state: State<'_, AppState>,
    pwd_id: String,
    dest: String,
    connections: u32,
    fids: Vec<String>,
) -> Result<(), String> {
    let connections = connections.clamp(1, 16) as usize;
    let session = state
        .inner
        .shares
        .lock()
        .unwrap()
        .get(&pwd_id)
        .cloned()
        .ok_or("请先解析分享链接")?;
    let selected: Vec<ShareFile> = if fids.is_empty() {
        session.files.clone()
    } else {
        session
            .files
            .iter()
            .filter(|f| fids.contains(&f.fid))
            .cloned()
            .collect()
    };
    if selected.is_empty() {
        return Err("请选择要下载的文件".into());
    }
    let cookie = state
        .inner
        .cookie
        .lock()
        .unwrap()
        .clone()
        .filter(|c| !c.trim().is_empty())
        .ok_or("请先扫码登录夸克账号")?;
    let dest_path = PathBuf::from(dest.trim());
    if dest_path.as_os_str().is_empty() {
        return Err("请选择下载目录".into());
    }
    if !dest_path.exists() {
        std::fs::create_dir_all(&dest_path).map_err(|e| format!("无法创建下载目录：{e}"))?;
    }
    if !dest_path.is_dir() {
        return Err("下载目录不可用".into());
    }
    let dest_path = dest_path
        .canonicalize()
        .map_err(|e| format!("下载目录不可用：{e}"))?;

    {
        let jobs = state.inner.jobs.lock().unwrap();
        for file in &selected {
            if let Some(job) = jobs.get(&file.fid) {
                let status = job.status.lock().unwrap().clone();
                if matches!(status.as_str(), "queued" | "downloading" | "pausing") {
                    return Err(format!("{} 正在下载中", file.name));
                }
            }
        }
    }

    {
        let jobs = state.inner.jobs.lock().unwrap();
        if jobs.values().any(|job| {
            let status = job.status.lock().unwrap();
            matches!(status.as_str(), "queued" | "downloading" | "pausing")
        }) {
            return Err("已有下载任务进行中，请先暂停后再开始新的任务".into());
        }
    }

    {
        let mut jobs = state.inner.jobs.lock().unwrap();
        let mut cancels = state.inner.cancels.lock().unwrap();
        for file in &selected {
            let seq = state.inner.seq.fetch_add(1, Ordering::Relaxed);
            let job = Arc::new(JobEntry {
                seq,
                fid: file.fid.clone(),
                name: file.name.clone(),
                path: file.path.clone(),
                total: file.size,
                downloaded: Arc::new(AtomicU64::new(0)),
                status: Mutex::new("queued".into()),
                error: Mutex::new(None),
            });
            jobs.insert(file.fid.clone(), job);
            cancels.insert(file.fid.clone(), Arc::new(AtomicBool::new(false)));
        }
    }

    let inner = state.inner.clone();
    tauri::async_runtime::spawn(async move {
        run_queue(inner, session, selected, dest_path, connections, cookie).await;
    });
    Ok(())
}

fn set_job(job: &JobEntry, status: &str, error: Option<String>) {
    *job.status.lock().unwrap() = status.into();
    *job.error.lock().unwrap() = error;
}

async fn run_queue(
    inner: Arc<Inner>,
    session: ShareSession,
    files: Vec<ShareFile>,
    dest: PathBuf,
    connections: usize,
    cookie: String,
) {
    for (index, file) in files.iter().enumerate() {
        let job = match inner.jobs.lock().unwrap().get(&file.fid).cloned() {
            Some(job) => job,
            None => continue,
        };
        let cancel = inner
            .cancels
            .lock()
            .unwrap()
            .get(&file.fid)
            .cloned()
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        if cancel.load(Ordering::Relaxed) {
            set_job(&job, "paused", None);
            continue;
        }
        set_job(&job, "downloading", None);
        job.downloaded.store(0, Ordering::Relaxed);

        let client = QuarkClient::new(inner.http.clone(), Some(cookie.clone()));
        let source = match client
            .download_info(
                &session.pwd_id,
                &session.stoken,
                &file.fid,
                &file.share_fid_token,
            )
            .await
        {
            Ok(source) => source,
            Err(err) => {
                let message = match quark::account_state(&inner.http, &cookie).await {
                    AccountState::Invalid => "登录已失效，请重新扫码登录".to_string(),
                    _ => err.to_frontend(),
                };
                set_job(&job, "error", Some(message));
                continue;
            }
        };

        let result = download::download_file(
            inner.http.clone(),
            source,
            &dest,
            &file.path,
            &file.fid,
            file.size,
            connections,
            cancel.clone(),
            job.downloaded.clone(),
        )
        .await;

        match result {
            Ok(()) => {
                job.downloaded.store(file.size, Ordering::Relaxed);
                set_job(&job, "done", None);
            }
            Err(DownloadError::Exists) => {
                job.downloaded.store(file.size, Ordering::Relaxed);
                set_job(&job, "skipped", Some("目标文件已存在，已跳过".into()));
            }
            Err(DownloadError::Cancelled) => {
                set_job(&job, "paused", None);
                for rest in &files[index + 1..] {
                    if let Some(rest_job) = inner.jobs.lock().unwrap().get(&rest.fid).cloned() {
                        let status = rest_job.status.lock().unwrap().clone();
                        if status == "queued" {
                            set_job(&rest_job, "paused", None);
                        }
                    }
                }
                break;
            }
            Err(DownloadError::Msg(message)) => {
                set_job(&job, "error", Some(message));
            }
        }
    }
}

#[tauri::command]
fn cancel_download(state: State<'_, AppState>, fid: String) -> Result<(), String> {
    if let Some(flag) = state.inner.cancels.lock().unwrap().get(&fid).cloned() {
        flag.store(true, Ordering::Relaxed);
    }
    if let Some(job) = state.inner.jobs.lock().unwrap().get(&fid).cloned() {
        let status = job.status.lock().unwrap().clone();
        if matches!(status.as_str(), "queued" | "downloading") {
            set_job(&job, "pausing", None);
        }
    }
    Ok(())
}

#[tauri::command]
fn get_downloads(state: State<'_, AppState>) -> Vec<DownloadView> {
    let mut views: Vec<DownloadView> = state
        .inner
        .jobs
        .lock()
        .unwrap()
        .values()
        .map(|job| DownloadView {
            seq: job.seq,
            fid: job.fid.clone(),
            name: job.name.clone(),
            path: job.path.clone(),
            total: job.total,
            downloaded: job.downloaded.load(Ordering::Relaxed),
            status: job.status.lock().unwrap().clone(),
            error: job.error.lock().unwrap().clone(),
        })
        .collect();
    views.sort_by_key(|v| v.seq);
    views
}

#[tauri::command]
async fn pick_folder(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |path| {
        let _ = tx.send(path);
    });
    match rx.await {
        Ok(Some(path)) => Ok(Some(path.to_string())),
        _ => Ok(None),
    }
}

#[tauri::command]
fn default_download_dir() -> String {
    store::default_download_dir().to_string_lossy().to_string()
}

#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    let path = PathBuf::from(path.trim());
    if !path.is_dir() {
        return Err("目录不存在".into());
    }
    #[cfg(target_os = "macos")]
    let spawned = std::process::Command::new("open").arg(&path).spawn();
    #[cfg(target_os = "windows")]
    let spawned = std::process::Command::new("explorer").arg(&path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let spawned = std::process::Command::new("xdg-open").arg(&path).spawn();
    spawned
        .map(|_| ())
        .map_err(|e| format!("无法打开目录：{e}"))
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let inner = Arc::new(Inner::new());
            app.manage(AppState {
                inner: inner.clone(),
            });
            tauri::async_runtime::spawn(async move {
                refresh_account(&inner).await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            account_status,
            check_account,
            start_login,
            login_status,
            logout,
            resolve_share,
            start_download,
            cancel_download,
            get_downloads,
            pick_folder,
            default_download_dir,
            open_folder
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
