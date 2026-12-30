//! Автоматическое обновление приложения через GitHub Releases.
//!
//! Проверка и загрузка выполняются через системный WinHTTP (без сторонних
//! HTTP-библиотек). Установщик — Inno Setup (`ScanToPdf-Setup-<версия>.exe`),
//! который ставится в пользовательскую папку и поддерживает тихую установку.

use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

pub const REPO_OWNER: &str = "lexxkrt";
pub const REPO_NAME: &str = "ScanToPdf";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Адрес API последнего релиза. Переменная окружения `SCANTOPDF_UPDATE_API`
/// позволяет подменить адрес (используется для отладки и тестов).
pub fn releases_api_url() -> String {
    std::env::var("SCANTOPDF_UPDATE_API")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            format!("https://api.github.com/repos/{REPO_OWNER}/{REPO_NAME}/releases/latest")
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Версия без ведущей «v» (например, «1.2.0»).
    pub version: String,
    pub tag: String,
    pub notes: String,
    pub page_url: String,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    /// Контрольная сумма вида «sha256:...», если её вернул GitHub.
    pub asset_digest: Option<String>,
}

impl UpdateInfo {
    pub fn human_size(&self) -> String {
        crate::util::format_bytes(self.asset_size)
    }
}

/// Убирает ведущую «v»/«V» и пробелы из тега версии.
pub fn normalize_version(tag: &str) -> String {
    tag.trim()
        .trim_start_matches(['v', 'V'])
        .trim()
        .to_string()
}

fn version_parts(version: &str) -> Vec<u64> {
    normalize_version(version)
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u64>().ok())
        .take(4)
        .collect()
}

/// `true`, если версия `latest` новее `current` (сравнение по числовым компонентам).
pub fn version_is_newer(latest: &str, current: &str) -> bool {
    let a = version_parts(latest);
    let b = version_parts(current);
    let len = a.len().max(b.len());
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

/// Разбирает JSON ответа GitHub «releases/latest».
/// Возвращает `Ok(None)`, если установлена последняя версия или релизов ещё нет.
pub fn parse_release(json: &str) -> Result<Option<UpdateInfo>, String> {
    parse_release_for_arch(json, CURRENT_VERSION, cfg!(target_pointer_width = "32"))
}

#[cfg(test)]
fn parse_release_for(json: &str, current: &str) -> Result<Option<UpdateInfo>, String> {
    parse_release_for_arch(json, current, cfg!(target_pointer_width = "32"))
}

/// Имя файла принадлежит 32-битной (win32/x86) сборке.
fn is_x86_asset_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("win32")
        || lower.contains("x86")
        || lower.contains("i686")
        || lower.contains("x32")
}

fn parse_release_for_arch(
    json: &str,
    current: &str,
    want_32: bool,
) -> Result<Option<UpdateInfo>, String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("некорректный ответ сервера: {e}"))?;
    let tag = v
        .get("tag_name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if tag.is_empty() {
        return Err("в ответе сервера нет номера версии (tag_name)".into());
    }
    let version = normalize_version(&tag);
    if !version_is_newer(&version, current) {
        return Ok(None);
    }
    let page_url = v
        .get("html_url")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let notes = v
        .get("body")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let assets = v
        .get("assets")
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();
    // Выбираем установщик под разрядность текущего процесса: для 32-битной сборки —
    // файл с пометкой win32/x86/i686, для 64-битной — без неё. Сначала ищем (*Setup*.exe),
    // затем любой .exe подходящей разрядности, и только в крайнем случае — любой .exe.
    let find_asset = |need_setup: bool, need_arch: bool| -> Option<&serde_json::Value> {
        assets.iter().find(|a| {
            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let lower = name.to_ascii_lowercase();
            lower.ends_with(".exe")
                && (!need_setup || lower.contains("setup"))
                && (!need_arch || is_x86_asset_name(name) == want_32)
        })
    };
    let Some(asset) = find_asset(true, true)
        .or_else(|| find_asset(false, true))
        .or_else(|| find_asset(true, false))
        .or_else(|| find_asset(false, false))
    else {
        return Err("в релизе нет установочного файла (.exe)".into());
    };
    let asset_name = asset
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let asset_url = asset
        .get("browser_download_url")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if asset_url.is_empty() {
        return Err("у установочного файла нет ссылки на скачивание".into());
    }
    let asset_size = asset.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
    let asset_digest = asset
        .get("digest")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    Ok(Some(UpdateInfo {
        version,
        tag,
        notes,
        page_url,
        asset_name,
        asset_url,
        asset_size,
        asset_digest,
    }))
}

