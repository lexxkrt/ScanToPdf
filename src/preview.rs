use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use image::{DynamicImage, ImageDecoder, ImageReader};
use windows::Data::Pdf::{PdfDocument, PdfPage, PdfPageRenderOptions};
use windows::Graphics::Imaging::BitmapEncoder;
use windows::Storage::StorageFile;
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::HSTRING;

use crate::convert::PreparedStore;
use crate::formats::ItemKind;
use crate::util::file_name_lossy;

/// Готовое изображение для показа в интерфейсе (RGB8).
#[derive(Clone, Debug)]
pub struct PreviewBitmap {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

impl PreviewBitmap {
    pub fn from_dynamic(img: &DynamicImage) -> Self {
        let rgb = img.to_rgb8();
        Self {
            width: rgb.width() as usize,
            height: rgb.height() as usize,
            rgb: rgb.into_raw(),
        }
    }
}

fn ensure_com() {
    // Повторный вызов безопасен: на уже инициализированном потоке вернёт S_FALSE.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// Загружает изображение с учётом EXIF-ориентации.
pub fn decode_image_oriented(path: &Path) -> Result<DynamicImage, String> {
    let file = File::open(path)
        .map_err(|e| format!("Не удалось открыть «{}»: {e}", file_name_lossy(path)))?;
    let reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .map_err(|e| format!("Не удалось определить формат «{}»: {e}", file_name_lossy(path)))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("Формат «{}» не поддерживается: {e}", file_name_lossy(path)))?;
    let orientation = decoder
        .orientation()
        .map_err(|e| format!("Не удалось прочитать ориентацию изображения: {e}"))?;
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|e| format!("Не удалось декодировать «{}»: {e}", file_name_lossy(path)))?;
    image.apply_orientation(orientation);
    Ok(image)
}

/// Уменьшает изображение так, чтобы его большая сторона не превышала `max_side`.
pub fn fit_preview(image: DynamicImage, max_side: u32) -> DynamicImage {
    let (w, h) = (image.width(), image.height());
    let longest = w.max(h);
    if longest <= max_side || longest == 0 {
        return image;
    }
    let scale = max_side as f32 / longest as f32;
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    image.resize_exact(nw, nh, image::imageops::FilterType::CatmullRom)
}

/// Абсолютный путь без verbatim-префикса `\\?\`: WinRT `StorageFile` не принимает такой путь.
fn winrt_path(path: &Path) -> std::path::PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = abs.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        std::path::PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(rest)
    } else {
        abs
    }
}

/// Рендерит страницу PDF в RGB-растёр через встроенный в Windows движок Windows.Data.Pdf.
pub fn render_pdf_page(pdf_path: &Path, page_index: usize, target_width: u32) -> Result<PreviewBitmap, String> {
    let abs = winrt_path(pdf_path);
    render_pdf_page_inner(&abs, page_index, target_width).map_err(|e| {
        format!(
            "Не удалось отобразить страницу PDF «{}»: {e}",
            file_name_lossy(pdf_path)
        )
    })
}

fn render_pdf_page_inner(pdf_path: &Path, page_index: usize, target_width: u32) -> Result<PreviewBitmap, windows::core::Error> {
    ensure_com();
    let path_h = HSTRING::from(pdf_path.to_string_lossy().as_ref());
    let file = pollster::block_on(StorageFile::GetFileFromPathAsync(&path_h)?.into_future())?;
    let doc = pollster::block_on(PdfDocument::LoadFromFileAsync(&file)?.into_future())?;
    let count = doc.PageCount()? as usize;
    if page_index >= count {
        return Err(windows::core::Error::new(
            windows::Win32::Foundation::E_INVALIDARG,
            format!("страница {} отсутствует (всего {count})", page_index + 1),
        ));
    }
    let page = doc.GetPage(page_index as u32)?;
    let size = page.Size()?;
    let max_dim: u32 = 4096;
    let target_w = target_width.clamp(48, max_dim);
    let mut target_h = if size.Width > 0.0 {
        ((target_w as f32) * (size.Height / size.Width)).round() as u32
    } else {
        target_w
    };
    if target_h == 0 {
        target_h = 1;
    }
    if target_h > max_dim * 2 {
        target_h = max_dim * 2;
    }
    let bitmap = render_page_to_bitmap(&page, target_w, target_h)?;
    let _ = page.Close();
    Ok(bitmap)
}

/// Рендерит страницу PDF с разрешением `dpi` (например, 300 DPI — для разбора PDF
/// на отдельные JPG-страницы). Размеры страницы берутся из её физического размера.
pub fn render_pdf_page_at_dpi(
    pdf_path: &Path,
    page_index: usize,
    dpi: u32,
) -> Result<PreviewBitmap, String> {
    let abs = winrt_path(pdf_path);
    render_pdf_page_dpi_inner(&abs, page_index, dpi).map_err(|e| {
        format!(
            "Не удалось отобразить страницу PDF «{}»: {e}",
            file_name_lossy(pdf_path)
        )
    })
}

