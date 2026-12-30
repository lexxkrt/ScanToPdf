use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} ГБ", b / GB)
    } else if b >= MB {
        format!("{:.1} МБ", b / MB)
    } else if b >= KB {
        format!("{:.0} КБ", b / KB)
    } else {
        format!("{bytes} Б")
    }
}

/// Приводит название документа к безопасному имени файла/папки Windows.
pub fn sanitize_filename(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    for ch in title.trim().chars() {
        let invalid = ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*');
        out.push(if invalid { '_' } else { ch });
    }
    // Windows не допускает точку и пробел в конце имени.
    while out.ends_with([' ', '.']) {
        out.pop();
    }
    // Ограничиваем длину, чтобы длинные названия не ломали пути.
    const MAX_CHARS: usize = 120;
    if out.chars().count() > MAX_CHARS {
        out = out.chars().take(MAX_CHARS).collect();
        while out.ends_with([' ', '.']) {
            out.pop();
        }
    }
    if out.is_empty() {
        out = crate::model::DEFAULT_TITLE.to_string();
    }
    let upper = out.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or("");
    let reserved = matches!(
        stem,
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    );
    if reserved {
        out.insert(0, '_');
    }
    out
}

/// Убирает verbatim-префикс `\\?\` из пути Windows (`\\?\UNC\server\share` → `\\server\share`).
/// Некоторые приложения (например, Microsoft Word через COM) не открывают такие пути.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Имя сканированной страницы: «Название_1.jpg».
pub fn scan_file_name(title: &str, ordinal: usize) -> String {
    format!("{}_{}.jpg", sanitize_filename(title), ordinal)
}

/// Расширение в нижнем регистре без точки.
pub fn extension_lower(path: &Path) -> String {
    path.extension()
        .and_then(OsStr::to_str)
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn file_stem_lossy(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string())
}

pub fn file_name_lossy(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string())
}

/// Делает имя уникальным среди уже использованных (без учёта регистра).
pub fn unique_name(desired: &str, used: &mut HashSet<String>) -> String {
    let key = desired.to_lowercase();
    if used.insert(key) {
        return desired.to_string();
    }
    let path = Path::new(desired);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| desired.to_string());
    let ext = path
        .extension()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut n = 2u32;
    loop {
        let candidate = if ext.is_empty() {
            format!("{stem}_{n}")
        } else {
            format!("{stem}_{n}.{ext}")
        };
        if used.insert(candidate.to_lowercase()) {
            return candidate;
        }
        n += 1;
    }
}

/// Атомарная запись файла: сначала во временный файл рядом, затем переименование.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = unique_sibling(path, "part");
    std::fs::write(&tmp, bytes)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub fn unique_sibling(path: &Path, tag: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let dir = path.parent().unwrap_or(Path::new("."));
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dir.join(format!(".{name}.{stamp}.{tag}"))
}

/// Открывает проводник: для папки — саму папку, для файла — с выделением файла.
pub fn reveal_in_explorer(path: &Path, is_dir: bool) {
    let mut cmd = Command::new("explorer.exe");
    if is_dir {
        cmd.arg(path);
    } else {
        cmd.arg(format!("/select,{}", path.display()));
    }
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    if let Err(err) = cmd.spawn() {
        log::warn!("не удалось открыть проводник: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_verbatim_prefix_works() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Temp\file.docx")),
            PathBuf::from(r"C:\Temp\file.docx")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\file.docx")),
            PathBuf::from(r"\\server\share\file.docx")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"C:\Temp\file.docx")),
            PathBuf::from(r"C:\Temp\file.docx")
        );
    }

    #[test]
    fn sanitize_windows_names() {
        assert_eq!(sanitize_filename("Отчёт: март/2026?"), "Отчёт_ март_2026_");
        assert_eq!(sanitize_filename("  ...  "), "Документ");
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("имя. "), "имя");
        assert_eq!(sanitize_filename("a<b>c|d*e"), "a_b_c_d_e");
    }

    #[test]
    fn scan_names_use_sanitized_title_and_index() {
        assert_eq!(scan_file_name("Договор", 1), "Договор_1.jpg");
        assert_eq!(scan_file_name("Акт: №1", 12), "Акт_ №1_12.jpg");
    }

    #[test]
    fn unique_names_case_insensitive() {
        let mut used = HashSet::new();
        assert_eq!(unique_name("Scan_1.jpg", &mut used), "Scan_1.jpg");
        assert_eq!(unique_name("scan_1.JPG", &mut used), "scan_1_2.JPG");
        assert_eq!(unique_name("scan_1.jpg", &mut used), "scan_1_3.jpg");
        assert_eq!(unique_name("README", &mut used), "README");
        assert_eq!(unique_name("readme", &mut used), "readme_2");
    }

    #[test]
    fn bytes_format() {
        assert_eq!(format_bytes(512), "512 Б");
        assert_eq!(format_bytes(2048), "2 КБ");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 МБ");
    }
}