fn user_agent() -> String {
    format!("ScanToPdf/{CURRENT_VERSION} (+https://github.com/{REPO_OWNER}/{REPO_NAME})")
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Проверяет наличие новой версии. Блокирующая функция — вызывать в фоновом потоке.
pub fn check_for_update() -> Result<Option<UpdateInfo>, String> {
    let url = releases_api_url();
    let resp = http::get(&url, &user_agent(), |_, _| {})?;
    if resp.status == 404 {
        // Релизов ещё нет (или репозиторий пуст) — обновлений нет.
        return Ok(None);
    }
    if resp.status != 200 {
        return Err(format!("сервер вернул код {}", resp.status));
    }
    let text = String::from_utf8(resp.body).map_err(|_| "ответ сервера не в UTF-8".to_string())?;
    parse_release(&text)
}

/// Скачивает установщик обновления, проверяя размер и SHA-256 (если указан).
pub fn download_update<F: FnMut(u64, u64)>(
    info: &UpdateInfo,
    dest: &Path,
    on_progress: F,
) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("не удалось создать папку загрузки: {e}"))?;
    }
    let tmp = dest.with_extension("part");
    let _ = fs::remove_file(&tmp);
    let resp = http::get(&info.asset_url, &user_agent(), on_progress)?;
    if resp.status != 200 {
        return Err(format!("не удалось скачать обновление (код {})", resp.status));
    }
    if info.asset_size > 0 && resp.body.len() as u64 != info.asset_size {
        return Err(format!(
            "размер загруженного файла не совпадает: получено {} из {} байт",
            resp.body.len(),
            info.asset_size
        ));
    }
    if let Some(expected) = info
        .asset_digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
    {
        let mut hasher = Sha256::new();
        hasher.update(&resp.body);
        let actual = hex(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err("контрольная сумма загруженного обновления не совпадает".into());
        }
    }
    fs::write(&tmp, &resp.body).map_err(|e| format!("не удалось сохранить обновление: {e}"))?;
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&tmp, dest).map_err(|e| format!("не удалось сохранить обновление: {e}"))?;
    Ok(())
}

/// Запускает установщик обновления после выхода текущего процесса.
///
/// Создаёт временный PowerShell-скрипт, который ждёт завершения процесса `pid`
/// (чтобы установщик мог заменить exe) и запускает установщик в тихом режиме
/// с параметром `/RELAUNCH=1` — после установки приложение запустится заново.
pub fn spawn_installer_after_exit(installer: &Path, pid: u32) -> Result<(), String> {
    let script_path = std::env::temp_dir().join(format!("scantopdf_apply_update_{pid}.ps1"));
    let installer_escaped = installer.display().to_string().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference = 'SilentlyContinue'\r\n\
         try {{ Wait-Process -Id {pid} -Timeout 45 }} catch {{}}\r\n\
         Start-Sleep -Milliseconds 300\r\n\
         Start-Process -FilePath '{installer_escaped}' -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/CLOSEAPPLICATIONS','/RELAUNCH=1' -Wait\r\n"
    );
    fs::write(&script_path, script).map_err(|e| format!("не удалось подготовить запуск установщика: {e}"))?;

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-File",
            ])
            .arg(&script_path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("не удалось запустить помощник обновления: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = script_path;
        Err("автоматическая установка обновлений поддерживается только в Windows".into())
    }
}

// ---------------------------------------------------------------------------
// Минимальный HTTP-клиент на WinHTTP
// ---------------------------------------------------------------------------

struct HttpResponse {
    status: u32,
    body: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedUrl {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

fn split_url(url: &str) -> Result<ParsedUrl, String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("некорректный адрес: {url}"))?;
    let secure = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        _ => return Err(format!("неподдерживаемая схема адреса: {scheme}")),
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (
            h.to_string(),
            p.parse::<u16>()
                .map_err(|_| format!("некорректный порт в адресе: {url}"))?,
        ),
        _ => (hostport.to_string(), if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(format!("не указан хост в адресе: {url}"));
    }
    Ok(ParsedUrl {
        secure,
        host,
        port,
        path: path.to_string(),
    })
}

