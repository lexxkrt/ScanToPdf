use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use image::imageops::FilterType;
use image::{DynamicImage, GrayImage, ImageEncoder, Rgb, RgbImage, RgbaImage};
use lopdf::{Document, Object, ObjectId, Stream, dictionary};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::convert::PreparedStore;
use crate::formats::{ExportEntry, ExportFormat, ExportOutcome, ExportRequest, ItemKind};
use crate::model::CompressionLevel;
use crate::preview::decode_image_oriented;
use crate::util::{file_name_lossy, file_stem_lossy, sanitize_filename, unique_name, unique_sibling, write_atomic};

struct Progress<'a> {
    emit: &'a mut dyn FnMut(u8, String),
    cancel: &'a AtomicBool,
}

impl Progress<'_> {
    fn report(&mut self, percent: u8, message: impl Into<String>) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err("Сохранение отменено".into());
        }
        (self.emit)(percent.min(100), message.into());
        Ok(())
    }

    fn check_cancel(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("Сохранение отменено".into())
        } else {
            Ok(())
        }
    }
}

/// Точка входа фонового сохранения.
pub fn run_export(
    request: &ExportRequest,
    prepared: &PreparedStore,
    converted_dir: &Path,
    emit: &mut dyn FnMut(u8, String),
    cancel: &AtomicBool,
) -> Result<ExportOutcome, String> {
    if request.entries.is_empty() {
        return Err("Список файлов пуст".into());
    }
    if request.title.trim().is_empty() {
        return Err("Не указано название файла".into());
    }
    if request.output_dir.as_os_str().is_empty() {
        return Err("Не указана папка для сохранения".into());
    }
    fs::create_dir_all(&request.output_dir)
        .map_err(|e| format!("Не удалось создать папку «{}»: {e}", request.output_dir.display()))?;
    let target = request.target_path();
    let mut progress = Progress { emit, cancel };
    match request.format {
        ExportFormat::Folder => export_folder(request, prepared, converted_dir, &target, &mut progress),
        ExportFormat::Zip => export_zip(request, prepared, converted_dir, &target, &mut progress),
        ExportFormat::Pdf => export_pdf(request, prepared, converted_dir, &target, &mut progress),
    }
}

fn export_folder(
    request: &ExportRequest,
    prepared: &PreparedStore,
    converted_dir: &Path,
    target: &Path,
    progress: &mut Progress<'_>,
) -> Result<ExportOutcome, String> {
    let tmp_dir = unique_sibling(target, "dir.part");
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("Не удалось создать папку «{}»: {e}", target.display()))?;
    let result = (|| -> Result<(usize, usize), String> {
        let mut used = HashSet::new();
        let total = request.entries.len();
        let mut images = 0usize;
        let mut docs = 0usize;
        for (index, entry) in request.entries.iter().enumerate() {
            progress.check_cancel()?;
            let name = unique_name(&archive_name(entry), &mut used);
            let dest = tmp_dir.join(&name);
            let percent = ((index as f32 / total as f32) * 100.0).round() as u8;
            match entry.kind {
                ItemKind::Image | ItemKind::Scan => {
                    progress.report(percent, format!("Сжатие изображения «{name}»…"))?;
                    let encoded = encode_jpeg_for_export(&entry.source_path, request.compression)?;
                    write_atomic(&dest, &encoded.bytes)
                        .map_err(|e| format!("Не удалось записать «{}»: {e}", dest.display()))?;
                    images += 1;
                }
                ItemKind::Pdf | ItemKind::Word => {
                    progress.report(percent, format!("Копирование «{name}»…"))?;
                    copy_file_atomic(&entry.source_path, &dest)
                        .map_err(|e| format!("Не удалось скопировать «{}»: {e}", entry.source_path.display()))?;
                    docs += 1;
                }
            }
            let _ = (prepared, converted_dir);
        }
        Ok((images, docs))
    })();
    let (images, docs) = match result {
        Ok(counts) => counts,
        Err(err) => {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(err);
        }
    };
    if let Err(err) = commit_temp_dir(&tmp_dir, target) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(format!("Не удалось сохранить папку «{}»: {err}", target.display()));
    }
    progress.report(100, "Готово")?;
    let summary = format!(
        "В папку сохранено файлов: {} (изображений: {images}, документов: {docs}).",
        images + docs
    );
    Ok(ExportOutcome {
        format: ExportFormat::Folder,
        target: target.to_path_buf(),
        summary,
        entries: request.entries.len(),
    })
}

