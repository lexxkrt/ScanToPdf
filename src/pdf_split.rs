//! Разбор PDF на отдельные страницы-JPG (команда «разобрать по файлам» в списке файлов).

use std::fs;
use std::path::{Path, PathBuf};

use image::ImageEncoder;

use crate::preview::render_pdf_page_at_dpi;
use crate::util::{sanitize_filename, write_atomic};

/// Разрешение, с которым страницы PDF рендерятся в JPG (как у скана 300 DPI).
pub const SPLIT_DPI: u32 = 300;
/// Качество JPEG для страниц.
const SPLIT_JPEG_QUALITY: u8 = 92;
/// Разумный предел числа страниц одного PDF.
const MAX_PAGES: usize = 500;

#[derive(Clone, Debug)]
pub struct SplitPage {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    #[allow(dead_code)]
    pub width: u32,
    #[allow(dead_code)]
    pub height: u32,
}

/// Разбирает PDF постранично в JPEG-файлы в папке `dest_dir`.
///
/// Страницы называются `<stem>_1.jpg`, `<stem>_2.jpg`, …; `stem` санитизируется
/// для использования в имени файла. Возвращает список созданных страниц по порядку.
pub fn split_pdf_to_jpegs(
    pdf_path: &Path,
    dest_dir: &Path,
    stem: &str,
    dpi: u32,
) -> Result<Vec<SplitPage>, String> {
    let pages = crate::convert::pdf_page_count(pdf_path)
        .or_else(|_| crate::preview::winrt_pdf_page_count(pdf_path))?;
    if pages == 0 {
        return Err("PDF не содержит страниц".into());
    }
    if pages > MAX_PAGES {
        return Err(format!(
            "Слишком много страниц для разбора: {pages} (максимум {MAX_PAGES})"
        ));
    }
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Не удалось создать папку для страниц: {e}"))?;
    let stem = sanitize_filename(stem.trim());
    let mut out = Vec::with_capacity(pages);
    for index in 0..pages {
        let bmp = render_pdf_page_at_dpi(pdf_path, index, dpi)?;
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, SPLIT_JPEG_QUALITY)
            .write_image(
                &bmp.rgb,
                bmp.width as u32,
                bmp.height as u32,
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|e| format!("Не удалось сжать страницу {}: {e}", index + 1))?;
        let name = split_page_name(&stem, index);
        let path = dest_dir.join(&name);
        write_atomic(&path, &bytes)
            .map_err(|e| format!("Не удалось сохранить «{name}»: {e}"))?;
        out.push(SplitPage {
            path,
            name,
            size: bytes.len() as u64,
            width: bmp.width as u32,
            height: bmp.height as u32,
        });
    }
    Ok(out)
}

/// Имя файла страницы: `<stem>_<номер>.jpg` (нумерация с 1).
fn split_page_name(stem: &str, index: usize) -> String {
    format!("{}_{}.jpg", sanitize_filename(stem.trim()), index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_names_are_sanitized_and_numbered() {
        assert_eq!(
            split_page_name("Отчёт: март/2026", 0),
            "Отчёт_ март_2026_1.jpg"
        );
        assert_eq!(split_page_name("appendix", 9), "appendix_10.jpg");
        assert_eq!(split_page_name("  ", 0), "Документ_1.jpg");
    }
}
