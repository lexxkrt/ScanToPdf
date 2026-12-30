use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use directories::{BaseDirs, UserDirs};

/// Все пути, которые приложение использует для настроек, журналов и временных файлов.
#[derive(Clone, Debug)]
pub struct AppPaths {
    pub local_root: PathBuf,
    pub settings_file: PathBuf,
    pub log_file: PathBuf,
    pub session_dir: PathBuf,
    pub scans_dir: PathBuf,
    pub converted_dir: PathBuf,
    pub temp_dir: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Self {
        let base = BaseDirs::new();
        let config_root = base
            .as_ref()
            .map(|b| b.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
            .join("ScanToPdf");
        let local_root = base
            .as_ref()
            .map(|b| b.cache_dir().to_path_buf())
            .unwrap_or_else(std::env::temp_dir)
            .join("ScanToPdf");
        let session_id = format!(
            "{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
        let session_dir = local_root.join("sessions").join(session_id);
        let scans_dir = session_dir.join("scans");
        let converted_dir = session_dir.join("converted");
        let temp_dir = session_dir.join("temp");
        Self {
            settings_file: config_root.join("settings.json"),
            log_file: local_root.join("logs").join("ScanToPdf.log"),
            local_root,
            session_dir,
            scans_dir,
            converted_dir,
            temp_dir,
        }
    }

    pub fn ensure_session_dirs(&self) -> io::Result<()> {
        fs::create_dir_all(&self.scans_dir)?;
        fs::create_dir_all(&self.converted_dir)?;
        fs::create_dir_all(&self.temp_dir)?;
        Ok(())
    }

    /// Удаляет давние временные сессии (старше суток), не трогая текущую.
    pub fn cleanup_old_sessions(&self) {
        let sessions_root = self.local_root.join("sessions");
        let Ok(entries) = fs::read_dir(&sessions_root) else {
            return;
        };
        let day = std::time::Duration::from_secs(24 * 60 * 60);
        for entry in entries.flatten() {
            let path = entry.path();
            if path == self.session_dir {
                continue;
            }
            let is_old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|age| age > day)
                .unwrap_or(false);
            if is_old {
                let _ = fs::remove_dir_all(path);
            }
        }
    }

    pub fn default_output_dir() -> PathBuf {
        UserDirs::new()
            .and_then(|u| u.document_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("ScanToPdf")
    }

}

pub fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}