/// Заменяет целевую папку подготовленной целиком. Старая папка сначала отводится
/// в сторону, чтобы при ошибке переименования можно было вернуть её на место.
fn commit_temp_dir(tmp_dir: &Path, target: &Path) -> io::Result<()> {
    if !target.exists() {
        return fs::rename(tmp_dir, target);
    }
    let backup = unique_sibling(target, "old");
    fs::rename(target, &backup)?;
    match fs::rename(tmp_dir, target) {
        Ok(()) => {
            if backup.is_dir() {
                let _ = fs::remove_dir_all(&backup);
            } else {
                let _ = fs::remove_file(&backup);
            }
            Ok(())
        }
        Err(err) => {
            let _ = fs::rename(&backup, target);
            Err(err)
        }
    }
}

fn export_zip(
    request: &ExportRequest,
    prepared: &PreparedStore,
    converted_dir: &Path,
    target: &Path,
    progress: &mut Progress<'_>,
) -> Result<ExportOutcome, String> {
    let tmp = unique_sibling(target, "zip.part");
    let result = (|| -> Result<(usize, usize), String> {
        let file = File::create(&tmp).map_err(|e| format!("Не удалось создать архив: {e}"))?;
        let mut zip = ZipWriter::new(BufWriter::new(file));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true);
        let mut used = HashSet::new();
        let total = request.entries.len();
        let mut images = 0usize;
        let mut docs = 0usize;
        for (index, entry) in request.entries.iter().enumerate() {
            progress.check_cancel()?;
            let name = unique_name(&archive_name(entry), &mut used);
            let percent = ((index as f32 / total as f32) * 100.0).round() as u8;
            match entry.kind {
                ItemKind::Image | ItemKind::Scan => {
                    progress.report(percent, format!("Сжатие «{name}»…"))?;
                    let encoded = encode_jpeg_for_export(&entry.source_path, request.compression)?;
                    zip.start_file(name.as_str(), options)
                        .map_err(|e| format!("Ошибка архива: {e}"))?;
                    zip.write_all(&encoded.bytes)
                        .map_err(|e| format!("Ошибка записи в архив: {e}"))?;
                    images += 1;
                }
                ItemKind::Pdf | ItemKind::Word => {
                    progress.report(percent, format!("Добавление «{name}»…"))?;
                    zip.start_file(name.as_str(), options)
                        .map_err(|e| format!("Ошибка архива: {e}"))?;
                    let mut source = File::open(&entry.source_path)
                        .map_err(|e| format!("Не удалось открыть «{}»: {e}", entry.source_path.display()))?;
                    io::copy(&mut source, &mut zip)
                        .map_err(|e| format!("Ошибка записи «{name}» в архив: {e}"))?;
                    docs += 1;
                }
            }
        }
        let _ = (prepared, converted_dir);
        let mut writer = zip.finish().map_err(|e| format!("Не удалось завершить архив: {e}"))?;
        writer.flush().map_err(|e| format!("Не удалось записать архив: {e}"))?;
        Ok((images, docs))
    })();
    match result {
        Ok((images, docs)) => {
            commit_temp_file(&tmp, target).map_err(|e| format!("Не удалось сохранить архив: {e}"))?;
            progress.report(100, "Готово")?;
            Ok(ExportOutcome {
                format: ExportFormat::Zip,
                target: target.to_path_buf(),
                summary: format!(
                    "Архив создан: {} файлов (изображений: {images}, документов: {docs}).",
                    images + docs
                ),
                entries: request.entries.len(),
            })
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

fn export_pdf(
    request: &ExportRequest,
    prepared: &PreparedStore,
    converted_dir: &Path,
    target: &Path,
    progress: &mut Progress<'_>,
) -> Result<ExportOutcome, String> {
    let mut merger = PdfMerger::new();
    let total = request.entries.len();
    let mut total_pages = 0usize;
    for (index, entry) in request.entries.iter().enumerate() {
        progress.check_cancel()?;
        let percent = ((index as f32 / total as f32) * 88.0).round() as u8;
        let display = entry.export_name.clone();
        match entry.kind {
            ItemKind::Image | ItemKind::Scan => {
                progress.report(percent, format!("Подготовка изображения «{display}»…"))?;
                let encoded = encode_jpeg_for_export(&entry.source_path, request.compression)?;
                // Скан — это страница документа: он всегда занимает весь лист A4 целиком,
                // даже если драйвер сканера вернул кадр с пропорциями, чуть отличными от A4.
                let fill_a4 = entry.kind == ItemKind::Scan;
                let pages = merger
                    .append_image(&encoded, fill_a4)
                    .map_err(|e| format!("Ошибка страницы «{display}»: {e}"))?;
                total_pages += pages;
            }
            ItemKind::Pdf => {
                progress.report(percent, format!("Объединение PDF «{display}»…"))?;
                let pages = merger
                    .append_pdf_file(&entry.source_path)
                    .map_err(|e| format!("Ошибка PDF «{display}»: {e}"))?;
                total_pages += pages;
            }
            ItemKind::Word => {
                progress.report(percent, format!("Преобразование «{display}» в PDF…"))?;
                let doc = prepared.ensure_word_pdf(entry.id, &entry.source_path, converted_dir)?;
                let pages = merger
                    .append_pdf_file(&doc.pdf_path)
                    .map_err(|e| format!("Ошибка документа «{display}»: {e}"))?;
                total_pages += pages;
            }
        }
    }
    progress.check_cancel()?;
    progress.report(92, "Сборка итогового PDF…")?;
    if total_pages == 0 {
        return Err("Нет страниц для сохранения".into());
    }
    let bytes = merger.finish(&request.title)?;
    progress.report(97, "Запись файла…")?;
    write_atomic(target, &bytes).map_err(|e| format!("Не удалось записать PDF: {e}"))?;
    progress.report(100, "Готово")?;
    Ok(ExportOutcome {
        format: ExportFormat::Pdf,
        target: target.to_path_buf(),
        summary: format!("PDF собран: {total_pages} стр. из {} файлов.", request.entries.len()),
        entries: request.entries.len(),
    })
}

/// Имя файла внутри папки/ZIP с учётом типа элемента.
fn archive_name(entry: &ExportEntry) -> String {
    let raw = match entry.kind {
        ItemKind::Scan => {
            let name = entry.export_name.trim();
            if name.is_empty() {
                format!("{}.jpg", sanitize_filename(&crate::model::DEFAULT_TITLE))
            } else {
                name.to_string()
            }
        }
        ItemKind::Image => {
            // Имя берём из export_name (исходное имя файла), а не из source_path:
            // после обработки в просмотре путь указывает на временный файл «edit_…».
            match Path::new(entry.export_name.trim())
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
            {
                Some(stem) => format!("{stem}.jpg"),
                None => format!("{}.jpg", file_stem_lossy(&entry.source_path)),
            }
        }
        ItemKind::Pdf | ItemKind::Word => file_name_lossy(&entry.source_path),
    };
    // Никаких разделителей путей внутри архива.
    let cleaned: String = raw
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | '\0') { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "file".into()
    } else {
        cleaned.to_string()
    }
}

fn copy_file_atomic(source: &Path, dest: &Path) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = unique_sibling(dest, "copy.part");
    let copy_result = (|| -> io::Result<()> {
        let mut input = File::open(source)?;
        let mut output = File::create(&tmp)?;
        io::copy(&mut input, &mut output)?;
        output.sync_all().ok();
        Ok(())
    })();
    if let Err(err) = copy_result {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    commit_temp_file(&tmp, dest)
}

fn commit_temp_file(tmp: &Path, target: &Path) -> io::Result<()> {
    match fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(first) => {
            if target.exists() {
                fs::remove_file(target)?;
                fs::rename(tmp, target)
            } else {
                let _ = fs::remove_file(tmp);
                Err(first)
            }
        }
    }
}

