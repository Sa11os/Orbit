//! GitHub Releases update checker, verified installer downloader, and installer launcher
//! using direct Windows WinHTTP, BCrypt SHA-256, and ShellExecuteW FFI (zero extra crates).

use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const REPO_URL_PREFIX: &str = "https://github.com/Sa11os/Orbit/";
const LATEST_API_URL: &str = "https://api.github.com/repos/Sa11os/Orbit/releases/latest";
const RELEASES_PAGE_URL: &str = "https://github.com/Sa11os/Orbit/releases";
const MAX_METADATA_BYTES: u64 = 2 * 1024 * 1024;
const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(3);
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 3600);
const RETRY_INTERVAL: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: bool,
}

fn parse_version(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let body = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let body = body.split('+').next()?;
    let (core, prerelease) = match body.split_once('-') {
        Some((c, pre)) if !pre.is_empty() => (c, true),
        _ => (body, false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(a), Some(b)) = (parse_version(latest), parse_version(current)) else {
        return false;
    };
    (a.major, a.minor, a.patch, !a.prerelease) > (b.major, b.minor, b.patch, !b.prerelease)
}

fn is_allowed_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "api.github.com" | "github.com" | "uploads.github.com"
    ) || (lower.ends_with(".githubusercontent.com") && lower.len() > ".githubusercontent.com".len())
}

fn parse_https_url(url: &str) -> Result<(String, u16, String), String> {
    if url.is_empty() || url.len() > 4096 || url.chars().any(char::is_control) {
        return Err("无效的下载地址".to_owned());
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "仅允许通过 HTTPS 访问 GitHub".to_owned())?;
    let rest = rest.split('#').next().unwrap_or(rest);
    let (authority, path) = match rest.find(['/', '?']) {
        Some(idx) => {
            let (a, p) = rest.split_at(idx);
            let normalized = if p.starts_with('/') {
                p.to_owned()
            } else {
                format!("/{p}")
            };
            (a, normalized)
        }
        None => (rest, "/".to_owned()),
    };
    if authority.is_empty() || authority.contains('@') || authority.contains(' ') {
        return Err("无效的服务器地址".to_owned());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.to_owned(),
            p.parse::<u16>().map_err(|_| "无效的端口号".to_owned())?,
        ),
        None => (authority.to_owned(), 443),
    };
    if host.is_empty() || !is_allowed_host(&host) {
        return Err(format!("拒绝访问非 GitHub 域名: {host}"));
    }
    Ok((host, port, path))
}

fn safe_installer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 160
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name.contains("..")
        && !name.chars().any(char::is_control)
        && name.to_ascii_lowercase().ends_with(".exe")
}

fn parse_sha256sums(content: &str, filename: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && name.eq_ignore_ascii_case(filename)
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{:.2} MB", bytes as f64 / MB)
    }
}

pub fn format_speed(bps: u64) -> String {
    format!("{}/s", format_bytes(bps))
}

fn now_epoch_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Downloaded,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub name: String,
    pub notes: String,
    pub published_at: String,
    pub html_url: String,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub checksums_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateState {
    pub status: UpdateStatus,
    pub current_version: String,
    pub release: Option<ReleaseInfo>,
    pub downloaded: u64,
    pub total: u64,
    pub speed_bps: u64,
    pub file_path: Option<PathBuf>,
    pub sha256: Option<String>,
    pub verified: bool,
    pub error: Option<String>,
    pub checked_at: Option<i64>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            status: UpdateStatus::Idle,
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            release: None,
            downloaded: 0,
            total: 0,
            speed_bps: 0,
            file_path: None,
            sha256: None,
            verified: false,
            error: None,
            checked_at: None,
        }
    }
}

impl UpdateState {
    fn finish_check(&mut self, result: Result<ReleaseInfo, String>, updates_dir: &Path) {
        self.checked_at = Some(now_epoch_millis());
        let release = match result {
            Ok(release) => release,
            Err(err) => {
                self.status = if self.file_path.is_some() {
                    UpdateStatus::Downloaded
                } else if self.release.is_some() {
                    UpdateStatus::Available
                } else {
                    UpdateStatus::Error
                };
                self.error = Some(err);
                return;
            }
        };
        self.error = None;
        let newer = is_newer(&release.version, &self.current_version);
        let path = updates_dir.join(&release.asset_name);
        let asset_size = if release.asset_size > 0 {
            release.asset_size
        } else {
            self.downloaded
        };
        if newer
            && self.verified
            && self.release.as_ref().is_some_and(|prev| {
                prev.version == release.version && prev.asset_url == release.asset_url
            })
            && asset_size > 0
            && self.file_path.as_deref() == Some(path.as_path())
            && fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == asset_size)
        {
            self.status = UpdateStatus::Downloaded;
        } else {
            self.status = if newer {
                UpdateStatus::Available
            } else {
                UpdateStatus::UpToDate
            };
            self.downloaded = 0;
            self.total = 0;
            self.speed_bps = 0;
            self.file_path = None;
            self.sha256 = None;
            self.verified = false;
        }
        self.release = newer.then_some(release);
    }
}

