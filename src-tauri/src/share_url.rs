use url::Url;

#[derive(Debug, Clone)]
pub struct ParsedShare {
    pub pwd_id: String,
    pub passcode: Option<String>,
    pub sub_fid: Option<String>,
}

fn valid_pwd_id(value: &str) -> bool {
    let len = value.len();
    (4..=64).contains(&len)
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn clean_passcode(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let value: String = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(16)
        .collect();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn extract_passcode_from_text(raw: &str) -> Option<String> {
    for marker in ["提取码", "提取碼", "密码", "密碼", "passcode", "pwd"] {
        if let Some(pos) = raw.find(marker) {
            let rest = raw[pos + marker.len()..].trim_start_matches(|c: char| {
                !c.is_ascii_alphanumeric()
            });
            let code: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .take(16)
                .collect();
            if code.len() >= 3 {
                return Some(code);
            }
        }
    }
    None
}

/// Accepts a full share URL, a URL without scheme, or a bare share id.
///
/// Supported forms:
///   https://pan.quark.cn/s/<pwd_id>
///   https://pan.quark.cn/s/<pwd_id>?pwd=<code>
///   https://pan.quark.cn/s/<pwd_id>#/list/share/<fid>
pub fn parse_share_url(input: &str) -> Result<ParsedShare, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("请输入夸克分享链接".into());
    }

    // Pull a quark share URL out of pasted text like "分享文件：xxx 链接：https://..."
    // and stop at the first non-ASCII character, so trailing text such as
    // "，提取码 abcd" (with no space) is not treated as part of the URL.
    let candidate = if let Some(pos) = raw.find("pan.quark.cn/s/") {
        raw[pos..]
            .chars()
            .take_while(|c| c.is_ascii_graphic())
            .collect::<String>()
    } else {
        raw.split_whitespace().next().unwrap_or("").to_string()
    };
    let candidate = candidate.as_str();

    // Fall back to a passcode written next to the link in pasted share text.
    let text_passcode = extract_passcode_from_text(raw);

    if !candidate.contains("://") && !candidate.contains('/') {
        if valid_pwd_id(candidate) {
            return Ok(ParsedShare {
                pwd_id: candidate.to_string(),
                passcode: None,
                sub_fid: None,
            });
        }
        return Err("无法识别分享链接".into());
    }

    let normalized = if candidate.contains("://") {
        candidate.to_string()
    } else {
        format!("https://{candidate}")
    };
    let url = Url::parse(&normalized).map_err(|_| "无法识别分享链接".to_string())?;

    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if host != "pan.quark.cn" && !host.ends_with(".pan.quark.cn") {
        return Err("请使用 pan.quark.cn 的分享链接".into());
    }

    let segments: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    let pwd_id = match (segments.first().copied(), segments.get(1).copied()) {
        (Some("s"), Some(id)) => id.to_string(),
        _ => return Err("链接格式不是 /s/<分享ID>".into()),
    };
    if !valid_pwd_id(&pwd_id) {
        return Err("分享 ID 格式异常".into());
    }

    let mut passcode = None;
    for (key, value) in url.query_pairs() {
        if matches!(key.as_ref(), "pwd" | "passcode" | "password" | "code") {
            passcode = clean_passcode(value.as_ref());
            if passcode.is_some() {
                break;
            }
        }
    }

    // Some copied links put the passcode in the fragment: #/list/share/<fid>?pwd=xxxx
    let mut sub_fid = None;
    if passcode.is_none() {
        passcode = text_passcode;
    }
    if let Some(fragment) = url.fragment() {
        let (path, query) = match fragment.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (fragment, None),
        };
        if passcode.is_none() {
            if let Some(query) = query {
                for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
                    if matches!(key.as_ref(), "pwd" | "passcode" | "password" | "code") {
                        passcode = clean_passcode(value.as_ref());
                        if passcode.is_some() {
                            break;
                        }
                    }
                }
            }
        }
        if let Some(pos) = path.find("list/share/") {
            if let Some(fid) = path[pos + "list/share/".len()..].split('/').next() {
                let fid = fid.trim();
                if valid_pwd_id(fid) {
                    sub_fid = Some(fid.to_string());
                }
            }
        }
    }

    Ok(ParsedShare {
        pwd_id,
        passcode,
        sub_fid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_url() {
        let p = parse_share_url("https://pan.quark.cn/s/d0d3bce6036e").unwrap();
        assert_eq!(p.pwd_id, "d0d3bce6036e");
        assert!(p.passcode.is_none());
        assert!(p.sub_fid.is_none());
    }

    #[test]
    fn parses_passcode_and_subdir() {
        let p = parse_share_url(
            "https://pan.quark.cn/s/abc123?pwd=4x7k#/list/share/26e1363340f9421f84e2c7565cc08550",
        )
        .unwrap();
        assert_eq!(p.pwd_id, "abc123");
        assert_eq!(p.passcode.as_deref(), Some("4x7k"));
        assert_eq!(
            p.sub_fid.as_deref(),
            Some("26e1363340f9421f84e2c7565cc08550")
        );
    }

    #[test]
    fn extracts_from_pasted_text() {
        let p = parse_share_url("分享文件 链接：https://pan.quark.cn/s/deadbeef12 提取码 abcd").unwrap();
        assert_eq!(p.pwd_id, "deadbeef12");
        assert_eq!(p.passcode.as_deref(), Some("abcd"));
    }

    #[test]
    fn extracts_with_chinese_punctuation() {
        let p = parse_share_url("链接：https://pan.quark.cn/s/deadbeef12，提取码：abcd。").unwrap();
        assert_eq!(p.pwd_id, "deadbeef12");
        assert_eq!(p.passcode.as_deref(), Some("abcd"));
    }

    #[test]
    fn rejects_other_hosts() {
        assert!(parse_share_url("https://evil.example/s/abcd1234").is_err());
    }
}