/// Сжатый JPEG для папки, ZIP и PDF.
#[derive(Clone, Debug)]
pub struct EncodedJpeg {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub gray: bool,
}

/// Декодирует изображение, при необходимости уменьшает и перекодирует в JPEG с выбранным качеством.
pub fn encode_jpeg_for_export(source: &Path, level: CompressionLevel) -> Result<EncodedJpeg, String> {
    let image = decode_image_oriented(source)?;
    let gray = matches!(
        image,
        DynamicImage::ImageLuma8(_)
            | DynamicImage::ImageLuma16(_)
            | DynamicImage::ImageLumaA8(_)
            | DynamicImage::ImageLumaA16(_)
    );
    let max_dim = level.max_dimension();
    let quality = level.quality();

    if gray {
        let luma: GrayImage = match &image {
            DynamicImage::ImageLuma8(buf) => buf.clone(),
            DynamicImage::ImageLumaA8(buf) => {
                let mut out = GrayImage::new(buf.width(), buf.height());
                for (x, y, p) in buf.enumerate_pixels() {
                    let a = p.0[1] as u32;
                    let v = ((p.0[0] as u32 * a + 255 * (255 - a)) / 255) as u8;
                    out.put_pixel(x, y, image::Luma([v]));
                }
                out
            }
            other => {
                let rgba: RgbaImage = other.to_rgba8();
                let mut out = GrayImage::new(rgba.width(), rgba.height());
                for (x, y, p) in rgba.enumerate_pixels() {
                    let a = p.0[3] as u32;
                    let l = (0.299 * p.0[0] as f32 + 0.587 * p.0[1] as f32 + 0.114 * p.0[2] as f32) as u32;
                    let v = ((l * a + 255 * (255 - a)) / 255) as u8;
                    out.put_pixel(x, y, image::Luma([v]));
                }
                out
            }
        };
        let luma = downscale_luma(luma, max_dim);
        let (width, height) = luma.dimensions();
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
            .write_image(luma.as_raw(), width, height, image::ExtendedColorType::L8)
            .map_err(|e| format!("Не удалось сжать изображение: {e}"))?;
        Ok(EncodedJpeg {
            bytes,
            width,
            height,
            gray: true,
        })
    } else {
        let rgba = image.to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut rgb = RgbImage::new(w, h);
        for (x, y, p) in rgba.enumerate_pixels() {
            let a = p.0[3] as u32;
            let blend = |c: u8| -> u8 { ((c as u32 * a + 255 * (255 - a)) / 255) as u8 };
            rgb.put_pixel(x, y, Rgb([blend(p.0[0]), blend(p.0[1]), blend(p.0[2])]));
        }
        let rgb = downscale_rgb(rgb, max_dim);
        let (width, height) = rgb.dimensions();
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
            .write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
            .map_err(|e| format!("Не удалось сжать изображение: {e}"))?;
        Ok(EncodedJpeg {
            bytes,
            width,
            height,
            gray: false,
        })
    }
}

