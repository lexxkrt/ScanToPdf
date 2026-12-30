use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use wait_timeout::ChildExt;

use crate::util::{CREATE_NO_WINDOW, extension_lower, file_name_lossy, file_stem_lossy, unique_sibling};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[derive(Clone, Debug)]
pub struct PreparedPdf {
    pub pdf_path: PathBuf,
    pub pages: usize,
    pub source_len: u64,
    pub source_modified: Option<SystemTime>,
}

/// Общий для всех потоков кэш преобразованных документов Word.
///
/// LibreOffice/Word запускаются только по одному за раз (convert_lock), а готовый
/// PDF переиспользуется и для превью, и для экспорта.
pub struct PreparedStore {
    cache: Mutex<HashMap<u64, PreparedPdf>>,
    convert_lock: Mutex<()>,
}

impl PreparedStore {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            convert_lock: Mutex::new(()),
        }
    }

    pub fn ensure_word_pdf(
        &self,
        item_id: u64,
        source: &Path,
        converted_dir: &Path,
    ) -> Result<PreparedPdf, String> {
        let (source_len, source_modified) = source_fingerprint(source)?;
        if let Some(found) = self.lookup(item_id, source_len, source_modified) {
            return Ok(found);
        }
        let _guard = self
            .convert_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(found) = self.lookup(item_id, source_len, source_modified) {
            return Ok(found);
        }
        fs::create_dir_all(converted_dir).map_err(|e| format!("Не удалось создать папку кэша: {e}"))?;
        let pdf_path = converted_dir.join(format!("word_{item_id}.pdf"));
        convert_word_to_pdf(source, &pdf_path, converted_dir)?;
        let pages = pdf_page_count(&pdf_path)?;
        if pages == 0 {
            return Err(format!(
                "Документ «{}» не содержит страниц",
                file_name_lossy(source)
            ));
        }
        let prepared = PreparedPdf {
            pdf_path,
            pages,
            source_len,
            source_modified,
        };
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(item_id, prepared.clone());
        Ok(prepared)
    }

    fn lookup(&self, item_id: u64, len: u64, modified: Option<SystemTime>) -> Option<PreparedPdf> {
        let guard = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let found = guard.get(&item_id)?;
        if found.source_len == len && found.source_modified == modified && found.pdf_path.is_file() {
            Some(found.clone())
        } else {
            None
        }
    }
}

fn source_fingerprint(path: &Path) -> Result<(u64, Option<SystemTime>), String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("Файл «{}» недоступен: {e}", file_name_lossy(path)))?;
    Ok((meta.len(), meta.modified().ok()))
}

/// Количество страниц PDF (через lopdf — тот же движок, которым собирается итоговый PDF).
pub fn pdf_page_count(path: &Path) -> Result<usize, String> {
    let doc = lopdf::Document::load(path)
        .map_err(|e| format!("Не удалось прочитать PDF «{}»: {e}", file_name_lossy(path)))?;
    let pages = doc.get_pages().len();
    if pages == 0 {
        return Err(format!("PDF «{}» не содержит страниц", file_name_lossy(path)));
    }
    Ok(pages)
}

static CONVERT_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Преобразует документ Word/RTF/ODT в PDF: LibreOffice → Microsoft Word → встроенный
/// конвертер DOCX (только для .docx).
pub fn convert_word_to_pdf(source: &Path, output_pdf: &Path, work_root: &Path) -> Result<(), String> {
    fs::create_dir_all(work_root).map_err(|e| format!("Не удалось создать рабочую папку: {e}"))?;
    let ext = extension_lower(source);
    let mut errors: Vec<String> = Vec::new();

    match convert_with_libreoffice(source, output_pdf, work_root) {
        Ok(()) => return Ok(()),
        Err(err) => {
            log::warn!("LibreOffice: {err}");
            errors.push(format!("LibreOffice: {err}"));
        }
    }
    match convert_with_word(source, output_pdf, work_root) {
        Ok(()) => return Ok(()),
        Err(err) => {
            log::warn!("Microsoft Word: {err}");
            errors.push(format!("Microsoft Word: {err}"));
        }
    }
    if ext == "docx" {
        match crate::docx::convert_docx_to_pdf(source, output_pdf, work_root) {
            Ok(()) => {
                log::info!("использован встроенный конвертер DOCX для {}", source.display());
                return Ok(());
            }
            Err(err) => {
                log::warn!("встроенный конвертер DOCX: {err}");
                errors.push(format!("встроенный конвертер: {err}"));
            }
        }
    }
    Err(format!(
        "Не удалось преобразовать «{}» в PDF. Установите LibreOffice или Microsoft Word. Подробности: {}",
        file_name_lossy(source),
        errors.join("; ")
    ))
}