fn parse_release(json: &Value) -> Result<ReleaseInfo, String> {
    let tag = json["tag_name"]
        .as_str()
        .ok_or_else(|| "发布信息缺少版本号".to_owned())?
        .trim()
        .to_owned();
    let version = tag
        .strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(&tag)
        .to_owned();
    let parsed = parse_version(&tag).ok_or_else(|| format!("无法解析远端版本号: {tag}"))?;
    if json["draft"] == true || json["prerelease"] == true || parsed.prerelease {
        return Err("GitHub 返回的版本尚未正式发布".to_owned());
    }

    let name = json["name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&tag)
        .trim()
        .to_owned();
    let notes = json["body"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(3000)
        .collect::<String>();
    let published_at = json["published_at"].as_str().unwrap_or_default().to_owned();
    let html_url = json["html_url"]
        .as_str()
        .filter(|u| u.starts_with(REPO_URL_PREFIX))
        .unwrap_or(RELEASES_PAGE_URL)
        .to_owned();

    let assets = json["assets"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();

    let mut preferred: Option<(&str, &str, u64)> = None;
    let mut fallback: Option<(&str, &str, u64)> = None;
    let mut checksums_url: Option<String> = None;

    for asset in assets {
        let Some(aname) = asset["name"].as_str() else {
            continue;
        };
        let Some(url) = asset["browser_download_url"].as_str() else {
            continue;
        };
        if parse_https_url(url).is_err() {
            continue;
        }
        let size = asset["size"].as_u64().unwrap_or_default();
        if aname.eq_ignore_ascii_case("SHA256SUMS.txt") {
            checksums_url = Some(url.to_owned());
            continue;
        }
        if !safe_installer_name(aname) {
            continue;
        }
        let lower = aname.to_ascii_lowercase();
        if lower.contains("setup") && lower.contains("x64") {
            preferred = Some((aname, url, size));
        } else if fallback.is_none() {
            fallback = Some((aname, url, size));
        }
    }

    let (asset_name, asset_url, asset_size) = preferred
        .or(fallback)
        .map(|(n, u, s)| (n.to_owned(), u.to_owned(), s))
        .unwrap_or_default();

    Ok(ReleaseInfo {
        version,
        tag,
        name,
        notes,
        published_at,
        html_url,
        asset_name,
        asset_url,
        asset_size,
        checksums_url,
    })
}

fn release_from_redirect(location: &str) -> Result<ReleaseInfo, String> {
    let prefix = format!("{RELEASES_PAGE_URL}/tag/");
    let tag = location
        .strip_prefix(&prefix)
        .ok_or_else(|| "发布页链接无效".to_owned())?;
    let v = parse_version(tag).ok_or_else(|| "发布页版本号无效".to_owned())?;
    if tag != format!("v{}.{}.{}", v.major, v.minor, v.patch) {
        return Err("发布页缺少正式版本号".to_owned());
    }
    let mut release = parse_release(&serde_json::json!({"tag_name": tag, "html_url": location}))?;
    let base = format!("{RELEASES_PAGE_URL}/download/{tag}");
    release.asset_name = format!("Orbit-Setup-{}-x64.exe", release.version);
    release.asset_url = format!("{base}/{}", release.asset_name);
    release.checksums_url = Some(format!("{base}/SHA256SUMS.txt"));
    Ok(release)
}

#[derive(Default)]
pub struct UpdateSchedule {
    next: Option<Instant>,
    checked_at: Option<i64>,
    announced: Option<String>,
}

impl UpdateSchedule {
    pub fn set_enabled(&mut self, enabled: bool, now: Instant, delayed: bool) {
        if enabled != self.next.is_some() {
            self.next = enabled.then(|| {
                if delayed {
                    now + STARTUP_CHECK_DELAY
                } else {
                    now
                }
            });
        }
    }

    pub fn take_due(&mut self, now: Instant) -> bool {
        if self.next.is_some_and(|due| now >= due) {
            self.next = Some(now + CHECK_INTERVAL);
            return true;
        }
        false
    }

    pub fn observe(&mut self, state: &UpdateState, now: Instant) -> bool {
        if state.checked_at == self.checked_at {
            return false;
        }
        self.checked_at = state.checked_at;
        if self.next.is_none() {
            return false;
        }
        if state.error.is_some() {
            self.next = Some(now + RETRY_INTERVAL);
            return false;
        }
        self.next = Some(now + CHECK_INTERVAL);
        if state.status == UpdateStatus::Available
            && let Some(release) = &state.release
            && self.announced.as_ref() != Some(&release.version)
        {
            self.announced = Some(release.version.clone());
            return true;
        }
        false
    }
}

pub struct UpdateManager {
    updates_dir: PathBuf,
    state: Arc<Mutex<UpdateState>>,
    busy: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<UpdateState>,
    pub rx: mpsc::Receiver<UpdateState>,
}

impl UpdateManager {
    pub fn new(root_dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            updates_dir: root_dir.join("Updates"),
            state: Arc::new(Mutex::new(UpdateState::default())),
            busy: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
        }
    }

    pub fn check(&self) {
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let state = Arc::clone(&self.state);
        let busy = Arc::clone(&self.busy);
        let tx = self.tx.clone();
        let updates_dir = self.updates_dir.clone();

        if let Ok(mut guard) = state.lock() {
            guard.status = UpdateStatus::Checking;
            guard.error = None;
            let _ = tx.send(guard.clone());
        }

        let worker = thread::Builder::new()
            .name("orbit-update-check".into())
            .spawn(move || {
                let result = win_net::latest_release();
                if let Ok(mut guard) = state.lock() {
                    guard.finish_check(result, &updates_dir);
                    let _ = tx.send(guard.clone());
                }
                busy.store(false, Ordering::SeqCst);
            });
        if let Err(err) = worker {
            self.busy.store(false, Ordering::SeqCst);
            if let Ok(mut guard) = self.state.lock() {
                guard.finish_check(Err(format!("启动更新检查失败: {err}")), &self.updates_dir);
                let _ = self.tx.send(guard.clone());
            }
        }
    }

    pub fn download(&self) -> Result<(), String> {
        let release = {
            let guard = self.state.lock().map_err(|_| "更新状态锁异常".to_owned())?;
            guard
                .release
                .clone()
                .ok_or_else(|| "请先检查更新".to_owned())?
        };
        if release.asset_url.is_empty() || !safe_installer_name(&release.asset_name) {
            return Err("当前发布版本未包含可用的 Windows x64 安装包".to_owned());
        }
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(());
        }
        self.cancel.store(false, Ordering::SeqCst);

        let state = Arc::clone(&self.state);
        let busy = Arc::clone(&self.busy);
        let cancel = Arc::clone(&self.cancel);
        let tx = self.tx.clone();
        let updates_dir = self.updates_dir.clone();

        if let Ok(mut guard) = state.lock() {
            guard.status = UpdateStatus::Downloading;
            guard.downloaded = 0;
            guard.total = release.asset_size;
            guard.speed_bps = 0;
            guard.error = None;
            guard.file_path = None;
            guard.sha256 = None;
            guard.verified = false;
            let _ = tx.send(guard.clone());
        }

        let worker = thread::Builder::new()
            .name("orbit-update-download".into())
            .spawn(move || {
                let outcome = (|| -> Result<(PathBuf, String, bool), String> {
                    fs::create_dir_all(&updates_dir)
                        .map_err(|e| format!("创建更新下载目录失败: {e}"))?;
                    let expected_sha = if let Some(url) = &release.checksums_url {
                        let sums = win_net::http_get_bytes(url, false).map_err(|e| {
                            format!("获取安装包校验清单失败，请重试或前往发布页 ({e})")
                        })?;
                        let text = std::str::from_utf8(&sums)
                            .map_err(|_| "安装包校验清单编码无效".to_owned())?;
                        Some(
                            parse_sha256sums(text, &release.asset_name)
                                .ok_or_else(|| "校验清单缺少该安装包".to_owned())?,
                        )
                    } else {
                        None
                    };

                    let final_path = updates_dir.join(&release.asset_name);
                    if let Some(expected) = &expected_sha
                        && final_path.is_file()
                        && let Ok(existing_hash) = win_net::sha256_file(&final_path)
                        && existing_hash == *expected
                    {
                        return Ok((final_path, existing_hash, true));
                    }

                    let part_path = updates_dir.join(format!("{}.part", release.asset_name));
                    let _ = fs::remove_file(&part_path);
                    let mut file = File::create(&part_path)
                        .map_err(|e| format!("创建安装包临时文件失败: {e}"))?;
                    let mut hasher = win_net::Sha256::new()?;
                    let started = Instant::now();
                    let mut last_emit = Instant::now() - Duration::from_secs(1);

                    let download_res = win_net::http_get_stream(
                        &release.asset_url,
                        false,
                        60_000,
                        MAX_INSTALLER_BYTES,
                        Some(&cancel),
                        |chunk, downloaded, content_len| {
                            file.write_all(chunk)
                                .map_err(|e| format!("写入安装包数据失败: {e}"))?;
                            hasher.update(chunk)?;
                            let elapsed = started.elapsed().as_secs_f64().max(0.05);
                            let speed = (downloaded as f64 / elapsed) as u64;
                            let total = content_len.unwrap_or(release.asset_size);
                            if last_emit.elapsed() >= Duration::from_millis(120)
                                || (total > 0 && downloaded >= total)
                            {
                                last_emit = Instant::now();
                                if let Ok(mut guard) = state.lock() {
                                    guard.downloaded = downloaded;
                                    guard.total = total;
                                    guard.speed_bps = speed;
                                    let _ = tx.send(guard.clone());
                                }
                            }
                            Ok(())
                        },
                    );

                    drop(file);
                    if let Err(err) = download_res {
                        let _ = fs::remove_file(&part_path);
                        return Err(err);
                    }

                    let actual_sha = hasher.finish()?;
                    let verified = if let Some(expected) = &expected_sha {
                        if actual_sha != *expected {
                            let _ = fs::remove_file(&part_path);
                            return Err("安装包 SHA-256 校验失败，已自动清理损坏文件".to_owned());
                        }
                        true
                    } else {
                        false
                    };

                    if final_path.exists() {
                        let _ = fs::remove_file(&final_path);
                    }
                    fs::rename(&part_path, &final_path)
                        .map_err(|e| format!("保存安装包文件失败: {e}"))?;
                    Ok((final_path, actual_sha, verified))
                })();

                if let Ok(mut guard) = state.lock() {
                    match outcome {
                        Ok((path, hash, verified)) => {
                            let final_len =
                                fs::metadata(&path).map_or(guard.downloaded, |m| m.len());
                            guard.status = UpdateStatus::Downloaded;
                            guard.downloaded = final_len;
                            guard.total = final_len;
                            guard.speed_bps = 0;
                            guard.file_path = Some(path);
                            guard.sha256 = Some(hash);
                            guard.verified = verified;
                            guard.error = None;
                        }
                        Err(err) => {
                            let cancelled = cancel.load(Ordering::Relaxed);
                            guard.status = if cancelled {
                                UpdateStatus::Available
                            } else {
                                UpdateStatus::Error
                            };
                            guard.speed_bps = 0;
                            guard.error = (!cancelled).then_some(err);
                        }
                    }
                    let _ = tx.send(guard.clone());
                }
                busy.store(false, Ordering::SeqCst);
            });
        if let Err(err) = worker {
            self.busy.store(false, Ordering::SeqCst);
            return Err(format!("启动下载线程失败: {err}"));
        }
        Ok(())
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    fn validated_downloaded_path(&self) -> Result<PathBuf, String> {
        let guard = self.state.lock().map_err(|_| "更新状态锁异常".to_owned())?;
        if guard.status != UpdateStatus::Downloaded {
            return Err("安装包尚未下载完成".to_owned());
        }
        let path = guard
            .file_path
            .as_ref()
            .ok_or_else(|| "缺少安装包路径".to_owned())?;
        let valid = path.parent() == Some(self.updates_dir.as_path())
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(safe_installer_name)
            && path.is_file();
        if !valid {
            return Err("安装包路径校验失败，请重新下载".to_owned());
        }
        Ok(path.clone())
    }

    pub fn install(&self) -> Result<(), String> {
        let path = self.validated_downloaded_path()?;
        win_net::shell_open(&path.to_string_lossy(), None, Some(&self.updates_dir))
            .map_err(|e| format!("启动安装程序失败 ({e})"))
    }

    pub fn open_folder(&self) -> Result<(), String> {
        let path = self.validated_downloaded_path()?;
        let params = format!("/select,\"{}\"", path.display());
        win_net::shell_open("explorer.exe", Some(&params), None)
            .map_err(|e| format!("打开下载目录失败 ({e})"))
    }

    pub fn open_release_page(&self) -> Result<(), String> {
        let url = self
            .state
            .lock()
            .ok()
            .and_then(|g| g.release.as_ref().map(|r| r.html_url.clone()))
            .filter(|u| u.starts_with(REPO_URL_PREFIX))
            .unwrap_or_else(|| RELEASES_PAGE_URL.to_owned());
        if !url.starts_with(REPO_URL_PREFIX) {
            return Err("无效的发布页地址".to_owned());
        }
        win_net::shell_open(&url, None, None).map_err(|e| format!("打开 GitHub 发布页失败 ({e})"))
    }
}

#[cfg(windows)]
mod win_net {
    use super::{
        LATEST_API_URL, MAX_METADATA_BYTES, MAX_REDIRECTS, RELEASES_PAGE_URL, ReleaseInfo,
        parse_https_url, parse_release, release_from_redirect,
    };
    use serde_json::Value;
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::Read;
    use std::path::Path;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};

    type Hinternet = *mut c_void;
    type BcryptAlgHandle = *mut c_void;
    type BcryptHashHandle = *mut c_void;

    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_OPTION_DISABLE_FEATURE: u32 = 63;
    const WINHTTP_DISABLE_REDIRECTS: u32 = 0x0000_0002;
    const WINHTTP_OPTION_SECURE_PROTOCOLS: u32 = 84;
    const WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2: u32 = 0x0000_0800;
    const WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3: u32 = 0x0000_2000;
    const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_LOCATION: u32 = 33;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
    const SW_SHOWNORMAL: i32 = 1;

    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpOpen(
            psz_agent: *const u16,
            dw_access_type: u32,
            psz_proxy: *const u16,
            psz_proxy_bypass: *const u16,
            dw_flags: u32,
        ) -> Hinternet;
        fn WinHttpCloseHandle(h_internet: Hinternet) -> i32;
        fn WinHttpSetOption(
            h_internet: Hinternet,
            dw_option: u32,
            lp_buffer: *const c_void,
            dw_buffer_length: u32,
        ) -> i32;
        fn WinHttpSetTimeouts(
            h_internet: Hinternet,
            n_resolve_timeout: i32,
            n_connect_timeout: i32,
            n_send_timeout: i32,
            n_receive_timeout: i32,
        ) -> i32;
        fn WinHttpConnect(
            h_session: Hinternet,
            pswz_server_name: *const u16,
            n_server_port: u16,
            dw_reserved: u32,
        ) -> Hinternet;
        fn WinHttpOpenRequest(
            h_connect: Hinternet,
            pwsz_verb: *const u16,
            pwsz_object_name: *const u16,
            pwsz_version: *const u16,
            pwsz_referrer: *const u16,
            ppwsz_accept_types: *const *const u16,
            dw_flags: u32,
        ) -> Hinternet;
        fn WinHttpSendRequest(
            h_request: Hinternet,
            lpsz_headers: *const u16,
            dw_headers_length: u32,
            lp_optional: *const c_void,
            dw_optional_length: u32,
            dw_total_length: u32,
            dw_context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(h_request: Hinternet, lp_reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            h_request: Hinternet,
            dw_info_level: u32,
            pwsz_name: *const u16,
            lp_buffer: *mut c_void,
            lpdw_buffer_length: *mut u32,
            lpdw_index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            h_request: Hinternet,
            lp_buffer: *mut c_void,
            dw_number_of_bytes_to_read: u32,
            lpdw_number_of_bytes_read: *mut u32,
        ) -> i32;
    }

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptOpenAlgorithmProvider(
            ph_algorithm: *mut BcryptAlgHandle,
            psz_alg_id: *const u16,
            psz_implementation: *const u16,
            dw_flags: u32,
        ) -> i32;
        fn BCryptCloseAlgorithmProvider(h_algorithm: BcryptAlgHandle, dw_flags: u32) -> i32;
        fn BCryptCreateHash(
            h_algorithm: BcryptAlgHandle,
            ph_hash: *mut BcryptHashHandle,
            pb_hash_object: *mut u8,
            cb_hash_object: u32,
            pb_secret: *const u8,
            cb_secret: u32,
            dw_flags: u32,
        ) -> i32;
        fn BCryptHashData(
            h_hash: BcryptHashHandle,
            pb_input: *const u8,
            cb_input: u32,
            dw_flags: u32,
        ) -> i32;
        fn BCryptFinishHash(
            h_hash: BcryptHashHandle,
            pb_output: *mut u8,
            cb_output: u32,
            dw_flags: u32,
        ) -> i32;
        fn BCryptDestroyHash(h_hash: BcryptHashHandle) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct WinHttpHandle(Hinternet);
    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    fn winhttp_error(action: &str) -> String {
        let err = std::io::Error::last_os_error();
        let code = err.raw_os_error().unwrap_or_default();
        let hint = match code {
            12002 => "请求超时",
            12007 => "无法解析 GitHub 域名，请检查网络或代理设置",
            12029 => "无法连接到 GitHub 服务器，请检查网络或代理设置",
            12030 => "与服务器连接中断",
            12175 => "TLS 安全连接失败",
            _ => "",
        };
        if hint.is_empty() {
            format!("{action}失败 ({err})")
        } else {
            format!("{action}失败 · {hint} ({code})")
        }
    }

    fn open_session(receive_timeout_ms: i32) -> Result<WinHttpHandle, String> {
        let agent = wide(&format!("Orbit/{}", env!("CARGO_PKG_VERSION")));
        let mut handle = unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                ptr::null(),
                ptr::null(),
                0,
            )
        };
        if handle.is_null() {
            handle = unsafe {
                WinHttpOpen(
                    agent.as_ptr(),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    ptr::null(),
                    ptr::null(),
                    0,
                )
            };
        }
        if handle.is_null() {
            return Err(winhttp_error("初始化网络会话"));
        }
        let session = WinHttpHandle(handle);
        unsafe {
            let protocols =
                WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
            let _ = WinHttpSetOption(
                session.0,
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                (&raw const protocols).cast(),
                size_of::<u32>() as u32,
            );
            let _ = WinHttpSetTimeouts(session.0, 10_000, 15_000, 15_000, receive_timeout_ms);
        }
        Ok(session)
    }

    fn query_header_string(request: Hinternet, level: u32) -> Option<String> {
        let mut len: u32 = 0;
        unsafe {
            WinHttpQueryHeaders(
                request,
                level,
                ptr::null(),
                ptr::null_mut(),
                &raw mut len,
                ptr::null_mut(),
            );
        }
        if len == 0 || len > 16_384 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize / 2) + 1];
        let mut buf_bytes = (buf.len() * size_of::<u16>()) as u32;
        let ok = unsafe {
            WinHttpQueryHeaders(
                request,
                level,
                ptr::null(),
                buf.as_mut_ptr().cast(),
                &raw mut buf_bytes,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        let units = (buf_bytes as usize / 2).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..units]).trim().to_owned())
    }

    fn query_status_code(request: Hinternet) -> Result<u32, String> {
        let mut status: u32 = 0;
        let mut size = size_of::<u32>() as u32;
        let ok = unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                ptr::null(),
                (&raw mut status).cast(),
                &raw mut size,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(winhttp_error("读取响应状态码"));
        }
        Ok(status)
    }

    fn query_content_length(request: Hinternet) -> Option<u64> {
        query_header_string(request, WINHTTP_QUERY_CONTENT_LENGTH)?
            .parse()
            .ok()
    }

    struct Response {
        request: WinHttpHandle,
        _connection: WinHttpHandle,
        status: u32,
        redirect: Option<String>,
    }

    fn send_get(session: &WinHttpHandle, url: &str, github_api: bool) -> Result<Response, String> {
        let (host, port, path) = parse_https_url(url)?;
        let get = wide("GET");
        let api_headers =
            wide("Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n");
        let host_w = wide(&host);
        let path_w = wide(&path);

        let conn_raw = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) };
        if conn_raw.is_null() {
            return Err(winhttp_error("连接服务器"));
        }
        let connection = WinHttpHandle(conn_raw);

        let req_raw = unsafe {
            WinHttpOpenRequest(
                connection.0,
                get.as_ptr(),
                path_w.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        if req_raw.is_null() {
            return Err(winhttp_error("创建请求"));
        }
        let req = WinHttpHandle(req_raw);

        let disable_redirects = WINHTTP_DISABLE_REDIRECTS;
        let configured = unsafe {
            WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&raw const disable_redirects).cast(),
                size_of::<u32>() as u32,
            )
        };
        if configured == 0 {
            return Err(winhttp_error("禁用自动重定向"));
        }

        let send_api_headers = github_api && host.eq_ignore_ascii_case("api.github.com");
        let (hdr_ptr, hdr_len) = if send_api_headers {
            (api_headers.as_ptr(), (api_headers.len() - 1) as u32)
        } else {
            (ptr::null(), 0)
        };
        if unsafe { WinHttpSendRequest(req.0, hdr_ptr, hdr_len, ptr::null(), 0, 0, 0) } == 0 {
            return Err(winhttp_error("发送请求"));
        }
        if unsafe { WinHttpReceiveResponse(req.0, ptr::null_mut()) } == 0 {
            return Err(winhttp_error("等待服务器响应"));
        }

        let status = query_status_code(req.0)?;
        let redirect = if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = query_header_string(req.0, WINHTTP_QUERY_LOCATION)
                .ok_or_else(|| "重定向缺少目标地址".to_owned())?;
            Some(if location.starts_with('/') {
                format!("https://{host}{location}")
            } else {
                location
            })
        } else {
            None
        };
        Ok(Response {
            request: req,
            _connection: connection,
            status,
            redirect,
        })
    }

    pub fn http_get_stream<F>(
        initial_url: &str,
        github_api: bool,
        receive_timeout_ms: i32,
        max_bytes: u64,
        cancel: Option<&AtomicBool>,
        mut on_chunk: F,
    ) -> Result<u64, String>
    where
        F: FnMut(&[u8], u64, Option<u64>) -> Result<(), String>,
    {
        let session = open_session(receive_timeout_ms)?;
        let mut current_url = initial_url.to_owned();

        for _hop in 0..=MAX_REDIRECTS {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err("下载已取消".to_owned());
            }
            let response = send_get(&session, &current_url, github_api)?;
            if let Some(location) = response.redirect {
                current_url = location;
                continue;
            }
            let status = response.status;
            let req = &response.request;
            if status == 404 {
                return Err(if github_api {
                    "GitHub 仓库暂无已发布的正式版本".to_owned()
                } else {
                    "安装包资源不存在 (HTTP 404)".to_owned()
                });
            }
            if status == 403 || status == 429 {
                return Err(format!(
                    "GitHub API 请求频率受限，请稍后再试 (HTTP {status})"
                ));
            }
            if status != 200 {
                return Err(format!("服务器返回异常状态码 HTTP {status}"));
            }

            let content_length = query_content_length(req.0);
            if let Some(total) = content_length
                && total > max_bytes
            {
                return Err("下载文件体积超出安全上限".to_owned());
            }
            let mut buf = vec![0u8; 64 * 1024];
            let mut downloaded = 0u64;
            loop {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err("下载已取消".to_owned());
                }
                let mut read: u32 = 0;
                let ok = unsafe {
                    WinHttpReadData(
                        req.0,
                        buf.as_mut_ptr().cast(),
                        buf.len() as u32,
                        &raw mut read,
                    )
                };
                if ok == 0 {
                    return Err(winhttp_error("读取响应数据"));
                }
                if read == 0 {
                    break;
                }
                downloaded = downloaded.saturating_add(u64::from(read));
                if downloaded > max_bytes {
                    return Err("下载文件体积超出安全上限".to_owned());
                }
                on_chunk(&buf[..read as usize], downloaded, content_length)?;
            }
            return Ok(downloaded);
        }
        Err("重定向次数过多".to_owned())
    }

    pub fn http_get_bytes(url: &str, github_api: bool) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        http_get_stream(
            url,
            github_api,
            20_000,
            MAX_METADATA_BYTES,
            None,
            |chunk, _, _| {
                out.extend_from_slice(chunk);
                Ok(())
            },
        )?;
        Ok(out)
    }

    fn latest_from_page() -> Result<ReleaseInfo, String> {
        let session = open_session(15_000)?;
        let response = send_get(&session, &format!("{RELEASES_PAGE_URL}/latest"), false)?;
        let location = response
            .redirect
            .ok_or_else(|| "发布页缺少正式版本链接".to_owned())?;
        release_from_redirect(&location)
    }

    pub fn latest_release() -> Result<ReleaseInfo, String> {
        let body = match http_get_bytes(LATEST_API_URL, true) {
            Ok(body) => body,
            Err(api_error) => {
                return latest_from_page().map_err(|page_error| {
                    format!("{api_error} · 备用发布页检查失败: {page_error}")
                });
            }
        };
        let json: Value = serde_json::from_slice(&body)
            .map_err(|e| format!("解析 GitHub Release 信息失败: {e}"))?;
        parse_release(&json)
    }

    pub struct Sha256 {
        alg: BcryptAlgHandle,
        hash: BcryptHashHandle,
    }

    impl Sha256 {
        pub fn new() -> Result<Self, String> {
            let alg_name = wide("SHA256");
            let mut alg: BcryptAlgHandle = ptr::null_mut();
            let status = unsafe {
                BCryptOpenAlgorithmProvider(&raw mut alg, alg_name.as_ptr(), ptr::null(), 0)
            };
            if status < 0 || alg.is_null() {
                return Err("初始化 SHA-256 失败".to_owned());
            }
            let mut hash: BcryptHashHandle = ptr::null_mut();
            let status = unsafe {
                BCryptCreateHash(alg, &raw mut hash, ptr::null_mut(), 0, ptr::null(), 0, 0)
            };
            if status < 0 || hash.is_null() {
                unsafe { BCryptCloseAlgorithmProvider(alg, 0) };
                return Err("创建 SHA-256 哈希句柄失败".to_owned());
            }
            Ok(Self { alg, hash })
        }

        pub fn update(&mut self, data: &[u8]) -> Result<(), String> {
            if data.is_empty() {
                return Ok(());
            }
            let status = unsafe { BCryptHashData(self.hash, data.as_ptr(), data.len() as u32, 0) };
            if status < 0 {
                return Err("计算 SHA-256 失败".to_owned());
            }
            Ok(())
        }

        pub fn finish(self) -> Result<String, String> {
            let mut digest = [0u8; 32];
            let status =
                unsafe { BCryptFinishHash(self.hash, digest.as_mut_ptr(), digest.len() as u32, 0) };
            if status < 0 {
                return Err("完成 SHA-256 计算失败".to_owned());
            }
            let mut hex = String::with_capacity(64);
            for b in digest {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02x}");
            }
            Ok(hex)
        }
    }

    impl Drop for Sha256 {
        fn drop(&mut self) {
            unsafe {
                if !self.hash.is_null() {
                    BCryptDestroyHash(self.hash);
                }
                if !self.alg.is_null() {
                    BCryptCloseAlgorithmProvider(self.alg, 0);
                }
            }
        }
    }

    pub fn sha256_file(path: &Path) -> Result<String, String> {
        let mut file = File::open(path).map_err(|e| format!("读取安装包失败: {e}"))?;
        let mut hasher = Sha256::new()?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("读取安装包数据失败: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n])?;
        }
        hasher.finish()
    }

    pub fn shell_open(
        target: &str,
        params: Option<&str>,
        cwd: Option<&Path>,
    ) -> Result<(), String> {
        let op = wide("open");
        let file = wide(target);
        let params_w = params.map(wide);
        let cwd_w = cwd.map(|p| wide(&p.to_string_lossy()));
        let rc = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                params_w.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
                cwd_w.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
                SW_SHOWNORMAL,
            )
        };
        if rc > 32 {
            Ok(())
        } else {
            Err(format!("错误码 {rc}"))
        }
    }
}