fn downscale_luma(image: GrayImage, max_dim: u32) -> GrayImage {
    let (w, h) = image.dimensions();
    let longest = w.max(h);
    if longest <= max_dim || longest == 0 {
        return image;
    }
    let scale = max_dim as f32 / longest as f32;
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&image, nw, nh, FilterType::Lanczos3)
}

fn downscale_rgb(image: RgbImage, max_dim: u32) -> RgbImage {
    let (w, h) = image.dimensions();
    let longest = w.max(h);
    if longest <= max_dim || longest == 0 {
        return image;
    }
    let scale = max_dim as f32 / longest as f32;
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&image, nw, nh, FilterType::Lanczos3)
}

// ---------------------------------------------------------------------------
// Сборка PDF
// ---------------------------------------------------------------------------

const A4_WIDTH: f32 = 595.276;
const A4_HEIGHT: f32 = 841.89;

/// Накопитель страниц: изображения превращаются в страницы A4, готовые PDF вливаются
/// вместе со всеми ресурсами и шрифтами.
pub(crate) struct PdfMerger {
    out: Document,
    next_id: u32,
    pages: Vec<ObjectId>,
}

impl PdfMerger {
    pub(crate) fn new() -> Self {
        Self {
            out: Document::with_version("1.5"),
            next_id: 1,
            pages: Vec::new(),
        }
    }

    /// Добавляет изображение как страницу A4. `fill_a4 = true` — изображение-скан
    /// растягивается на весь лист A4; иначе вписывается с сохранением пропорций.
    pub(crate) fn append_image(&mut self, jpeg: &EncodedJpeg, fill_a4: bool) -> Result<usize, String> {
        let bytes = image_pdf_bytes(jpeg, fill_a4)?;
        self.append_pdf_bytes(&bytes)
    }

    fn append_pdf_file(&mut self, path: &Path) -> Result<usize, String> {
        let bytes = fs::read(path)
            .map_err(|e| format!("Не удалось прочитать «{}»: {e}", file_name_lossy(path)))?;
        self.append_pdf_bytes(&bytes)
    }

