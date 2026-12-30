use serde::{Deserialize, Serialize};

pub const DEFAULT_TITLE: &str = "Документ";

fn default_title() -> String {
    DEFAULT_TITLE.to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ScanColor {
    #[default]
    Color,
    Gray,
}

impl ScanColor {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Color => "Цветной",
            Self::Gray => "Чёрно-белый",
        }
    }
}

/// Сила сжатия. Чем выше сила — тем меньше файл и тем заметнее потери качества.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CompressionLevel {
    Low,
    #[default] // сила сжатия ниже средней
    Medium,
    High,
    Maximum,
}

impl CompressionLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Низкая",
            Self::Medium => "Средняя",
            Self::High => "Высокая",
            Self::Maximum => "Максимальная",
        }
    }

    pub fn quality(self) -> u8 {
        match self {
            Self::Low => 92,
            Self::Medium => 82,
            Self::High => 68,
            Self::Maximum => 50,
        }
    }

    /// Максимальная сторона изображения в пикселях (соответствует A4 при указанном DPI).
    pub fn max_dimension(self) -> u32 {
        match self {
            Self::Low => 3508,   // ~300 DPI
            Self::Medium => 2480, // ~210 DPI
            Self::High => 1754,  // ~150 DPI
            Self::Maximum => 1240, // ~105 DPI
        }
    }

    pub fn dpi_label(self) -> &'static str {
        match self {
            Self::Low => "300 DPI",
            Self::Medium => "210 DPI",
            Self::High => "150 DPI",
            Self::Maximum => "105 DPI",
        }
    }

    pub fn description(self) -> String {
        match self {
            Self::Low => format!("Максимальное качество · JPEG {}% · до {}", self.quality(), self.dpi_label()),
            Self::Medium => format!("Хорошее качество · JPEG {}% · до {}", self.quality(), self.dpi_label()),
            Self::High => format!("Компактный файл · JPEG {}% · до {}", self.quality(), self.dpi_label()),
            Self::Maximum => format!("Минимальный размер · JPEG {}% · до {}", self.quality(), self.dpi_label()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeMode,
    pub compression: CompressionLevel,
    /// Имя файла не сохраняется между запусками: при каждом открытии подставляется
    /// значение по умолчанию, а прежнее сохранённое поле `title` игнорируется.
    #[serde(skip, default = "default_title")]
    pub title: String,
    pub output_dir: String,
    pub scanner_id: Option<String>,
    pub scan_dpi: u32,
    pub scan_color: ScanColor,
    pub duplex: bool,
    pub window_size: Option<[f32; 2]>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            compression: CompressionLevel::default(),
            title: default_title(),
            output_dir: crate::paths::AppPaths::default_output_dir()
                .to_string_lossy()
                .into_owned(),
            scanner_id: None,
            scan_dpi: 300,
            scan_color: ScanColor::Color,
            duplex: false,
            window_size: None,
        }
    }
}

impl Settings {
    pub fn load(path: &std::path::Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Settings>(&text) {
                Ok(mut s) => {
                    s.validate();
                    s
                }
                Err(err) => {
                    log::warn!("не удалось разобрать настройки: {err}");
                    Settings::default()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(err) => {
                log::warn!("не удалось прочитать настройки: {err}");
                Settings::default()
            }
        }
    }

    pub fn validate(&mut self) {
        if !matches!(self.scan_dpi, 150 | 200 | 300 | 600) {
            self.scan_dpi = 300;
        }
        if self.title.trim().is_empty() {
            self.title = DEFAULT_TITLE.to_string();
        }
        if self.output_dir.trim().is_empty() {
            self.output_dir = crate::paths::AppPaths::default_output_dir()
                .to_string_lossy()
                .into_owned();
        }
        if let Some([w, h]) = self.window_size {
            if !(640.0..=10_000.0).contains(&w) || !(480.0..=10_000.0).contains(&h) {
                self.window_size = None;
            }
        }
    }

    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            // На некоторых ФС переименование поверх существующего файла запрещено.
            let _ = std::fs::remove_file(path);
            std::fs::rename(&tmp, path).map_err(|_| err)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip() {
        let mut s = Settings::default();
        s.theme = ThemeMode::Light;
        s.compression = CompressionLevel::Maximum;
        s.scanner_id = Some("scanner-1".into());
        s.window_size = Some([1280.0, 800.0]);
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn title_is_not_persisted_and_defaults_on_load() {
        let mut s = Settings::default();
        s.title = "Отчёт".into();
        s.theme = ThemeMode::Light;
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("title"));
        assert!(!json.contains("Отчёт"));

        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.title, DEFAULT_TITLE);
        assert_eq!(back.theme, ThemeMode::Light);

        // Файл настроек от прежней версии с полем title: сохранённое имя игнорируется.
        let legacy = r#"{"theme":"light","title":"Старое имя","compression":"high"}"#;
        let mut back: Settings = serde_json::from_str(legacy).unwrap();
        back.validate();
        assert_eq!(back.title, DEFAULT_TITLE);
        assert_eq!(back.theme, ThemeMode::Light);
        assert_eq!(back.compression, CompressionLevel::High);
    }

    #[test]
    fn settings_validate_fixes_bad_values() {
        let mut s = Settings::default();
        s.scan_dpi = 123;
        s.title = "   ".into();
        s.output_dir = String::new();
        s.window_size = Some([10.0, 10.0]);
        s.validate();
        assert_eq!(s.scan_dpi, 300);
        assert_eq!(s.title, DEFAULT_TITLE);
        assert!(!s.output_dir.is_empty());
        assert_eq!(s.window_size, None);
    }
}