#[cfg(not(windows))]
mod win_net {
    use super::ReleaseInfo;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    pub fn latest_release() -> Result<ReleaseInfo, String> {
        Err("仅支持在 Windows 上检查更新".to_owned())
    }

    pub fn http_get_bytes(_url: &str, _github_api: bool) -> Result<Vec<u8>, String> {
        Err("仅支持在 Windows 上下载更新".to_owned())
    }

    pub fn http_get_stream<F>(
        _initial_url: &str,
        _github_api: bool,
        _receive_timeout_ms: i32,
        _max_bytes: u64,
        _cancel: Option<&AtomicBool>,
        _on_chunk: F,
    ) -> Result<u64, String>
    where
        F: FnMut(&[u8], u64, Option<u64>) -> Result<(), String>,
    {
        Err("仅支持在 Windows 上下载更新".to_owned())
    }

    pub struct Sha256;
    impl Sha256 {
        pub fn new() -> Result<Self, String> {
            Err("仅支持在 Windows 上计算校验和".to_owned())
        }
        pub fn update(&mut self, _data: &[u8]) -> Result<(), String> {
            Ok(())
        }
        pub fn finish(self) -> Result<String, String> {
            Ok(String::new())
        }
    }

    pub fn sha256_file(_path: &Path) -> Result<String, String> {
        Err("仅支持在 Windows 上校验安装包".to_owned())
    }

