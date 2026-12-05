use std::fs;
use std::io::Write;
use std::path::PathBuf;

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("quark-downloader")
}

pub fn cookie_path() -> PathBuf {
    config_dir().join("cookie.txt")
}

fn ensure_dir() -> Result<(), String> {
    let dir = config_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建配置目录：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub fn load_cookie() -> Option<String> {
    let value = fs::read_to_string(cookie_path()).ok()?;
    let value = value.trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

pub fn save_cookie(cookie: &str) -> Result<(), String> {
    ensure_dir()?;
    let dest = cookie_path();
    let tmp = config_dir().join(format!(".cookie-{}", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|e| format!("无法写入登录信息：{e}"))?;
    file.write_all(cookie.trim().as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("无法写入登录信息：{e}"))?;
    drop(file);
    fs::rename(&tmp, &dest).map_err(|e| format!("无法保存登录信息：{e}"))?;
    Ok(())
}

pub fn clear_cookie() {
    let _ = fs::remove_file(cookie_path());
}

pub fn default_download_dir() -> PathBuf {
    dirs::download_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Quark")
}