    fn append_pdf_bytes(&mut self, bytes: &[u8]) -> Result<usize, String> {
        let mut src = Document::load_mem(bytes).map_err(|e| format!("повреждённый PDF ({e})"))?;
        self.append_document(&mut src)
    }

    fn append_document(&mut self, src: &mut Document) -> Result<usize, String> {
        if src.is_encrypted() {
            src.decrypt("")
                .map_err(|_| "PDF защищён паролем — снимите защиту перед сборкой".to_string())?;
        }
        src.renumber_objects_with(self.next_id);
        let page_ids: Vec<ObjectId> = src.get_pages().values().copied().collect();
        if page_ids.is_empty() {
            return Err("PDF не содержит страниц".into());
        }
        let next = src.max_id.saturating_add(1);
        let objects = std::mem::take(&mut src.objects);
        for (id, object) in objects {
            self.out.objects.insert(id, object);
        }
        self.next_id = next;
        let count = page_ids.len();
        self.pages.extend(page_ids);
        Ok(count)
    }

    pub(crate) fn finish(mut self, title: &str) -> Result<Vec<u8>, String> {
        if self.pages.is_empty() {
            return Err("В документе нет страниц".into());
        }
        let pages_id = (self.next_id, 0);
        self.next_id += 1;
        let catalog_id = (self.next_id, 0);
        self.next_id += 1;
        let info_id = (self.next_id, 0);
        self.next_id += 1;

        for page_id in &self.pages {
            if let Some(Object::Dictionary(dict)) = self.out.objects.get_mut(page_id) {
                dict.set("Parent", pages_id);
                dict.set("Type", "Page");
            }
        }
        let kids: Vec<Object> = self.pages.iter().map(|id| Object::Reference(*id)).collect();
        let pages_dict = dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(kids),
            "Count" => self.pages.len() as i64,
        };
        self.out
            .objects
            .insert(pages_id, Object::Dictionary(pages_dict));
        let catalog = dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        };
        self.out
            .objects
            .insert(catalog_id, Object::Dictionary(catalog));
        let mut info = lopdf::Dictionary::new();
        info.set("Producer", Object::string_literal("ScanToPdf 1.0"));
        info.set("Title", pdf_text_string(title));
        self.out.objects.insert(info_id, Object::Dictionary(info));
        self.out.max_id = self.next_id.saturating_sub(1);
        self.out.trailer.set("Root", catalog_id);
        self.out.trailer.set("Info", info_id);
        self.out.trailer.remove(b"Encrypt");
        self.out.trailer.remove(b"Prev");
        self.out.trailer.remove(b"XRefStm");

        let mut bytes = Vec::new();
        self.out
            .save_to(&mut bytes)
            .map_err(|e| format!("Не удалось сохранить структуру PDF: {e}"))?;
        Ok(bytes)
    }
}

/// Текстовая строка PDF в UTF-16BE (корректно хранит кириллицу).
fn pdf_text_string(text: &str) -> Object {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.extend_from_slice(&[0xFE, 0xFF]);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    Object::String(bytes, lopdf::StringFormat::Hexadecimal)
}