#[cfg(windows)]
mod http {
    use super::{HttpResponse, split_url};
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn query_status(request: *mut core::ffi::c_void) -> Option<u32> {
        let mut status: u32 = 0;
        let mut len = std::mem::size_of::<u32>() as u32;
        let mut index = 0u32;
        unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut _ as *mut _),
                &mut len,
                &mut index,
            )
            .ok()?;
        }
        Some(status)
    }

    unsafe fn query_content_length(request: *mut core::ffi::c_void) -> Option<u64> {
        let mut length: u64 = 0;
        let mut size = std::mem::size_of::<u64>() as u32;
        let mut index = 0u32;
        unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
                PCWSTR::null(),
                Some(&mut length as *mut _ as *mut _),
                &mut size,
                &mut index,
            )
            .ok()?;
        }
        Some(length)
    }

    /// HTTP(S) GET через WinHTTP. `on_progress(получено, всего)` вызывается по мере чтения.
    pub fn get<F: FnMut(u64, u64)>(
        url: &str,
        user_agent: &str,
        mut on_progress: F,
    ) -> Result<HttpResponse, String> {
        let parsed = split_url(url)?;
        unsafe {
            let agent_w = wide(user_agent);
            let session = WinHttpOpen(
                PCWSTR(agent_w.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            if session.is_null() {
                return Err("не удалось инициализировать WinHTTP".into());
            }
            let result = (|| -> Result<HttpResponse, String> {
                let _ = WinHttpSetTimeouts(session, 15000, 15000, 20000, 30000);
                let host_w = wide(&parsed.host);
                let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), parsed.port, 0);
                if connect.is_null() {
                    return Err(format!("не удалось подключиться к {}", parsed.host));
                }
                let result = (|| -> Result<HttpResponse, String> {
                    let verb_w = wide("GET");
                    let path_w = wide(&parsed.path);
                    let mut flags = WINHTTP_OPEN_REQUEST_FLAGS(0);
                    if parsed.secure {
                        flags |= WINHTTP_FLAG_SECURE;
                    }
                    let request = WinHttpOpenRequest(
                        connect,
                        PCWSTR(verb_w.as_ptr()),
                        PCWSTR(path_w.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        std::ptr::null(),
                        flags,
                    );
                    if request.is_null() {
                        return Err("не удалось создать HTTP-запрос".into());
                    }
                    let result = (|| -> Result<HttpResponse, String> {
                        let headers: Vec<u16> =
                            "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n"
                                .encode_utf16()
                                .collect();
                        WinHttpSendRequest(request, Some(&headers), None, 0, 0, 0)
                            .map_err(|e| format!("ошибка отправки запроса: {e}"))?;
                        WinHttpReceiveResponse(request, std::ptr::null_mut())
                            .map_err(|e| format!("нет ответа сервера: {e}"))?;
                        let status = query_status(request).unwrap_or(0);
                        let total = query_content_length(request).unwrap_or(0);
                        let mut body = Vec::new();
                        let mut buf = vec![0u8; 64 * 1024];
                        loop {
                            let mut available = 0u32;
                            if WinHttpQueryDataAvailable(request, &mut available).is_err() {
                                return Err("ошибка чтения ответа сервера".into());
                            }
                            if available == 0 {
                                break;
                            }
                            let to_read = available.min(buf.len() as u32);
                            let mut read = 0u32;
                            if WinHttpReadData(
                                request,
                                buf.as_mut_ptr() as *mut _,
                                to_read,
                                &mut read,
                            )
                            .is_err()
                            {
                                return Err("ошибка чтения данных ответа".into());
                            }
                            if read == 0 {
                                break;
                            }
                            body.extend_from_slice(&buf[..read as usize]);
                            on_progress(body.len() as u64, total);
                        }
                        Ok(HttpResponse { status, body })
                    })();
                    let _ = WinHttpCloseHandle(request);
                    result
                })();
                let _ = WinHttpCloseHandle(connect);
                result
            })();
            let _ = WinHttpCloseHandle(session);
            result
        }
    }
}

#[cfg(not(windows))]
mod http {
    use super::HttpResponse;