fn work_dir(work_root: &Path, tag: &str) -> Result<PathBuf, String> {
    let n = CONVERT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = work_root.join(format!("{tag}_{}_{}", std::process::id(), n));
    fs::create_dir_all(&dir).map_err(|e| format!("Не удалось создать временную папку: {e}"))?;
    Ok(dir)
}

pub fn libreoffice_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(explicit) = std::env::var_os("SCANTOPDF_SOFFICE") {
        out.push(PathBuf::from(explicit));
    }
    for name in ["soffice.com", "soffice.exe", "libreoffice.exe"] {
        if let Some(found) = find_on_path(name) {
            out.push(found);
        }
    }
    for base in [
        std::env::var_os("ProgramFiles").map(PathBuf::from),
        std::env::var_os("ProgramFiles(x86)").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        let program = base.join("LibreOffice").join("program");
        out.push(program.join("soffice.com"));
        out.push(program.join("soffice.exe"));
    }
    let mut seen = Vec::new();
    out.retain(|p| p.is_file() && seen.iter().all(|s: &PathBuf| s != p));
    seen.extend(out.iter().cloned());
    out
}

fn find_on_path(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn convert_with_libreoffice(source: &Path, output_pdf: &Path, work_root: &Path) -> Result<(), String> {
    let Some(soffice) = libreoffice_candidates().into_iter().next() else {
        return Err("LibreOffice не найден".into());
    };
    let dir = work_dir(work_root, "lo")?;
    let profile = dir.join("profile");
    fs::create_dir_all(&profile).map_err(|e| e.to_string())?;
    let profile_url = url::Url::from_directory_path(&profile)
        .map_err(|_| "не удалось сформировать путь профиля LibreOffice".to_string())?;
    let source_abs = fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    let mut cmd = Command::new(&soffice);
    cmd.arg(format!("-env:UserInstallation={}", profile_url.as_str()))
        .args([
            "--headless",
            "--nologo",
            "--nodefault",
            "--norestore",
            "--nolockcheck",
            "--convert-to",
            "pdf",
            "--outdir",
        ])
        .arg(&dir)
        .arg(&source_abs)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    log::info!("запуск LibreOffice: {:?}", cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("не удалось запустить {}: {e}", soffice.display()))?;
    let timeout = Duration::from_secs(180);
    let status = match child.wait_timeout(timeout) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_dir_all(&dir);
            return Err("превышено время ожидания (180 с)".into());
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&dir);
            return Err(format!("ошибка ожидания процесса: {e}"));
        }
    };
    let produced = find_produced_pdf(&dir, source);
    let result = (|| -> Result<(), String> {
        if !status.success() {
            return Err(format!("процесс завершился с кодом {status}"));
        }
        let produced = produced.ok_or_else(|| "LibreOffice не создал PDF-файл".to_string())?;
        let bytes = fs::read(&produced).map_err(|e| format!("не удалось прочитать результат: {e}"))?;
        if bytes.len() < 16 {
            return Err("LibreOffice создал пустой файл".into());
        }
        crate::util::write_atomic(output_pdf, &bytes)
            .map_err(|e| format!("не удалось сохранить результат: {e}"))?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

fn find_produced_pdf(dir: &Path, source: &Path) -> Option<PathBuf> {
    let wanted = format!("{}.pdf", file_stem_lossy(source)).to_lowercase();
    let mut fallback = None;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if extension_lower(&path) == "pdf" && path.is_file() {
            if file_name_lossy(&path).to_lowercase() == wanted {
                return Some(path);
            }
            if fallback.is_none() {
                fallback = Some(path);
            }
        }
    }
    fallback
}

const WORD_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$in = $env:SCANTOPDF_WORD_IN
$out = $env:SCANTOPDF_WORD_OUT
$pidFile = $env:SCANTOPDF_WORD_PIDS
$word = $null
$doc = $null
$newPids = @()
try {
    $before = @(Get-Process -Name WINWORD -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    $word = New-Object -ComObject Word.Application
    $newPids = @(Get-Process -Name WINWORD -ErrorAction SilentlyContinue | Where-Object { $before -notcontains $_.Id } | ForEach-Object { $_.Id })
    if ($pidFile) { try { Set-Content -LiteralPath $pidFile -Value ($newPids -join ',') -Encoding ASCII } catch {} }
    $word.Visible = $false
    $word.DisplayAlerts = 0
    try { $word.AutomationSecurity = 3 } catch {}
    try { $word.Options.ConfirmConversions = $false } catch {}
    try { $word.Options.UpdateLinksAtOpen = $false } catch {}
    try { $word.Options.SaveNormalPrompt = $false } catch {}
    # Полный набор параметров Open: без диалогов подтверждения и выбора кодировки, только чтение.
    $doc = $word.Documents.Open($in, $false, $true, $false, '', '', $false, '', '', 0, 0, $false, $false, 0, $true)
    try {
        $doc.ExportAsFixedFormat($out, 17)
    } catch {
        $doc.SaveAs([ref]$out, [ref]17)
    }
    $doc.Close([ref]$false)
    $doc = $null
    if (-not (Test-Path -LiteralPath $out)) { throw 'Word did not produce a PDF file' }
} finally {
    if ($doc -ne $null) { try { $doc.Close([ref]$false) } catch {} }
    if ($word -ne $null) { try { [void][System.Runtime.InteropServices.Marshal]::FinalReleaseComObject($word) } catch {} }
    [GC]::Collect()
    Start-Sleep -Milliseconds 400
    # Наш скрытый экземпляр Word запущен только для конвертации: принудительно завершаем его.
    # Обычный Quit() при открытом диалоговом окне Word зависает с сообщением «Невозможно закрыть...».
    foreach ($procId in $newPids) {
        try {
            $p = Get-Process -Id $procId -ErrorAction SilentlyContinue
            if ($p -and -not $p.HasExited) { Stop-Process -Id $procId -Force -ErrorAction SilentlyContinue }
        } catch {}
    }
    if ($pidFile) { Remove-Item -LiteralPath $pidFile -ErrorAction SilentlyContinue }
}
"#;

/// Принудительно завершает процессы Word, записанные скриптом в `pid_file`
/// (на случай зависания или таймаута: чтобы скрытый Word не оставался с диалогами).
fn kill_word_pids(pid_file: &Path) {
    let Ok(text) = fs::read_to_string(pid_file) else {
        return;
    };
    for part in text.split(|c: char| matches!(c, ',' | ';' | '\n' | '\r')) {
        if let Ok(pid) = part.trim().parse::<u32>() {
            if pid != 0 {
                kill_process(pid);
            }
        }
    }
    let _ = fs::remove_file(pid_file);
}

#[cfg(windows)]
fn kill_process(pid: u32) {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/F", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.creation_flags(CREATE_NO_WINDOW);
    let _ = cmd.status();
}

#[cfg(not(windows))]
fn kill_process(_pid: u32) {}

fn convert_with_word(source: &Path, output_pdf: &Path, work_root: &Path) -> Result<(), String> {
    let dir = work_dir(work_root, "word")?;
    let script = dir.join("word_to_pdf.ps1");
    let probe = dir.join("word_probe.pdf");
    let pid_file = dir.join("word_pids.txt");
    fs::write(&script, WORD_SCRIPT).map_err(|e| e.to_string())?;
    let source_abs = fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    // Word через COM не открывает verbatim-пути вида \\?\C:\... — убираем префикс.
    let word_in = crate::util::strip_verbatim_prefix(&source_abs);
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .env("SCANTOPDF_WORD_IN", &word_in)
        .env("SCANTOPDF_WORD_OUT", &probe)
        .env("SCANTOPDF_WORD_PIDS", &pid_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd.spawn().map_err(|e| format!("не удалось запустить powershell: {e}"))?;
    let timeout = Duration::from_secs(120);
    let status = match child.wait_timeout(timeout) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            kill_word_pids(&pid_file);
            let _ = fs::remove_dir_all(&dir);
            return Err("превышено время ожидания (120 с)".into());
        }
        Err(e) => {
            kill_word_pids(&pid_file);
            let _ = fs::remove_dir_all(&dir);
            return Err(format!("ошибка ожидания процесса: {e}"));
        }
    };
    // Страховка: если скрипт не успел завершить запущенный им скрытый Word.
    kill_word_pids(&pid_file);
    let result = (|| -> Result<(), String> {
        if !status.success() {
            return Err(format!("PowerShell/Word завершились с кодом {status}"));
        }
        let bytes = fs::read(&probe).map_err(|_| "Word не создал PDF-файл (возможно, Microsoft Word не установлен)".to_string())?;
        crate::util::write_atomic(output_pdf, &bytes).map_err(|e| e.to_string())?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

#[allow(dead_code)]
pub fn sibling_tmp(path: &Path) -> PathBuf {
    unique_sibling(path, "tmp")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_is_reported() {
        let store = PreparedStore::new();
        let err = store
            .ensure_word_pdf(1, Path::new("Z:/definitely/not/here.docx"), Path::new("."))
            .unwrap_err();
        assert!(err.contains("недоступен") || err.contains("Не удалось"));
    }
}
