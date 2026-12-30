use std::path::{Path, PathBuf};

use crate::model::CompressionLevel;
use crate::util::extension_lower;

pub const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "bmp", "tif", "tiff", "webp", "gif"];
pub const WORD_EXTENSIONS: &[&str] = &["docx", "doc", "rtf", "odt"];
pub const ALL_SUPPORTED_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "bmp", "tif", "tiff", "webp", "gif", "pdf", "docx", "doc", "rtf", "odt",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    /// Загруженное изображение.
    Image,
    /// Страница, полученная со сканера.
    Scan,
    /// Загруженный PDF.
    Pdf,
    /// Загруженный документ Word (docx/doc/rtf/odt).
    Word,
}

impl ItemKind {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = extension_lower(path);
        if IMAGE_EXTENSIONS.contains(&ext.as_str()) {
            Some(Self::Image)
        } else if ext == "pdf" {
            Some(Self::Pdf)
        } else if WORD_EXTENSIONS.contains(&ext.as_str()) {
            Some(Self::Word)
        } else {
            None
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "Изображение",
            Self::Scan => "Скан",
            Self::Pdf => "PDF",
            Self::Word => "Word",
        }
    }

    pub fn badge(self, path: &Path) -> String {
        match self {
            Self::Image => {
                let ext = extension_lower(path).to_ascii_uppercase();
                if ext == "JPEG" { "JPG".into() } else { ext }
            }
            Self::Scan => "SCAN".into(),
            Self::Pdf => "PDF".into(),
            Self::Word => {
                let ext = extension_lower(path).to_ascii_uppercase();
                if ext.is_empty() { "DOC".into() } else { ext }
            }
        }
    }

    pub fn is_image_like(self) -> bool {
        matches!(self, Self::Image | Self::Scan)
    }

}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Folder,
    Zip,
    Pdf,
}

impl ExportFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Folder => "Папка с файлами",
            Self::Zip => "ZIP-архив",
            Self::Pdf => "PDF-документ",
        }
    }
}

/// Снимок одного элемента списка для фонового сохранения.
#[derive(Clone, Debug)]
pub struct ExportEntry {
    pub id: u64,
    pub kind: ItemKind,
    /// Исходный файл (для сканов — временный JPEG в кэше сессии).
    pub source_path: PathBuf,
    /// Имя, которое элемент получит в папке/ZIP (для PDF не используется).
    pub export_name: String,
    #[allow(dead_code)]
    pub source_size: u64,
    #[allow(dead_code)]
    pub modified: Option<std::time::SystemTime>,
}

/// Полностью самодостаточное задание на сохранение (снимок состояния UI).
#[derive(Clone, Debug)]
pub struct ExportRequest {
    pub format: ExportFormat,
    pub title: String,
    pub output_dir: PathBuf,
    pub compression: CompressionLevel,
    pub entries: Vec<ExportEntry>,
}

impl ExportRequest {
    pub fn target_path(&self) -> PathBuf {
        target_path(self.format, &self.output_dir, &self.title)
    }
}

/// Куда будет сохранён результат: папка `Название`, `Название.zip` или `Название.pdf`.
pub fn target_path(format: ExportFormat, output_dir: &Path, title: &str) -> PathBuf {
    let base = crate::util::sanitize_filename(title);
    match format {
        ExportFormat::Folder => output_dir.join(base),
        ExportFormat::Zip => output_dir.join(format!("{base}.zip")),
        ExportFormat::Pdf => output_dir.join(format!("{base}.pdf")),
    }
}

#[derive(Clone, Debug)]
pub struct ExportOutcome {
    pub format: ExportFormat,
    pub target: PathBuf,
    pub summary: String,
    #[allow(dead_code)]
    pub entries: usize,
}
