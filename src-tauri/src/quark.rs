use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT_ENCODING, COOKIE, ORIGIN, REFERER, SET_COOKIE, USER_AGENT,
};
use reqwest::{Client, Response};
use serde_json::{json, Value};
use url::Url;

use crate::model::ShareFile;

pub const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) quark-cloud-drive/2.5.56 Chrome/100.0.4896.160 Electron/18.3.5.12-a038f7b798 Safari/537.36 Channel/pckk_other_ch";
pub const LINKSWIFT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36 QuarkPC/6.9.7.761 QuarkCloudDrivePC/6.9.7.761 quark-cloud-drive/2.5.40";
pub const BASE: &str = "https://drive-pc.quark.cn/1/clouddrive/";
pub const SOCIAL_TOKEN_URL: &str =
    "https://drive-social-api.quark.cn/1/clouddrive/chat/conv/file/acquire_dl_token";
pub const ACCOUNT_URL: &str = "https://pan.quark.cn/account/info";
pub const QR_TOKEN_URL: &str = "https://uop.quark.cn/cas/ajax/getTokenForQrcodeLogin";
pub const QR_POLL_URL: &str =
    "https://uop.quark.cn/cas/ajax/getServiceTicketByQrcodeToken";
pub const QR_BASE: &str = "https://su.quark.cn/4_eMHBJ";

#[derive(Debug, Clone)]
pub enum QuarkError {
    PasscodeRequired,
    Auth,
    Api(String),
    Network(String),
    Invalid(String),
}

impl QuarkError {
    pub fn to_frontend(&self) -> String {
        match self {
            QuarkError::PasscodeRequired => "PASSCODE_REQUIRED:需要提取码".into(),
            QuarkError::Auth => "AUTH_REQUIRED:登录已失效，请重新扫码登录".into(),
            QuarkError::Api(msg) => msg.clone(),
            QuarkError::Network(msg) => msg.clone(),
            QuarkError::Invalid(msg) => msg.clone(),
        }
    }
}

impl fmt::Display for QuarkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_frontend())
    }
}

impl std::error::Error for QuarkError {}

pub fn net_error(err: reqwest::Error) -> QuarkError {
    if err.is_timeout() {
        QuarkError::Network("网络超时，请稍后重试".into())
    } else if err.is_connect() {
        QuarkError::Network("无法连接夸克服务器，请检查网络".into())
    } else {
        QuarkError::Network("网络请求失败，请稍后重试".into())
    }
}

fn api_error(message: &str, code: i64) -> QuarkError {
    let message = message.trim();
    if message.is_empty() {
        QuarkError::Api(format!("夸克接口返回错误（{code}）"))
    } else {
        let capped: String = message.chars().take(180).collect();
        QuarkError::Api(capped)
    }
}

fn safe_message(value: &Value) -> String {
    value
        .get("message")
        .and_then(|m| m.as_str())
        .or_else(|| value.get("error").and_then(|m| m.as_str()))
        .unwrap_or("")
        .to_string()
}