/// Создаёт одностраничный PDF с JPEG-изображением на странице A4 (альбомной при
/// горизонтальном изображении).
///
/// `fill_page = true` (сканы) — изображение занимает весь лист A4, поэтому размер
/// картинки в PDF всегда соответствует отсканированному листу A4. Для обычных
/// изображений с пропорциями, близкими к A4 (в пределах 3 %), лист тоже заполняется
/// целиком; остальные вписываются без обрезки и искажений.
fn image_pdf_bytes(jpeg: &EncodedJpeg, fill_page: bool) -> Result<Vec<u8>, String> {
    let mut doc = Document::with_version("1.5");
    let w = jpeg.width.max(1) as f32;
    let h = jpeg.height.max(1) as f32;
    let landscape = jpeg.width > jpeg.height;
    let (page_w, page_h) = if landscape {
        (A4_HEIGHT, A4_WIDTH)
    } else {
        (A4_WIDTH, A4_HEIGHT)
    };
    let long_ratio = w.max(h) / w.min(h);
    let a4_ratio = A4_HEIGHT / A4_WIDTH;
    let fill = fill_page || (long_ratio / a4_ratio - 1.0).abs() <= 0.03;
    let (draw_w, draw_h, tx, ty) = if fill {
        (page_w, page_h, 0.0, 0.0)
    } else {
        let scale = (page_w / w).min(page_h / h);
        let draw_w = w * scale;
        let draw_h = h * scale;
        (draw_w, draw_h, (page_w - draw_w) / 2.0, (page_h - draw_h) / 2.0)
    };

    let mut image_dict = lopdf::Dictionary::new();
    image_dict.set("Type", "XObject");
    image_dict.set("Subtype", "Image");
    image_dict.set("Width", jpeg.width as i64);
    image_dict.set("Height", jpeg.height as i64);
    image_dict.set("ColorSpace", if jpeg.gray { "DeviceGray" } else { "DeviceRGB" });
    image_dict.set("BitsPerComponent", 8i64);
    image_dict.set("Filter", "DCTDecode");
    let image_stream = Stream::new(image_dict, jpeg.bytes.clone()).with_compression(false);
    let image_id = doc.add_object(image_stream);

    let content = format!(
        "q {page_w:.3} 0 0 {page_h:.3} 0 0 cm 1 1 1 rg 0 0 {page_w:.3} {page_h:.3} re f Q\n\
         q {draw_w:.3} 0 0 {draw_h:.3} {tx:.3} {ty:.3} cm /Im0 Do Q\n"
    );
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()).with_compression(false));

    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let resources = dictionary! {
        "XObject" => dictionary! { "Im0" => image_id },
    };
    let page = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![
            Object::Real(0.0),
            Object::Real(0.0),
            Object::Real(page_w as f64),
            Object::Real(page_h as f64),
        ],
        "Resources" => resources,
        "Contents" => content_id,
    };
    doc.objects.insert(page_id, Object::Dictionary(page));
    let pages = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![Object::Reference(page_id)],
        "Count" => 1i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.max_id = doc.max_id.max(pages_id.0.max(page_id.0));
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)
        .map_err(|e| format!("Не удалось сформировать страницу PDF: {e}"))?;
    Ok(bytes)
}

// ---------------------------------------------------------------------------

