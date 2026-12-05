use serde::Serialize;

/// A downloadable file inside a share. `share_fid_token` is required by the
/// Quark download API but must never be sent to the WebView.
#[derive(Debug, Clone, Serialize)]
pub struct ShareFile {
    pub fid: String,
    pub name: String,
    pub path: String,
    pub size: u64,
    #[serde(skip)]
    pub share_fid_token: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShareListing {
    pub pwd_id: String,
    pub files: Vec<ShareFile>,
    pub total_size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadView {
    pub seq: u64,
    pub fid: String,
    pub name: String,
    pub path: String,
    pub total: u64,
    pub downloaded: u64,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountView {
    /// valid / invalid / unknown / checking
    pub state: String,
    pub nickname: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoginView {
    /// idle / starting / waiting / checking / done / error
    pub state: String,
    pub message: String,
    pub qr_svg: Option<String>,
    pub nickname: Option<String>,
}

impl LoginView {
    pub fn idle() -> Self {
        Self {
            state: "idle".into(),
            message: String::new(),
            qr_svg: None,
            nickname: None,
        }
    }
}

impl AccountView {
    pub fn unknown(message: impl Into<String>) -> Self {
        Self {
            state: "unknown".into(),
            nickname: None,
            message: message.into(),
        }
    }
}
