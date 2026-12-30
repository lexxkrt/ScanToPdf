use std::path::Path;

use image::{DynamicImage, ImageEncoder};
use pagescan::{ColorMode, ScanOptions, SourceChoice, SourceKind};

/// Тип источника бумаги (своя копия, чтобы не зависеть от non_exhaustive-перечисления pagescan).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKindLite {
    Flatbed,
    Feeder,
    Other,
}

#[derive(Clone, Debug)]
pub struct ScannerSource {
    pub id: String,
    pub kind: SourceKindLite,
    pub duplex: bool,
}

#[derive(Clone, Debug)]
pub struct ScannerInfo {
    pub id: String,
    pub name: String,
    pub sources: Vec<ScannerSource>,
    pub error: Option<String>,
}

impl ScannerInfo {
    pub fn flatbed(&self) -> Option<&ScannerSource> {
        self.sources.iter().find(|s| s.kind == SourceKindLite::Flatbed)
    }

    pub fn feeder(&self) -> Option<&ScannerSource> {
        self.sources.iter().find(|s| s.kind == SourceKindLite::Feeder)
    }

    pub fn has_flatbed(&self) -> bool {
        self.flatbed().is_some()
    }

    pub fn has_feeder(&self) -> bool {
        self.feeder().is_some()
    }

    pub fn supports_duplex(&self) -> bool {
        self.feeder().map(|f| f.duplex).unwrap_or(false)
    }

    /// Короткое описание возможностей для подписи под списком сканеров.
    pub fn capabilities_label(&self) -> String {
        match (self.has_flatbed(), self.has_feeder()) {
            (true, true) if self.supports_duplex() => "Планшет + автоподатчик (двусторонний)".into(),
            (true, true) => "Планшет + автоподатчик".into(),
            (true, false) => "Планшетный сканер".into(),
            (false, true) if self.supports_duplex() => "Автоподатчик (двусторонний)".into(),
            (false, true) => "Автоподатчик документов".into(),
            (false, false) => "Источники не определены".into(),
        }
    }
}

/// Перечисление сканеров через WIA (pagescan: WIA 2.0 с запасным WIA 1.0).
pub fn list_scanners() -> Result<Vec<ScannerInfo>, String> {
    let devices = pagescan::list_scanners().map_err(|e| e.message)?;
    Ok(devices
        .into_iter()
        .map(|d| ScannerInfo {
            id: d.id,
            name: d.name,
            sources: d
                .sources
                .into_iter()
                .map(|s| ScannerSource {
                    id: s.id,
                    kind: match s.kind {
                        SourceKind::Flatbed => SourceKindLite::Flatbed,
                        SourceKind::Feeder => SourceKindLite::Feeder,
                        _ => SourceKindLite::Other,
                    },
                    duplex: s.duplex,
                })
                .collect(),
            error: d.error,
        })
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanMode {
    Single,
    Batch,
}

/// Настройки WIA-сканирования для выбранного сканера.
pub fn build_options(
    scanner: &ScannerInfo,
    mode: ScanMode,
    dpi: u32,
    gray: bool,
    duplex: bool,
) -> Result<ScanOptions, String> {
    let mut options = ScanOptions::new(scanner.id.clone());
    options.dpi = dpi.clamp(50, 1200);
    options.color = if gray { ColorMode::Gray } else { ColorMode::Color };
    options.timeout = std::time::Duration::from_secs(900);
    match mode {
        ScanMode::Single => {
            let flatbed = scanner
                .flatbed()
                .ok_or_else(|| "У выбранного сканера нет планшета — используйте пакетное сканирование через автоподатчик.".to_string())?;
            options.source = SourceChoice::Id(flatbed.id.clone());
            options.duplex = false;
        }
        ScanMode::Batch => {
            let feeder = scanner
                .feeder()
                .ok_or_else(|| "У выбранного сканера нет автоподатчика документов (ADF).".to_string())?;
            options.source = SourceChoice::Id(feeder.id.clone());
            options.duplex = duplex && feeder.duplex;
        }
    }
    Ok(options)
}

/// Сохраняет отсканированную страницу как JPEG высокого качества (временный файл сессии).
pub fn save_scan_page_jpeg(image: &DynamicImage, path: &Path, quality: u8) -> Result<(u32, u32), String> {
    let (w, h) = (image.width(), image.height());
    let mut bytes = Vec::new();
    match image {
        DynamicImage::ImageLuma8(buf) => {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
                .write_image(buf.as_raw(), w, h, image::ExtendedColorType::L8)
                .map_err(|e| format!("Не удалось сохранить скан: {e}"))?;
        }
        DynamicImage::ImageLumaA8(buf) => {
            let luma: image::GrayImage = DynamicImage::ImageLumaA8(buf.clone()).to_luma8();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
                .write_image(luma.as_raw(), w, h, image::ExtendedColorType::L8)
                .map_err(|e| format!("Не удалось сохранить скан: {e}"))?;
        }
        _ => {
            let rgb = image.to_rgb8();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
                .write_image(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)
                .map_err(|e| format!("Не удалось сохранить скан: {e}"))?;
        }
    }
    crate::util::write_atomic(path, &bytes).map_err(|e| format!("Не удалось записать скан на диск: {e}"))?;
    Ok((w, h))
}
