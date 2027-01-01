use crate::abogus::ab_sign;
use rand::Rng;
use regex::Regex;
use reqwest::{Client, Method};
use reqwest::redirect::Policy as RedirectPolicy;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub const UA_PC: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";
pub const UA_MOBILE: &str =
    "Mozilla/5.0 (Linux; Android 11; MI 11) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/99.0.4844.73 Mobile Safari/537.36";

pub const SSO_GET_QR: &str = "https://sso.douyin.com/get_qrcode/";
pub const SSO_CHECK_QR: &str = "https://sso.douyin.com/check_qrconnect/";
pub const SSO_SERVICE: &str = "https://www.douyin.com";

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn rand_ms_token() -> String {
    let mut rng = rand::thread_rng();
    let alphanum: Vec<char> =
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789".chars().collect();
    let mut s: String = (0..116).map(|_| alphanum[rng.gen_range(0..alphanum.len())]).collect();
    s.push_str("==");
    s
}

fn re(pattern: &'static str) -> &'static Regex {
    static LOCK: OnceLock<BTreeMap<&'static str, Regex>> = OnceLock::new();
    let map = LOCK.get_or_init(|| {
        let mut m = BTreeMap::new();
        m.insert(
            "router",
            Regex::new(r"window\._ROUTER_DATA\s*=\s*\{").unwrap(),
        );
        m.insert("video_id", Regex::new(r"/(?:video|note|slides)/(\d+)").unwrap());
        m.insert("share_video", Regex::new(r"/share/video/(\d+)").unwrap());
        m.insert("sec_uid", Regex::new(r"/user/((?:MS4wLjABAAAA)[A-Za-z0-9_-]+)").unwrap());
        m.insert("mix_id", Regex::new(r"/(?:collection|mix)/(\d+)").unwrap());
        m.insert("first_url", Regex::new(r#"https?://[^\s"'，。,,;;]+"#).unwrap());
        m.insert("sanitize", Regex::new(r#"[\\/:*?"<>|#&$\x00-\x1f]"#).unwrap());
        m
    });
    map.get(pattern).unwrap()
}

/// Extract `window._ROUTER_DATA = {...};` JSON from an SSR share page.
fn extract_router_data(html: &str) -> Result<Value, String> {
    let m = re("router").find(html).ok_or("页面缺少 _ROUTER_DATA（可能被风控，请稍后重试）")?;
    let start = m.end() - 1; // position of '{'
    let bytes = html.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escape = false;
    let mut end = start;
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        let c = b as char;
        if escape {
            escape = false;
            continue;
        }
        match c {
            '\\' if in_str => escape = true,
            '"' => in_str = !in_str,
            '{' if !in_str => depth += 1,
            '}' if !in_str => {
                depth -= 1;
                if depth == 0 {
                    end = i + 1;
                    break;
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err("_ROUTER_DATA JSON 解析失败".into());
    }
    serde_json::from_str(&html[start..end]).map_err(|e| format!("_ROUTER_DATA JSON 无效: {e}"))
}

/// Cookie jar helper: merge name=value pairs, later values win.
pub fn merge_cookies(current: &str, incoming: &[&str]) -> String {
    let mut map: Vec<(String, String)> = current
        .split(';')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() {
                return None;
            }
            p.split_once('=').map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        })
        .collect();
    for raw in incoming {
        if let Some((k, v)) = raw.split_once('=') {
            let k = k.trim();
            if k.is_empty() {
                continue;
            }
            let v = v.trim().to_string();
            if let Some(e) = map.iter_mut().find(|(ek, _)| ek == k) {
                e.1 = v;
            } else {
                map.push((k.to_string(), v));
            }
        }
    }
    map.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
}

pub fn cookie_value(jar: &str, name: &str) -> Option<String> {
    jar.split(';').find_map(|p| {
        let p = p.trim();
        p.strip_prefix(&format!("{name}=")).map(|v| v.to_string())
    })
}

fn parse_set_cookie_headers(headers: &reqwest::header::HeaderMap) -> Vec<String> {
    let mut out = Vec::new();
    for v in headers.get_all("set-cookie") {
        if let Ok(s) = v.to_str() {
            let nv = s.split(';').next().unwrap_or("").trim().to_string();
            if nv.contains('=') {
                out.push(nv);
            }
        }
    }
    out
}

/// Normalize arbitrary user input (share text / link) into a canonical URL.
pub fn extract_url(text: &str) -> String {
    let t = text.trim();
    if let Some(m) = re("first_url").find(t) {
        return m.as_str().trim_end_matches('.').to_string();
    }
    t.to_string()
}

#[derive(Clone, Debug)]
pub enum Target {
    Video(String),
    User(String),
    Mix(String),
}

/// Parse a share link into a target type + id. `expand` resolves short links.
pub async fn parse_target(client: &Client, input: &str) -> Result<Target, String> {
    let mut url = extract_url(input);
    // short link: follow redirect
    if url.contains("v.douyin.com") {
        let resp = client
            .get(&url)
            .header("User-Agent", UA_MOBILE)
            .send()
            .await
            .map_err(|e| format!("短链解析失败: {e}"))?;
        url = resp.url().to_string();
    }
    if let Some(c) = re("video_id").captures(&url) {
        return Ok(Target::Video(c[1].to_string()));
    }
    if let Some(c) = re("share_video").captures(&url) {
        return Ok(Target::Video(c[1].to_string()));
    }
    if let Some(c) = re("sec_uid").captures(&url) {
        return Ok(Target::User(c[1].to_string()));
    }
    if let Some(c) = re("mix_id").captures(&url) {
        return Ok(Target::Mix(c[1].to_string()));
    }
    Err("无法识别链接类型，支持：单视频 /video/{id}、合集 /collection/{id}、用户主页 /user/{sec_uid} 或分享短链".into())
}

pub struct DouyinClient {
    pub client: Client,
}

impl DouyinClient {
    pub fn new() -> Self {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .redirect(RedirectPolicy::limited(10))
            .user_agent(UA_MOBILE)
            .build()
            .expect("http client");
        DouyinClient { client }
    }

    /// Mint a ttwid cookie from bytedance register endpoint.
    pub async fn mint_ttwid(&self) -> Result<String, String> {
        let body = serde_json::json!({
            "region": "cn",
            "aid": 1768,
            "needFid": false,
            "service": "www.douyin.com",
            "migrate_priority": {"mode": 4, "address": 4, "frequency": 0.9}
        });
        let resp = self
            .client
            .post("https://ttwid.bytedance.com/ttwid/union/register/")
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("ttwid 获取失败: {e}"))?;
        let cookies = parse_set_cookie_headers(resp.headers());
        let ttwid = cookies
            .iter()
            .find(|c| c.starts_with("ttwid="))
            .cloned()
            .ok_or("ttwid 获取失败：响应中无 cookie")?;
        Ok(ttwid)
    }

    /// Fetch the share page of a single video and return the first item JSON.
    pub async fn share_video_item(&self, aweme_id: &str, cookie: &str) -> Result<Value, String> {
        let url = format!("https://www.iesdouyin.com/share/video/{aweme_id}/");
        let resp = self
            .client
            .get(&url)
            .header("User-Agent", UA_MOBILE)
            .header("Referer", "https://www.douyin.com/")
            .header("Cookie", cookie)
            .send()
            .await
            .map_err(|e| format!("分享页请求失败: {e}"))?;
        let status = resp.status();
        let html = resp.text().await.map_err(|e| format!("分享页读取失败: {e}"))?;
        if !status.is_success() {
            return Err(format!("分享页返回 {status}"));
        }
        let data = extract_router_data(&html)?;
        let loader = data.get("loaderData").ok_or("分享页数据缺少 loaderData")?;
        let page = loader
            .as_object()
            .and_then(|o| o.iter().find(|(k, _)| k.starts_with("video_")))
            .map(|(_, v)| v)
            .ok_or("分享页数据缺少 video 页面")?;
        let res = page.get("videoInfoRes").ok_or("分享页数据缺少 videoInfoRes")?;
        let items = res
            .get("item_list")
            .and_then(|v| v.as_array())
            .ok_or("分享页数据缺少 item_list")?;
        if items.is_empty() {
            let reason = res
                .get("filter_list")
                .and_then(|f| f.as_array())
                .and_then(|f| f.first())
                .and_then(|f| f.get("filter_reason"))
                .and_then(|r| r.as_str())
                .unwrap_or("未知");
            return Err(format!("视频不可用（{reason}），可能已删除/私密/风控"));
        }
        Ok(items[0].clone())
    }

    /// Signed web API GET: params + a_bogus, cookies included.
    pub async fn api_get(
        &self,
        path: &str,
        extra: &[(&str, &str)],
        cookie: &str,
    ) -> Result<Value, String> {
        let ms = rand_ms_token();
        let mut pairs: Vec<(String, String)> = vec![
            ("device_platform".into(), "webapp".into()),
            ("aid".into(), "6383".into()),
            ("channel".into(), "channel_pc_web".into()),
            ("version_code".into(), "170400".into()),
            ("version_name".into(), "17.4.0".into()),
            ("cookie_enabled".into(), "true".into()),
            ("screen_width".into(), "1920".into()),
            ("screen_height".into(), "1080".into()),
            ("browser_language".into(), "zh-CN".into()),
            ("browser_platform".into(), "Win32".into()),
            ("browser_name".into(), "Chrome".into()),
            ("browser_version".into(), "126.0.0.0".into()),
            ("browser_online".into(), "true".into()),
            ("engine_name".into(), "Blink".into()),
            ("engine_version".into(), "126.0.0.0".into()),
            ("os_name".into(), "Windows".into()),
            ("os_version".into(), "10".into()),
            ("platform".into(), "WIN32".into()),
            ("cpu_core_num".into(), "16".into()),
            ("device_memory".into(), "8".into()),
            ("downlink".into(), "10".into()),
            ("effective_type".into(), "4g".into()),
            ("round_trip_time".into(), "50".into()),
            ("msToken".into(), ms.clone()),
        ];
        for (k, v) in extra {
            pairs.push((k.to_string(), v.to_string()));
        }
        let query: String = pairs
            .iter()
            .map(|(k, v)| format!("{}={}", k, urlencode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let a_bogus = ab_sign(&query, UA_PC);
        let url = format!("https://www.douyin.com{path}?{query}&a_bogus={}", urlencode(&a_bogus));
        let resp = self
            .client
            .get(&url)
            .header("User-Agent", UA_PC)
            .header("Referer", "https://www.douyin.com/")
            .header("Cookie", cookie)
            .send()
            .await
            .map_err(|e| format!("API 请求失败: {e}"))?;
        let status = resp.status();
        let body = resp.text().await.map_err(|e| format!("API 响应读取失败: {e}"))?;
        if body.contains("ArgusSecurityPlugin") || body.contains("uifid not found") {
            return Err("请求被风控拦截：需要有效的登录 Cookie（请扫码登录或粘贴 Cookie）".into());
        }
        if status.as_u16() == 403 {
            return Err("API 返回 403：Cookie 缺失或已过期，请重新登录".into());
        }
        let v: Value = serde_json::from_str(&body)
            .map_err(|_| format!("API 响应非 JSON（HTTP {status}）: {}", &body[..body.len().min(120)]))?;
        if let Some(code) = v.get("status_code").and_then(|c| c.as_i64()) {
            if code != 0 {
                let msg = v.get("status_msg").and_then(|m| m.as_str()).unwrap_or("");
                return Err(format!("API status_code={code} {msg}"));
            }
        }
        Ok(v)
    }

    pub async fn user_profile(&self, sec_uid: &str, cookie: &str) -> Result<(String, i64), String> {
        let v = self
            .api_get(
                "/aweme/v1/web/user/profile/other/",
                &[("sec_user_id", sec_uid), ("publish_video_strategy_type", "2"), ("source", "channel_pc_main")],
                cookie,
            )
            .await?;
        let user = v.get("user").ok_or("响应缺少 user 字段")?;
        let nickname = user.get("nickname").and_then(|n| n.as_str()).unwrap_or("").to_string();
        let count = user.get("aweme_count").and_then(|c| c.as_i64()).unwrap_or(0);
        Ok((nickname, count))
    }

    pub async fn user_posts_page(
        &self,
        sec_uid: &str,
        max_cursor: i64,
        cookie: &str,
    ) -> Result<(Vec<Value>, i64, bool), String> {
        let v = self
            .api_get(
                "/aweme/v1/web/aweme/post/",
                &[
                    ("sec_user_id", sec_uid),
                    ("max_cursor", &max_cursor.to_string()),
                    ("locate_item_id", "0"),
                    ("locate_query", "false"),
                    ("show_live_replay_strategy", "1"),
                    ("need_all_list", "false"),
                    ("count", "18"),
                ],
                cookie,
            )
            .await?;
        let list = v.get("aweme_list").and_then(|l| l.as_array()).cloned().unwrap_or_default();
        let cursor = v.get("max_cursor").and_then(|c| c.as_i64()).unwrap_or(0);
        let has_more = v.get("has_more").and_then(|h| h.as_i64()).unwrap_or(0) != 0;
        Ok((list, cursor, has_more))
    }

    pub async fn mix_detail(&self, mix_id: &str, cookie: &str) -> Result<String, String> {
        let v = self.api_get("/aweme/v1/web/mix/detail/", &[("mix_id", mix_id)], cookie).await?;
        let name = v
            .get("mix_info")
            .and_then(|m| m.get("mix_name"))
            .and_then(|n| n.as_str())
            .unwrap_or("");
        if !name.is_empty() {
            return Ok(name.to_string());
        }
        // fallback: first item of the mix carries mix_info
        let (list, _, _) = self.mix_page(mix_id, 0, cookie).await?;
        if let Some(first) = list.first() {
            if let Some(n) = first.pointer("/mix_info/mix_name").and_then(|n| n.as_str()) {
                return Ok(n.to_string());
            }
        }
        Ok(format!("合集 {mix_id}"))
    }

    pub async fn mix_page(
        &self,
        mix_id: &str,
        cursor: i64,
        cookie: &str,
    ) -> Result<(Vec<Value>, i64, bool), String> {
        let v = self
            .api_get(
                "/aweme/v1/web/mix/aweme/",
                &[("mix_id", mix_id), ("cursor", &cursor.to_string()), ("count", "10")],
                cookie,
            )
            .await?;
        let list = v.get("aweme_list").and_then(|l| l.as_array()).cloned().unwrap_or_default();
        let cur = v.get("cursor").and_then(|c| c.as_i64()).unwrap_or(cursor);
        let has_more = v.get("has_more").and_then(|h| h.as_i64()).unwrap_or(0) != 0;
        Ok((list, cur, has_more))
    }

    // ---------------- QR login ----------------

    pub async fn qr_create(&self) -> Result<(String, String), String> {
        let url = format!(
            "{SSO_GET_QR}?service={}&need_logo=false&need_short_url=false&device_platform=web_app&aid=6383",
            urlencode(SSO_SERVICE)
        );
        let resp = self
            .client
            .get(&url)
            .header("User-Agent", UA_PC)
            .header("Referer", "https://www.douyin.com/")
            .send()
            .await
            .map_err(|e| format!("二维码获取失败: {e}"))?;
        let text = resp.text().await.map_err(|e| e.to_string())?;
        let v: Value =
            serde_json::from_str(&text).map_err(|_| "二维码接口返回异常（可能被风控）".to_string())?;
        let data = v.get("data").ok_or("二维码接口缺少 data（可能被风控）")?;
        let token = data.get("token").and_then(|t| t.as_str()).ok_or("二维码缺少 token")?.to_string();
        let qr = data.get("qrcode_index_url").and_then(|q| q.as_str()).map(|s| s.to_string());
        let qr = match qr {
            Some(u) => u,
            None => {
                // qr is a base64 image
                data.get("qr").and_then(|q| q.as_str()).unwrap_or("").to_string()
            }
        };
        Ok((token, qr))
    }

    /// Poll QR status. Returns (status_str, redirect_url_opt, cookies)
    /// status: waiting | scanned | confirmed | expired
    pub async fn qr_check(&self, token: &str) -> Result<(String, Option<String>, Vec<String>), String> {
        let url = format!(
            "{SSO_CHECK_QR}?token={}&service={}&need_logo=false&need_short_url=false&device_platform=web_app&aid=6383",
            urlencode(token),
            urlencode(SSO_SERVICE)
        );
        let resp = self
            .client
            .get(&url)
            .header("User-Agent", UA_PC)
            .header("Referer", "https://www.douyin.com/")
            .send()
            .await
            .map_err(|e| format!("二维码状态查询失败: {e}"))?;
        let cookies = parse_set_cookie_headers(resp.headers());
        let text = resp.text().await.map_err(|e| e.to_string())?;
        let v: Value =
            serde_json::from_str(&text).map_err(|_| "二维码状态响应异常（可能被风控）".to_string())?;
        let data = v.get("data").ok_or("二维码状态响应缺少 data")?;
        let status = data.get("status").and_then(|s| s.as_i64()).unwrap_or(0);
        let redirect = data.get("redirect_url").and_then(|r| r.as_str()).map(|s| s.to_string());
        let st = match status {
            1 => "waiting",
            2 => "scanned",
            3 => "confirmed",
            5 => "expired",
            _ => "waiting",
        };
        Ok((st.to_string(), redirect, cookies))
    }

    /// Follow the login redirect chain (no auto-follow client) collecting cookies.
    pub async fn collect_login_cookies(&self, start_url: &str, base_cookie: &str) -> Result<String, String> {
        let noredirect = Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .redirect(RedirectPolicy::none())
            .user_agent(UA_PC)
            .build()
            .map_err(|e| e.to_string())?;
        let mut jar = base_cookie.to_string();
        let mut url = start_url.to_string();
        for _ in 0..8 {
            let resp = noredirect
                .request(Method::GET, &url)
                .header("Referer", "https://www.douyin.com/")
                .header("Cookie", &jar)
                .send()
                .await
                .map_err(|e| format!("登录回跳失败: {e}"))?;
            for c in parse_set_cookie_headers(resp.headers()) {
                jar = merge_cookies(&jar, &[&c]);
            }
            if let Some(loc) = resp.headers().get("location").and_then(|l| l.to_str().ok()) {
                url = if loc.starts_with("http") {
                    loc.to_string()
                } else {
                    format!("https://www.douyin.com{loc}")
                };
                continue;
            }
            break;
        }
        Ok(jar)
    }

}

pub fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'=' | b'&'
            | b'%' | b'+' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Extract download URL (no watermark) from an item JSON.
pub fn item_video_url(item: &Value) -> Option<String> {
    let uri = item
        .pointer("/video/play_addr/uri")
        .and_then(|u| u.as_str())
        .map(|s| s.to_string());
    if let Some(uri) = uri {
        if !uri.is_empty() {
            return Some(format!(
                "https://www.iesdouyin.com/aweme/v1/play/?video_id={uri}&ratio=1080p&line=0"
            ));
        }
    }
    let urls: Vec<String> = item
        .pointer("/video/play_addr/url_list")
        .and_then(|u| u.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    urls.into_iter()
        .next()
        .map(|u| u.replace("playwm", "play"))
}

pub fn item_image_urls(item: &Value) -> Vec<String> {
    item.get("images")
        .and_then(|i| i.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|img| {
                    img.get("url_list")
                        .and_then(|l| l.as_array())
                        .and_then(|l| l.last())
                        .and_then(|u| u.as_str())
                        .map(|s| s.to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn item_desc(item: &Value) -> String {
    item.get("desc").and_then(|d| d.as_str()).unwrap_or("").to_string()
}

pub fn item_aweme_id(item: &Value) -> String {
    item.get("aweme_id").and_then(|d| d.as_str()).unwrap_or("").to_string()
}


pub fn sanitize_filename(name: &str, max: usize) -> String {
    let cleaned = re("sanitize").replace_all(name, "_");
    let cleaned = cleaned.trim().trim_matches('_');
    let mut out: String = cleaned.chars().take(max).collect();
    if out.trim().is_empty() {
        out = "untitled".into();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_router_extract() {
        let html = r#"<html><script>window._ROUTER_DATA = {"a":{"b":"}{"}};</script></html>"#;
        let v = extract_router_data(html).unwrap();
        assert_eq!(v.pointer("/a/b").unwrap(), "}{");
    }

    #[test]
    fn test_parse_target() {
        let c = Client::new();
        let t = tokio::runtime::Runtime::new().unwrap();
        t.block_on(async {
            let t = parse_target(&c, "https://www.douyin.com/video/7584268373120404773").await.unwrap();
            assert!(matches!(t, Target::Video(_)));
            let t = parse_target(&c, "https://www.douyin.com/user/MS4wLjABAAAAZGCwvrGwvShMUF9b21J9_LOjZFc-Pwab8M1g31cKNHY").await.unwrap();
            assert!(matches!(t, Target::User(_)));
            let t = parse_target(&c, "https://www.douyin.com/collection/7300000000000000001").await.unwrap();
            assert!(matches!(t, Target::Mix(_)));
        });
    }

    #[test]
    fn test_sanitize() {
        assert_eq!(sanitize_filename("a/b:c*d", 10), "a_b_c_d");
    }
}