fn code_of(value: &Value) -> i64 {
    value
        .get("code")
        .and_then(|c| c.as_i64().or_else(|| c.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(-1)
}

/// Minimal cookie store for the QR login flow. All cookies are scoped to Quark
/// domains because these requests only ever target them.
#[derive(Default, Clone)]
pub struct CookieJar {
    pub map: BTreeMap<String, String>,
}

impl CookieJar {
    pub fn absorb(&mut self, headers: &HeaderMap) {
        for raw in headers.get_all(SET_COOKIE) {
            let Ok(text) = raw.to_str() else { continue };
            let first = text.split(';').next().unwrap_or("");
            let Some((key, value)) = first.split_once('=') else {
                continue;
            };
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            let lower = text.to_ascii_lowercase();
            if value.trim().is_empty() || lower.contains("max-age=0") || lower.contains("expires=thu, 01 jan 1970") {
                self.map.remove(key);
            } else {
                self.map.insert(key.to_string(), value.trim().to_string());
            }
        }
    }

    pub fn header(&self) -> String {
        self.map
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

pub fn merge_cookie(base: &str, updates: &BTreeMap<String, String>) -> String {
    let mut map = BTreeMap::new();
    for pair in base.split(';') {
        let (key, value) = match pair.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => continue,
        };
        if !key.is_empty() {
            map.insert(key.to_string(), value.to_string());
        }
    }
    for (key, value) in updates {
        if key.is_empty() {
            continue;
        }
        if value.is_empty() {
            map.remove(key);
        } else {
            map.insert(key.clone(), value.clone());
        }
    }
    map.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn headers_for(cookie: Option<&str>, user_agent: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(UA));
    if let Ok(value) = HeaderValue::from_str(user_agent) {
        headers.insert(USER_AGENT, value);
    }
    headers.insert(REFERER, HeaderValue::from_static("https://pan.quark.cn/"));
    headers.insert(ORIGIN, HeaderValue::from_static("https://pan.quark.cn"));
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    if let Some(cookie) = cookie {
        if !cookie.is_empty() {
            if let Ok(value) = HeaderValue::from_str(cookie) {
                headers.insert(COOKIE, value);
            }
        }
    }
    headers
}

async fn json_response(resp: Response) -> Result<Value, QuarkError> {
    let status = resp.status();
    let text = resp.text().await.map_err(net_error)?;
    if !status.is_success() {
        return Err(QuarkError::Network(format!(
            "服务器返回 HTTP {}",
            status.as_u16()
        )));
    }
    serde_json::from_str(&text).map_err(|_| QuarkError::Api("夸克接口返回格式异常".into()))
}

pub fn safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.chars().any(|c| c.is_control())
}

fn validate_cdn_url(raw: &str) -> Result<Url, QuarkError> {
    let url = Url::parse(raw).map_err(|_| QuarkError::Invalid("下载地址格式异常".into()))?;
    if url.scheme() != "https" {
        return Err(QuarkError::Invalid("下载地址不是 HTTPS".into()));
    }
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if !host.ends_with(".drive.quark.cn") {
        return Err(QuarkError::Invalid("下载地址域名不在允许范围".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(QuarkError::Invalid("下载地址包含异常凭据".into()));
    }
    if url.port().is_some() && url.port() != Some(443) {
        return Err(QuarkError::Invalid("下载地址端口异常".into()));
    }
    Ok(url)
}

#[derive(Clone)]
pub struct DownloadSource {
    pub url: String,
    pub cookie: String,
    pub user_agent: String,
}

pub struct QuarkClient {
    http: Client,
    cookie: Option<String>,
}

impl QuarkClient {
    pub fn new(http: Client, cookie: Option<String>) -> Self {
        Self { http, cookie }
    }

    fn base_query() -> Vec<(&'static str, String)> {
        vec![
            ("pr", "ucpro".into()),
            ("fr", "pc".into()),
            ("uc_param_str", String::new()),
        ]
    }

    fn cookie(&self) -> Option<&str> {
        self.cookie.as_deref().filter(|c| !c.is_empty())
    }

    pub async fn share_token(
        &self,
        pwd_id: &str,
        passcode: &str,
    ) -> Result<String, QuarkError> {
        let url = format!("{BASE}share/sharepage/token");
        let body = json!({ "pwd_id": pwd_id, "passcode": passcode });
        let resp = self
            .http
            .post(url)
            .query(&Self::base_query())
            .headers(headers_for(self.cookie(), UA))
            .json(&body)
            .send()
            .await
            .map_err(net_error)?;
        let value = json_response(resp).await?;
        let code = code_of(&value);
        if code != 0 {
            let message = safe_message(&value);
            let needs_passcode = passcode.is_empty()
                && (message.contains("提取码")
                    || message.contains("密码")
                    || message.to_ascii_lowercase().contains("passcode")
                    || code == 41004
                    || code == 41006);
            return Err(if needs_passcode {
                QuarkError::PasscodeRequired
            } else {
                api_error(&message, code)
            });
        }
        value
            .pointer("/data/stoken")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .ok_or_else(|| QuarkError::Api("分享令牌缺失".into()))
    }

    pub async fn list_share(
        &self,
        pwd_id: &str,
        stoken: &str,
        root_fid: &str,
    ) -> Result<Vec<ShareFile>, QuarkError> {
        let mut files = Vec::new();
        let mut stack: Vec<(String, String, usize)> =
            vec![(root_fid.to_string(), String::new(), 0)];
        let mut visited = 0usize;

        while let Some((fid, prefix, depth)) = stack.pop() {
            if depth > 32 {
                return Err(QuarkError::Invalid("分享目录层级过深".into()));
            }
            let mut page: u64 = 1;
            loop {
                let mut query = Self::base_query();
                query.push(("pwd_id", pwd_id.into()));
                query.push(("stoken", stoken.into()));
                query.push(("pdir_fid", fid.clone()));
                query.push(("force", "0".into()));
                query.push(("_page", page.to_string()));
                query.push(("_size", "50".into()));
                query.push(("_fetch_total", "1".into()));
                query.push(("_sort", "file_type:asc,updated_at:desc".into()));
                query.push(("ver", "2".into()));

                let resp = self
                    .http
                    .get(format!("{BASE}share/sharepage/detail"))
                    .query(&query)
                    .headers(headers_for(self.cookie(), UA))
                    .send()
                    .await
                    .map_err(net_error)?;
                let value = json_response(resp).await?;
                let code = code_of(&value);
                if code != 0 {
                    let message = safe_message(&value);
                    let lower = message.to_ascii_lowercase();
                    if lower.contains("stoken")
                        || lower.contains("登录")
                        || lower.contains("分享已失效")
                        || code == 41008
                    {
                        return Err(QuarkError::Api(if message.is_empty() {
                            "分享已失效或需要重新登录".into()
                        } else {
                            message
                        }));
                    }
                    return Err(api_error(&message, code));
                }

                let items = value
                    .pointer("/data/list")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let total = value
                    .pointer("/metadata/_total")
                    .and_then(|v| {
                        v.as_u64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    })
                    .unwrap_or(0);

                for item in &items {
                    visited += 1;
                    if visited > 50_000 {
                        return Err(QuarkError::Invalid("分享文件数量过多".into()));
                    }
                    let name = item
                        .get("file_name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if !safe_file_name(&name) {
                        return Err(QuarkError::Invalid("分享中包含不安全的文件名".into()));
                    }
                    let item_fid = item
                        .get("fid")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if item_fid.is_empty() {
                        continue;
                    }
                    let relative = if prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{prefix}/{name}")
                    };
                    let is_dir = item
                        .get("dir")
                        .map(|v| v.as_bool().unwrap_or_else(|| v.as_u64() == Some(1)))
                        .unwrap_or(false);
                    if is_dir {
                        stack.push((item_fid, relative, depth + 1));
                    } else {
                        let size = item
                            .get("size")
                            .and_then(|v| {
                                v.as_u64()
                                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                            })
                            .unwrap_or(0);
                        let share_fid_token = item
                            .get("share_fid_token")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        files.push(ShareFile {
                            fid: item_fid,
                            name,
                            path: relative,
                            size,
                            share_fid_token,
                        });
                    }
                }

                if items.is_empty() || page.saturating_mul(50) >= total {
                    break;
                }
                page += 1;
            }
        }

        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }

    pub async fn download_info(
        &self,
        pwd_id: &str,
        stoken: &str,
        fid: &str,
        share_fid_token: &str,
    ) -> Result<DownloadSource, QuarkError> {
        let base_cookie = self.cookie().unwrap_or("").to_string();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
            .to_string();

        let mut social_cookie = BTreeMap::new();
        let social_token = self
            .social_token(&now, &mut social_cookie)
            .await
            .unwrap_or_default();

        let base_body = json!({
            "fids": [fid],
            "fids_token": [share_fid_token],
            "pwd_id": pwd_id,
            "stoken": stoken,
        });

        let mut attempts: Vec<(Vec<(&'static str, &'static str)>, Value, &'static str, String)> =
            Vec::new();

        if !social_token.is_empty() {
            let mut body = base_body.clone();
            if let Some(obj) = body.as_object_mut() {
                obj.insert("speedup_session".into(), json!(""));
                obj.insert("token".into(), json!(social_token));
            }
            attempts.push((
                vec![
                    ("pr", "ucpro"),
                    ("fr", "pc"),
                    ("sys", "win32"),
                    ("ve", "6.9.7.761"),
                ],
                body,
                LINKSWIFT_UA,
                merge_cookie(&base_cookie, &social_cookie),
            ));
        }

        attempts.push((
            vec![
                ("pr", "ucpro"),
                ("fr", "pc"),
                ("uc_param_str", ""),
                ("sys", "win32"),
                ("ve", "2.5.56"),
                ("ut", ""),
                ("guid", ""),
            ],
            base_body,
            UA,
            base_cookie,
        ));

        for (params, body, user_agent, cookie) in attempts {
            let resp = match self
                .http
                .post(format!("{BASE}file/download"))
                .query(&params)
                .headers(headers_for(Some(&cookie), user_agent))
                .json(&body)
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(_) => continue,
            };
            let mut response_cookies = BTreeMap::new();
            for raw in resp.headers().get_all(SET_COOKIE) {
                if let Ok(text) = raw.to_str() {
                    if let Some((key, value)) = text.split(';').next().unwrap_or("").split_once('=') {
                        if !key.trim().is_empty() {
                            response_cookies
                                .insert(key.trim().to_string(), value.trim().to_string());
                        }
                    }
                }
            }
            let value = match json_response(resp).await {
                Ok(value) => value,
                Err(_) => continue,
            };
            let code = code_of(&value);
            let url = value
                .pointer("/data/0/download_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if code != 0 || url.is_empty() {
                continue;
            }
            if validate_cdn_url(url).is_err() {
                continue;
            }
            return Ok(DownloadSource {
                url: url.to_string(),
                cookie: merge_cookie(&cookie, &response_cookies),
                user_agent: user_agent.to_string(),
            });
        }

        Err(QuarkError::Api(
            "无法获取有效的下载地址，请检查账号和分享状态".into(),
        ))
    }

    async fn social_token(
        &self,
        now: &str,
        social_cookie: &mut BTreeMap<String, String>,
    ) -> Result<String, QuarkError> {
        let params = vec![
            ("pr", "ucpro"),
            ("fr", "pc"),
            ("sys", "win32"),
            ("ve", "6.9.7.761"),
            ("fr", "win"),
            ("la", "zh-CN"),
            ("ch", "pckk@product_guanwan"),
        ];
        let body = json!({
            "conversation_id": format!("300000{now}"),
            "conversation_type": 3,
            "msg_id": format!("{now}000"),
        });
        let resp = self
            .http
            .post(SOCIAL_TOKEN_URL)
            .query(&params)
            .headers(headers_for(self.cookie(), LINKSWIFT_UA))
            .json(&body)
            .send()
            .await
            .map_err(net_error)?;
        for raw in resp.headers().get_all(SET_COOKIE) {
            if let Ok(text) = raw.to_str() {
                if let Some((key, value)) = text.split(';').next().unwrap_or("").split_once('=') {
                    if !key.trim().is_empty() {
                        social_cookie.insert(key.trim().to_string(), value.trim().to_string());
                    }
                }
            }
        }
        let value = json_response(resp).await?;
        if code_of(&value) != 0 {
            return Ok(String::new());
        }
        Ok(value
            .pointer("/data/token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string())
    }
}

#[derive(Debug, Clone)]
pub enum AccountState {
    Valid(String),
    Invalid,
    Unknown,
}

pub async fn account_state(http: &Client, cookie: &str) -> AccountState {
    if cookie.trim().is_empty() {
        return AccountState::Invalid;
    }
    let resp = match http
        .get(ACCOUNT_URL)
        .query(&[("fr", "pc"), ("platform", "pc")])
        .headers(headers_for(Some(cookie), UA))
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(_) => return AccountState::Unknown,
    };
    if resp.status() != reqwest::StatusCode::OK {
        return AccountState::Unknown;
    }
    let value = match resp.json::<Value>().await {
        Ok(value) => value,
        Err(_) => return AccountState::Unknown,
    };
    let success = value.get("success").and_then(|v| v.as_bool()) == Some(true);
    let code_ok = value.get("code").and_then(|v| v.as_str()) == Some("OK");
    if success && code_ok {
        match value.get("data") {
            Some(Value::Object(data)) => {
                if let Some(nickname) = data.get("nickname").and_then(|v| v.as_str()) {
                    if !nickname.is_empty() {
                        return AccountState::Valid(nickname.to_string());
                    }
                }
                AccountState::Invalid
            }
            Some(Value::Null) | None => AccountState::Invalid,
            _ => AccountState::Unknown,
        }
    } else {
        AccountState::Unknown
    }
}

pub async fn qr_login_token(http: &Client, jar: &mut CookieJar) -> Result<String, QuarkError> {
    let resp = http
        .get(QR_TOKEN_URL)
        .query(&[
            ("client_id", "532"),
            ("v", "1.2"),
            ("request_id", &uuid::Uuid::new_v4().simple().to_string()),
        ])
        .headers(headers_for(None, UA))
        .send()
        .await
        .map_err(net_error)?;
    jar.absorb(resp.headers());
    let value = json_response(resp).await?;
    let status = value.get("status").and_then(|v| v.as_i64()).unwrap_or(0);
    let token = value
        .pointer("/data/members/token")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if status != 2_000_000 || token.is_empty() {
        return Err(QuarkError::Api("无法创建登录二维码".into()));
    }
    Ok(token.to_string())
}

pub async fn qr_login_poll(
    http: &Client,
    jar: &mut CookieJar,
    token: &str,
) -> Result<Option<String>, QuarkError> {
    let cookie = jar.header();
    let resp = http
        .get(QR_POLL_URL)
        .query(&[
            ("client_id", "532"),
            ("v", "1.2"),
            ("token", token),
            ("request_id", &uuid::Uuid::new_v4().simple().to_string()),
        ])
        .headers(headers_for(
            if cookie.is_empty() { None } else { Some(&cookie) },
            UA,
        ))
        .send()
        .await
        .map_err(net_error)?;
    jar.absorb(resp.headers());
    let value = json_response(resp).await?;
    let ticket = value
        .pointer("/data/members/service_ticket")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if ticket.is_empty() {
        Ok(None)
    } else {
        Ok(Some(ticket.to_string()))
    }
}

/// Exchanges a scanned ticket for the account cookie, validates it, and returns
/// `(cookie, nickname)`. Credentials never leave this function.
pub async fn qr_login_finish(
    http: &Client,
    jar: &mut CookieJar,
    ticket: &str,
) -> Result<(String, String), QuarkError> {
    let cookie = jar.header();
    let resp = http
        .get(ACCOUNT_URL)
        .query(&[("st", ticket), ("lw", "scan")])
        .headers(headers_for(
            if cookie.is_empty() { None } else { Some(&cookie) },
            UA,
        ))
        .send()
        .await
        .map_err(net_error)?;
    if !resp.status().is_success() && !resp.status().is_redirection() {
        return Err(QuarkError::Auth);
    }
    jar.absorb(resp.headers());

    // Ask the drive endpoint once so the browser/desktop cookie set is complete.
    let cookie = jar.header();
    if let Ok(resp) = http
        .get(format!("{BASE}file/sort"))
        .query(&[
            ("pr", "ucpro"),
            ("fr", "pc"),
            ("pdir_fid", "0"),
            ("_page", "1"),
            ("_size", "1"),
        ])
        .headers(headers_for(
            if cookie.is_empty() { None } else { Some(&cookie) },
            UA,
        ))
        .send()
        .await
    {
        jar.absorb(resp.headers());
        let _ = resp.bytes().await;
    }

    let cookie = jar.header();
    if cookie.is_empty() {
        return Err(QuarkError::Auth);
    }
    match account_state(http, &cookie).await {
        AccountState::Valid(nickname) => Ok((cookie, nickname)),
        AccountState::Invalid => Err(QuarkError::Auth),
        AccountState::Unknown => Err(QuarkError::Network(
            "无法确认账号状态，请检查网络后重试".into(),
        )),
    }
}

pub fn qr_svg(content: &str) -> Result<String, String> {
    let code = qrcode::QrCode::new(content.as_bytes()).map_err(|_| "二维码生成失败".to_string())?;
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(232, 232)
        .quiet_zone(true)
        .build();
    Ok(svg)
}

/// Validates that a candidate download URL is HTTPS on a Quark CDN host.
pub fn is_allowed_cdn(raw: &str) -> bool {
    validate_cdn_url(raw).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_cookie_updates() {
        let mut updates = BTreeMap::new();
        updates.insert("__puus".to_string(), "new".to_string());
        let merged = merge_cookie("a=1; __puus=old; b=2", &updates);
        assert_eq!(merged, "__puus=new; a=1; b=2");
    }

    #[test]
    fn rejects_untrusted_cdn() {
        assert!(is_allowed_cdn("https://dl-c-sz-u.drive.quark.cn/data"));
        assert!(!is_allowed_cdn("https://evil.example/a"));
        assert!(!is_allowed_cdn("http://dl-c-sz-u.drive.quark.cn/data"));
        assert!(!is_allowed_cdn("https://evildrive.quark.cn/a"));
    }
}