#[allow(dead_code)]
fn _read_all(path: &Path) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    File::open(path)?.read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use crate::model::CompressionLevel;
    use std::sync::atomic::AtomicBool;

    fn make_test_image(dir: &Path, name: &str, w: u32, h: u32, color: [u8; 3]) -> PathBuf {
        let path = dir.join(name);
        let mut img = RgbImage::new(w, h);
        for (x, y, p) in img.enumerate_pixels_mut() {
            let v = ((x * 255 / w.max(1)) as u8).wrapping_add((y * 255 / h.max(1)) as u8);
            *p = Rgb([
                color[0].saturating_add(v / 4),
                color[1].saturating_add(v / 4),
                color[2].saturating_add(v / 4),
            ]);
        }
        img.save(&path).unwrap();
        path
    }

    fn entry(id: u64, kind: ItemKind, path: &Path, name: &str) -> ExportEntry {
        ExportEntry {
            id,
            kind,
            source_path: path.to_path_buf(),
            export_name: name.to_string(),
            source_size: fs::metadata(path).map(|m| m.len()).unwrap_or(0),
            modified: None,
        }
    }

    fn request(format: ExportFormat, out: &Path, entries: Vec<ExportEntry>) -> ExportRequest {
        ExportRequest {
            format,
            title: "Отчёт".into(),
            output_dir: out.to_path_buf(),
            compression: CompressionLevel::Medium,
            entries,
        }
    }

    #[test]
    fn jpeg_compression_gets_smaller_with_level() {
        let dir = std::env::temp_dir().join(format!("scantopdf_test_jpeg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let img = make_test_image(&dir, "noise.png", 900, 1200, [120, 30, 70]);
        let low = encode_jpeg_for_export(&img, CompressionLevel::Low).unwrap();
        let high = encode_jpeg_for_export(&img, CompressionLevel::Maximum).unwrap();
        assert!(low.width >= high.width);
        assert!(low.bytes.len() > high.bytes.len());
        assert_eq!(low.width, 900);
        assert_eq!(high.width, 900);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_pdf_is_valid_and_merges_in_order() {
        let dir = std::env::temp_dir().join(format!("scantopdf_test_pdf_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let blue = make_test_image(&dir, "blue.png", 600, 800, [20, 40, 200]);
        let red = make_test_image(&dir, "red.jpg", 900, 600, [200, 30, 30]);
        let mut merge = PdfMerger::new();
        let e1 = encode_jpeg_for_export(&blue, CompressionLevel::Medium).unwrap();
        let e2 = encode_jpeg_for_export(&red, CompressionLevel::Medium).unwrap();
        assert_eq!(merge.append_image(&e1, false).unwrap(), 1);
        assert_eq!(merge.append_image(&e2, false).unwrap(), 1);
        let bytes = merge.finish("Тест").unwrap();
        let doc = Document::load_mem(&bytes).unwrap();
        assert_eq!(doc.get_pages().len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    fn page_info(doc: &Document, page_id: ObjectId) -> (f32, f32, String) {
        let page = doc.get_object(page_id).unwrap().as_dict().unwrap();
        let media = page.get(b"MediaBox").unwrap().as_array().unwrap();
        let width = media[2].as_float().unwrap();
        let height = media[3].as_float().unwrap();
        let contents_id = page.get(b"Contents").unwrap().as_reference().unwrap();
        let stream = doc.get_object(contents_id).unwrap().as_stream().unwrap();
        let content = String::from_utf8_lossy(&stream.content).into_owned();
        (width, height, content)
    }

    fn page_media_box_and_content(bytes: &[u8]) -> (f32, f32, String) {
        let doc = Document::load_mem(bytes).unwrap();
        let page_id = *doc.get_pages().values().next().unwrap();
        page_info(&doc, page_id)
    }

    #[test]
    fn scan_pages_fill_a4_and_regular_images_keep_aspect() {
        let dir = std::env::temp_dir().join(format!("scantopdf_test_a4_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Скан с пропорциями, не совпадающими с A4 (например, драйвер WIA вернул
        // область сканирования чуть шире листа), всё равно должен занять весь лист A4.
        let scan_like = make_test_image(&dir, "scan_like.png", 850, 1100, [235, 235, 230]);
        let scan_jpeg = encode_jpeg_for_export(&scan_like, CompressionLevel::Medium).unwrap();
        let scan_pdf = image_pdf_bytes(&scan_jpeg, true).unwrap();
        let (pw, ph, content) = page_media_box_and_content(&scan_pdf);
        assert!((pw - A4_WIDTH).abs() < 0.01, "width {pw}");
        assert!((ph - A4_HEIGHT).abs() < 0.01, "height {ph}");
        assert!(
            content.contains("q 595.276 0 0 841.890 0.000 0.000 cm /Im0 Do Q"),
            "скан должен занимать весь лист A4: {content}"
        );

        // Обычное фото 3:2 — страница альбомная A4, изображение вписано с сохранением
        // пропорций (без растяжения на весь лист).
        let photo = make_test_image(&dir, "photo.png", 900, 600, [20, 40, 200]);
        let photo_jpeg = encode_jpeg_for_export(&photo, CompressionLevel::Medium).unwrap();
        let photo_pdf = image_pdf_bytes(&photo_jpeg, false).unwrap();
        let (pw, ph, content) = page_media_box_and_content(&photo_pdf);
        assert!((pw - A4_HEIGHT).abs() < 0.01, "width {pw}");
        assert!((ph - A4_WIDTH).abs() < 0.01, "height {ph}");
        assert!(
            !content.contains("841.890 0 0 595.276 0.000 0.000 cm /Im0 Do Q"),
            "фото не должно растягиваться на весь лист: {content}"
        );

        // Изображение с пропорциями A4 (например, готовый скан в JPEG) заполняет лист.
        let a4_image = make_test_image(&dir, "a4.jpg", 1240, 1754, [250, 250, 250]);
        let a4_jpeg = encode_jpeg_for_export(&a4_image, CompressionLevel::Medium).unwrap();
        let a4_pdf = image_pdf_bytes(&a4_jpeg, false).unwrap();
        let (_, _, content) = page_media_box_and_content(&a4_pdf);
        assert!(
            content.contains("q 595.276 0 0 841.890 0.000 0.000 cm /Im0 Do Q"),
            "изображение A4 должно занимать весь лист: {content}"
        );

        // Сквозная проверка экспорта: элемент-скан (даже с не-A4 пропорциями) даёт
        // страницу A4, полностью заполненную изображением; обычное фото — A4 с полями.
        let out = dir.join("out");
        let store = PreparedStore::new();
        let cancel = AtomicBool::new(false);
        let mut noop = |_: u8, _: String| {};
        let entries = vec![
            entry(1, ItemKind::Scan, &scan_like, "Скан_1.jpg"),
            entry(2, ItemKind::Image, &photo, "photo.jpg"),
        ];
        let outcome = run_export(
            &request(ExportFormat::Pdf, &out, entries),
            &store,
            &dir,
            &mut noop,
            &cancel,
        )
        .unwrap();
        let doc = Document::load(&outcome.target).unwrap();
        let page_ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
        assert_eq!(page_ids.len(), 2);
        let (sw, sh, scan_content) = page_info(&doc, page_ids[0]);
        assert!((sw - A4_WIDTH).abs() < 0.01 && (sh - A4_HEIGHT).abs() < 0.01);
        assert!(
            scan_content.contains("q 595.276 0 0 841.890 0.000 0.000 cm /Im0 Do Q"),
            "скан в итоговом PDF должен занимать весь лист A4: {scan_content}"
        );
        let (iw, ih, photo_content) = page_info(&doc, page_ids[1]);
        assert!((iw - A4_HEIGHT).abs() < 0.01 && (ih - A4_WIDTH).abs() < 0.01);
        assert!(
            !photo_content.contains("841.890 0 0 595.276 0.000 0.000 cm /Im0 Do Q"),
            "фото в итоговом PDF не должно растягиваться на весь лист: {photo_content}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_zip_and_pdf_exports_create_expected_files() {
        let dir = std::env::temp_dir().join(format!("scantopdf_test_export_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let img = make_test_image(&dir, "photo.png", 500, 700, [10, 120, 220]);
        let pdf_src = dir.join("doc.pdf");
        {
            let jpeg = encode_jpeg_for_export(&img, CompressionLevel::Low).unwrap();
            let bytes = image_pdf_bytes(&jpeg, false).unwrap();
            fs::write(&pdf_src, bytes).unwrap();
        }
        let out = dir.join("out");
        let store = PreparedStore::new();
        let cancel = AtomicBool::new(false);
        let mut noop = |_: u8, _: String| {};

        let entries = vec![
            entry(1, ItemKind::Scan, &img, "Отчёт_1.jpg"),
            entry(2, ItemKind::Pdf, &pdf_src, "doc.pdf"),
            entry(3, ItemKind::Image, &img, "photo.jpg"),
        ];
        let folder = run_export(&request(ExportFormat::Folder, &out, entries.clone()), &store, &dir, &mut noop, &cancel).unwrap();
        let folder_path = folder.target;
        assert!(folder_path.join("Отчёт_1.jpg").is_file());
        assert!(folder_path.join("doc.pdf").is_file());
        assert!(folder_path.join("photo.jpg").is_file());

        let zip_out = run_export(&request(ExportFormat::Zip, &out, entries.clone()), &store, &dir, &mut noop, &cancel).unwrap();
        assert!(zip_out.target.ends_with("Отчёт.zip"));
        let file = File::open(&zip_out.target).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut names: Vec<String> = (0..archive.len()).map(|i| archive.by_index(i).unwrap().name().to_string()).collect();
        names.sort();
        assert_eq!(names, vec!["doc.pdf", "photo.jpg", "Отчёт_1.jpg"]);

        let pdf_out = run_export(&request(ExportFormat::Pdf, &out, entries), &store, &dir, &mut noop, &cancel).unwrap();
        let doc = Document::load(&pdf_out.target).unwrap();
        assert_eq!(doc.get_pages().len(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_names_are_made_unique() {
        let dir = std::env::temp_dir().join(format!("scantopdf_test_dup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let img1 = make_test_image(&dir, "a.png", 100, 100, [1, 2, 3]);
        let img2 = make_test_image(&dir, "b.png", 100, 100, [4, 5, 6]);
        let out = dir.join("out");
        let store = PreparedStore::new();
        let cancel = AtomicBool::new(false);
        let mut noop = |_: u8, _: String| {};
        let entries = vec![
            entry(1, ItemKind::Scan, &img1, "Отчёт_1.jpg"),
            entry(2, ItemKind::Scan, &img2, "Отчёт_1.jpg"),
        ];
        let outcome = run_export(&request(ExportFormat::Folder, &out, entries), &store, &dir, &mut noop, &cancel).unwrap();
        assert!(outcome.target.join("Отчёт_1.jpg").is_file());
        assert!(outcome.target.join("Отчёт_1_2.jpg").is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