    pub fn shell_open(
        _target: &str,
        _params: Option<&str>,
        _cwd: Option<&Path>,
    ) -> Result<(), String> {
        Err("仅支持在 Windows 上启动安装程序".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_prerelease() {
        assert!(is_newer("v0.2.1", "0.2.0"));
        assert!(is_newer("0.3.0", "0.2.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(is_newer("0.2.0", "0.2.0-rc.1"));
        assert!(!is_newer("v0.2.0", "0.2.0"));
        assert!(!is_newer("0.1.9", "0.2.0"));
        assert!(!is_newer("0.2.0-rc.1", "0.2.0"));
        assert!(!is_newer("invalid", "0.2.0"));
    }

    #[test]
    fn https_url_validation_restricts_to_github_hosts() {
        let (host, port, path) =
            parse_https_url("https://api.github.com/repos/Sa11os/Orbit/releases/latest").unwrap();
        assert_eq!(host, "api.github.com");
        assert_eq!(port, 443);
        assert_eq!(path, "/repos/Sa11os/Orbit/releases/latest");

        let (host2, _, path2) = parse_https_url(
            "https://release-assets.githubusercontent.com/github-production-release-asset/123?sig=abc",
        )
        .unwrap();
        assert_eq!(host2, "release-assets.githubusercontent.com");
        assert!(path2.starts_with("/github-production-release-asset/123?sig=abc"));

        assert!(parse_https_url("http://github.com/Sa11os/Orbit").is_err());
        assert!(parse_https_url("https://evil.example.com/a.exe").is_err());
        assert!(parse_https_url("https://github.com.evil.com/a.exe").is_err());
        assert!(parse_https_url("https://user@github.com/Sa11os/Orbit").is_err());
    }

    #[test]
    fn parse_release_selects_orbit_x64_setup_and_checksums() {
        let sample = serde_json::json!({
            "tag_name": "v0.3.0",
            "name": "Orbit v0.3.0",
            "body": "### 新增\n- GitHub 检查更新与安装",
            "published_at": "2027-01-01T15:00:00Z",
            "html_url": "https://github.com/Sa11os/Orbit/releases/tag/v0.3.0",
            "assets": [
                {
                    "name": "Orbit-0.3.0-win-x64.zip",
                    "browser_download_url": "https://github.com/Sa11os/Orbit/releases/download/v0.3.0/Orbit-0.3.0-win-x64.zip",
                    "size": 4800000
                },
                {
                    "name": "Orbit-Setup-0.3.0-x64.exe",
                    "browser_download_url": "https://github.com/Sa11os/Orbit/releases/download/v0.3.0/Orbit-Setup-0.3.0-x64.exe",
                    "size": 5200000
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/Sa11os/Orbit/releases/download/v0.3.0/SHA256SUMS.txt",
                    "size": 184
                }
            ]
        });
        let info = parse_release(&sample).unwrap();
        assert_eq!(info.version, "0.3.0");
        assert_eq!(info.asset_name, "Orbit-Setup-0.3.0-x64.exe");
        assert_eq!(info.asset_size, 5_200_000);
        assert!(info.checksums_url.is_some());

        for bad in [
            serde_json::json!({"tag_name": "v0.3.0", "draft": true}),
            serde_json::json!({"tag_name": "v0.3.0", "prerelease": true}),
            serde_json::json!({"tag_name": "v0.3.0-beta.1"}),
        ] {
            assert!(parse_release(&bad).is_err());
        }
    }

    #[test]
    fn fallback_accepts_only_official_stable_release_redirects() {
        let release =
            release_from_redirect("https://github.com/Sa11os/Orbit/releases/tag/v0.3.0").unwrap();
        assert_eq!(release.version, "0.3.0");
        assert_eq!(
            release.asset_url,
            "https://github.com/Sa11os/Orbit/releases/download/v0.3.0/Orbit-Setup-0.3.0-x64.exe"
        );
        assert_eq!(
            release.checksums_url.as_deref(),
            Some("https://github.com/Sa11os/Orbit/releases/download/v0.3.0/SHA256SUMS.txt")
        );

        for bad in [
            "https://github.com/other/Orbit/releases/tag/v0.3.0",
            "https://github.com/login",
            "https://github.com/Sa11os/Orbit/releases/tag/v0.3.0-rc.1",
        ] {
            assert!(release_from_redirect(bad).is_err());
        }
    }

    #[test]
    fn automatic_schedule_runs_daily_and_retries_after_failure() {
        let mut schedule = UpdateSchedule::default();
        let now = Instant::now();
        schedule.set_enabled(true, now, false);
        assert!(schedule.take_due(now));
        assert!(!schedule.take_due(now));

        let mut state = UpdateState {
            status: UpdateStatus::Error,
            checked_at: Some(1),
            error: Some("offline".into()),
            ..Default::default()
        };
        assert!(!schedule.observe(&state, now));
        assert!(!schedule.take_due(now + Duration::from_secs(3599)));
        let retry = now + Duration::from_secs(3600);
        assert!(schedule.take_due(retry));

        state.status = UpdateStatus::Available;
        state.checked_at = Some(2);
        state.error = None;
        state.release = Some(
            release_from_redirect("https://github.com/Sa11os/Orbit/releases/tag/v9.9.9").unwrap(),
        );
        assert!(schedule.observe(&state, retry));
        // Same release announced only once.
        state.checked_at = Some(3);
        assert!(!schedule.observe(&state, retry));
    }

    #[cfg(windows)]
    #[test]
    fn sha256sums_and_bcrypt_hash_match_standard_vectors() {
        let empty = win_net::Sha256::new().unwrap().finish().unwrap();
        assert_eq!(
            empty,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut h = win_net::Sha256::new().unwrap();
        h.update(b"abc").unwrap();
        assert_eq!(
            h.finish().unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let sums = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  Orbit-Setup-0.3.0-x64.exe\n\
                    e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 *Orbit-0.3.0-win-x64.zip\n";
        assert_eq!(
            parse_sha256sums(sums, "Orbit-Setup-0.3.0-x64.exe").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert!(parse_sha256sums(sums, "other.exe").is_none());
    }
}