fn render_pdf_page_dpi_inner(
    pdf_path: &Path,
    page_index: usize,
    dpi: u32,
) -> Result<PreviewBitmap, windows::core::Error> {
    ensure_com();
    let path_h = HSTRING::from(pdf_path.to_string_lossy().as_ref());
    let file = pollster::block_on(StorageFile::GetFileFromPathAsync(&path_h)?.into_future())?;
    let doc = pollster::block_on(PdfDocument::LoadFromFileAsync(&file)?.into_future())?;
    let count = doc.PageCount()? as usize;
    if page_index >= count {
        return Err(windows::core::Error::new(
            windows::Win32::Foundation::E_INVALIDARG,
            format!("страница {} отсутствует (всего {count})", page_index + 1),
        ));
    }
    let page = doc.GetPage(page_index as u32)?;
    let size = page.Size()?;
    let scale = dpi.clamp(72, 600) as f32 / 96.0;
    let max_dim: f32 = 4096.0;
    let mut w = (size.Width * scale).round().max(1.0);
    let mut h = (size.Height * scale).round().max(1.0);
    let longest = w.max(h);
    if longest > max_dim {
        let k = max_dim / longest;
        w *= k;
        h *= k;
    }
    let target_w = (w.round() as u32).clamp(48, 4096);
    let target_h = (h.round() as u32).clamp(48, 4096);
    let bitmap = render_page_to_bitmap(&page, target_w, target_h)?;
    let _ = page.Close();
    Ok(bitmap)
}

fn render_page_to_bitmap(
    page: &PdfPage,
    target_w: u32,
    target_h: u32,
) -> Result<PreviewBitmap, windows::core::Error> {
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth(target_w)?;
    options.SetDestinationHeight(target_h)?;
    options.SetBitmapEncoderId(BitmapEncoder::PngEncoderId()?)?;
    let stream = InMemoryRandomAccessStream::new()?;
    pollster::block_on(page.RenderWithOptionsToStreamAsync(&stream, &options)?.into_future())?;
    let len = stream.Size()?;
    if len == 0 || len > 256 * 1024 * 1024 {
        return Err(windows::core::Error::new(
            windows::Win32::Foundation::E_FAIL,
            "движок PDF вернул пустое изображение",
        ));
    }
    let input = stream.GetInputStreamAt(0)?;
    let reader = DataReader::CreateDataReader(&input)?;
    pollster::block_on(reader.LoadAsync(len as u32)?.into_future())?;
    let mut buffer = vec![0u8; len as usize];
    reader.ReadBytes(&mut buffer)?;
    let _ = reader.Close();
    let image = image::load_from_memory(&buffer).map_err(|e| {
        windows::core::Error::new(
            windows::Win32::Foundation::E_FAIL,
            format!("не удалось декодировать отрисовку страницы: {e}"),
        )
    })?;
    Ok(PreviewBitmap::from_dynamic(&image))
}

/// Количество страниц PDF через Windows.Data.Pdf (запасной путь, если lopdf не смог прочитать файл).
#[allow(dead_code)]
pub fn winrt_pdf_page_count(pdf_path: &Path) -> Result<usize, String> {
    ensure_com();
    let abs = winrt_path(pdf_path);
    let path_h = HSTRING::from(abs.to_string_lossy().as_ref());
    let result = (|| -> Result<usize, windows::core::Error> {
        let file = pollster::block_on(StorageFile::GetFileFromPathAsync(&path_h)?.into_future())?;
        let doc = pollster::block_on(PdfDocument::LoadFromFileAsync(&file)?.into_future())?;
        Ok(doc.PageCount()? as usize)
    })();
    result.map_err(|e| format!("Не удалось открыть PDF «{}»: {e}", file_name_lossy(pdf_path)))
}

/// Универсальная загрузка превью/миниатюры для любого типа элемента списка.
pub fn load_bitmap(
    item_id: u64,
    kind: ItemKind,
    source_path: &Path,
    page_index: usize,
    max_width: u32,
    prepared: &PreparedStore,
    converted_dir: &Path,
) -> Result<PreviewBitmap, String> {
    match kind {
        ItemKind::Image | ItemKind::Scan => {
            let image = decode_image_oriented(source_path)?;
            let preview = fit_preview(image, max_width);
            Ok(PreviewBitmap::from_dynamic(&preview))
        }
        ItemKind::Pdf => render_pdf_page(source_path, page_index, max_width),
        ItemKind::Word => {
            let prepared_pdf = prepared.ensure_word_pdf(item_id, source_path, converted_dir)?;
            if page_index >= prepared_pdf.pages {
                return Err(format!("В документе только страниц: {}", prepared_pdf.pages));
            }
            render_pdf_page(&prepared_pdf.pdf_path, page_index, max_width)
        }
    }
}

/// Миниатюра для списка файлов (первая страница/само изображение).
pub fn load_thumbnail(
    item_id: u64,
    kind: ItemKind,
    source_path: &Path,
    prepared: &PreparedStore,
    converted_dir: &Path,
) -> Result<PreviewBitmap, String> {
    load_bitmap(item_id, kind, source_path, 0, 220, prepared, converted_dir)
}