    pub fn get<F: FnMut(u64, u64)>(
        _url: &str,
        _user_agent: &str,
        _on_progress: F,
    ) -> Result<HttpResponse, String> {
        Err("проверка обновлений поддерживается только в Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison() {
        assert!(version_is_newer("1.0.1", "1.0.0"));
        assert!(version_is_newer("v1.1.0", "1.0.9"));
        assert!(version_is_newer("2.0.0", "1.99.99"));
        assert!(version_is_newer("1.0.10", "1.0.9"));
        assert!(!version_is_newer("1.0.0", "1.0.0"));
        assert!(!version_is_newer("v1.0.0", "1.0.0"));
        assert!(!version_is_newer("1.0", "1.0.0"));
        assert!(!version_is_newer("0.9.9", "1.0.0"));
        assert_eq!(normalize_version(" v1.2.3 "), "1.2.3");
    }

    #[test]
    fn url_parsing() {
        let u = split_url("https://api.github.com/repos/lexxkrt/ScanToPdf/releases/latest").unwrap();
        assert!(u.secure);
        assert_eq!(u.host, "api.github.com");
        assert_eq!(u.port, 443);
        assert_eq!(u.path, "/repos/lexxkrt/ScanToPdf/releases/latest");
        let u = split_url("http://127.0.0.1:8080/api").unwrap();
        assert!(!u.secure);
        assert_eq!(u.host, "127.0.0.1");
        assert_eq!(u.port, 8080);
        assert_eq!(u.path, "/api");
        assert!(split_url("ftp://example.com/x").is_err());
        assert!(split_url("no-scheme").is_err());
    }

    #[test]
    fn parses_release_json() {
        let json = r#"{
            "tag_name": "v1.2.0",
            "html_url": "https://github.com/lexxkrt/ScanToPdf/releases/tag/v1.2.0",
            "body": "Что нового:\n- улучшение",
            "assets": [
                {"name": "ScanToPdf.exe", "size": 19000000, "browser_download_url": "https://example.com/ScanToPdf.exe"},
                {"name": "ScanToPdf-Setup-1.2.0.exe", "size": 22000000, "browser_download_url": "https://example.com/ScanToPdf-Setup-1.2.0.exe", "digest": "sha256:abcd"}
            ]
        }"#;
        let info = parse_release_for(json, "1.0.0").unwrap().expect("должно быть обновление");
        assert_eq!(info.version, "1.2.0");
        assert_eq!(info.asset_name, "ScanToPdf-Setup-1.2.0.exe");
        assert_eq!(info.asset_size, 22_000_000);
        assert_eq!(info.asset_digest.as_deref(), Some("sha256:abcd"));
        assert!(info.notes.contains("Что нового"));

        // Та же версия — обновление не требуется.
        assert!(parse_release_for(json, "1.2.0").unwrap().is_none());
        // Более старая версия в текущей — тоже не требуется.
        assert!(parse_release_for(json, "1.3.0").unwrap().is_none());

        // Нет exe-ассета — ошибка.
        let no_exe = r#"{"tag_name":"v2.0.0","assets":[{"name":"source.zip"}]}"#;
        assert!(parse_release_for(no_exe, "1.0.0").is_err());
        // Некорректный JSON — ошибка.
        assert!(parse_release_for("not json", "1.0.0").is_err());
        // Без тега — ошибка.
        assert!(parse_release_for(r#"{"assets":[]}"#, "1.0.0").is_err());
    }

    #[test]
    fn release_asset_matches_architecture() {
        // win32-ассеты идут первыми — 64-битная сборка всё равно должна выбрать x64-установщик.
        let json = r#"{
            "tag_name": "v1.3.0",
            "assets": [
                {"name": "ScanToPdf-Setup-win32-1.3.0.exe", "size": 7, "browser_download_url": "https://example.com/setup32.exe"},
                {"name": "ScanToPdf-win32.exe", "size": 19, "browser_download_url": "https://example.com/app32.exe"},
                {"name": "ScanToPdf-Setup-1.3.0.exe", "size": 8, "browser_download_url": "https://example.com/setup64.exe"},
                {"name": "ScanToPdf.exe", "size": 20, "browser_download_url": "https://example.com/app64.exe"}
            ]
        }"#;
        let x64 = parse_release_for_arch(json, "1.0.0", false).unwrap().unwrap();
        assert_eq!(x64.asset_name, "ScanToPdf-Setup-1.3.0.exe");
        let x86 = parse_release_for_arch(json, "1.0.0", true).unwrap().unwrap();
        assert_eq!(x86.asset_name, "ScanToPdf-Setup-win32-1.3.0.exe");

        // Если для нужной разрядности установщика нет, берётся подходящий exe, а не чужой установщик.
        let only_portable = r#"{
            "tag_name": "v1.3.0",
            "assets": [
                {"name": "ScanToPdf-win32.exe", "size": 19, "browser_download_url": "https://example.com/app32.exe"},
                {"name": "ScanToPdf-Setup-1.3.0.exe", "size": 8, "browser_download_url": "https://example.com/setup64.exe"}
            ]
        }"#;
        let x86 = parse_release_for_arch(only_portable, "1.0.0", true).unwrap().unwrap();
        assert_eq!(x86.asset_name, "ScanToPdf-win32.exe");
        let x64 = parse_release_for_arch(only_portable, "1.0.0", false).unwrap().unwrap();
        assert_eq!(x64.asset_name, "ScanToPdf-Setup-1.3.0.exe");
    }

    #[test]
    fn release_with_only_plain_exe_is_accepted() {
        let json = r#"{"tag_name":"v1.1.0","assets":[{"name":"ScanToPdf.exe","size":10,"browser_download_url":"https://example.com/ScanToPdf.exe"}]}"#;
        let info = parse_release_for(json, "1.0.0").unwrap().unwrap();
        assert_eq!(info.asset_name, "ScanToPdf.exe");
    }

    #[test]
    fn release_notes_and_missing_size() {
        let json = r#"{"tag_name":"v1.1.0","assets":[{"name":"ScanToPdf-Setup-1.1.0.exe","browser_download_url":"https://example.com/s.exe"}]}"#;
        let info = parse_release_for(json, "1.0.0").unwrap().unwrap();
        assert_eq!(info.asset_size, 0);
        assert!(info.notes.is_empty());
    }
}
