//! Встроенный запасной конвертер DOCX → PDF.
//!
//! Используется только если ни LibreOffice, ни Microsoft Word недоступны.
//! Извлекает текст из `word/document.xml`, переносит его по строкам и рисует
//! страницы A4 шрифтами Segoe UI, после чего собирает PDF из JPEG-страниц.

use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::Path;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};
use image::{Rgb, RgbImage};
use quick_xml::Reader;
use quick_xml::events::Event;
use zip::ZipArchive;

use crate::export::{EncodedJpeg, PdfMerger};
use crate::util::{file_name_lossy, sanitize_filename, write_atomic};

const PAGE_W: u32 = 1240; // A4 при 150 DPI
const PAGE_H: u32 = 1754;
const MARGIN_X: f32 = 96.0;
const MARGIN_Y: f32 = 92.0;
const DEFAULT_HALF_POINTS: u16 = 22; // 11 pt

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RunStyle {
    bold: bool,
    italic: bool,
    half_points: u16,
}

impl RunStyle {
    fn px(self) -> f32 {
        let hp = if self.half_points == 0 {
            DEFAULT_HALF_POINTS
        } else {
            self.half_points
        };
        // 150 DPI / 72 pt ≈ 2.0833 пикселя на пункт; размер в XML — половина пункта.
        (hp as f32 * 0.5 * 150.0 / 72.0).clamp(12.0, 144.0)
    }
}

#[derive(Clone, Debug)]
struct Run {
    text: String,
    style: RunStyle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug)]
struct Paragraph {
    runs: Vec<Run>,
    align: Align,
    page_break_before: bool,
}

struct DocxReader {
    paragraphs: Vec<Paragraph>,
    current: Option<Paragraph>,
    run: Option<Run>,
    in_rpr: bool,
    in_ppr: bool,
    in_text: bool,
    pending_break: bool,
    default_size: u16,
}

impl DocxReader {
    fn new() -> Self {
        Self {
            paragraphs: Vec::new(),
            current: None,
            run: None,
            in_rpr: false,
            in_ppr: false,
            in_text: false,
            pending_break: false,
            default_size: DEFAULT_HALF_POINTS,
        }
    }

    fn base_style(&self) -> RunStyle {
        RunStyle {
            bold: false,
            italic: false,
            half_points: self.default_size,
        }
    }

    fn ensure_paragraph(&mut self) -> &mut Paragraph {
        self.current.get_or_insert_with(|| Paragraph {
            runs: Vec::new(),
            align: Align::Left,
            page_break_before: std::mem::take(&mut self.pending_break),
        })
    }

    fn finish_paragraph(&mut self) {
        self.in_text = false;
        self.finish_run();
        if let Some(para) = self.current.take() {
            self.paragraphs.push(para);
        }
        self.in_rpr = false;
        self.in_ppr = false;
    }

    fn finish_run(&mut self) {
        self.in_text = false;
        if let Some(run) = self.run.take() {
            if !run.text.is_empty() {
                self.ensure_paragraph().runs.push(run);
            }
        }
    }

    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let base = self.base_style();
        let run = self.run.get_or_insert_with(|| Run {
            text: String::new(),
            style: base,
        });
        run.text.push_str(text);
    }
}

pub fn convert_docx_to_pdf(source: &Path, output_pdf: &Path, _work_root: &Path) -> Result<(), String> {
    let paragraphs = parse_docx(source)?;
    if paragraphs.is_empty() {
        return Err("документ не содержит текста".into());
    }
    let fonts = Fonts::load()?;
    let pages = layout_pages(&paragraphs, &fonts)?;
    if pages.is_empty() {
        return Err("не удалось разместить текст на страницах".into());
    }
    let mut merger = PdfMerger::new();
    for (index, page) in pages.into_iter().enumerate() {
        let mut jpeg_bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg_bytes, 86)
            .encode_image(&page)
            .map_err(|e| format!("не удалось сжать страницу {}: {e}", index + 1))?;
        let (width, height) = page.dimensions();
        // Страницы встроенного рендерера уже свёрстаны под лист A4 — заполняем его целиком.
        merger.append_image(
            &EncodedJpeg {
                bytes: jpeg_bytes,
                width,
                height,
                gray: false,
            },
            true,
        )?;
    }
    let title = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Документ".into());
    let bytes = merger.finish(&sanitize_filename(&title))?;
    write_atomic(output_pdf, &bytes).map_err(|e| format!("не удалось сохранить PDF: {e}"))
}

fn parse_docx(source: &Path) -> Result<Vec<Paragraph>, String> {
    let file = File::open(source).map_err(|e| format!("не удалось открыть «{}»: {e}", file_name_lossy(source)))?;
    let mut archive = ZipArchive::new(BufReader::new(file))
        .map_err(|e| format!("файл не является корректным DOCX: {e}"))?;
    let mut xml = String::new();
    {
        let entry = archive
            .by_name("word/document.xml")
            .map_err(|_| "в DOCX отсутствует word/document.xml".to_string())?;
        let mut reader = BufReader::new(entry);
        reader
            .read_to_string(&mut xml)
            .map_err(|e| format!("не удалось прочитать текст документа: {e}"))?;
    }
    parse_document_xml(&xml)
}

fn parse_document_xml(xml: &str) -> Result<Vec<Paragraph>, String> {
    let mut state = DocxReader::new();
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.name();
                match name.as_ref() {
                    b"w:p" => {
                        state.finish_paragraph();
                        state.ensure_paragraph();
                    }
                    b"w:pPr" => state.in_ppr = true,
                    b"w:r" => {
                        state.finish_run();
                        state.run = Some(Run {
                            text: String::new(),
                            style: state.base_style(),
                        });
                    }
                    b"w:rPr" => state.in_rpr = true,
                    b"w:t" => state.in_text = true,
                    _ => {}
                }
                // Некоторые свойства задаются пустыми элементами внутри pPr/rPr.
                apply_property(&e, &mut state);
            }
            Ok(Event::Empty(e)) => {
                let name = e.name();
                match name.as_ref() {
                    b"w:br" | b"w:cr" => {
                        let is_page = attr_value(&e, b"w:type").as_deref() == Some("page");
                        if is_page {
                            state.finish_paragraph();
                            state.pending_break = true;
                        } else {
                            state.push_text("\n");
                        }
                    }
                    b"w:tab" => state.push_text("\t"),
                    b"w:r" => {}
                    _ => apply_property(&e, &mut state),
                }
            }
            Ok(Event::Text(text)) => {
                if state.in_text {
                    let decoded = text
                        .unescape()
                        .map_err(|e| format!("некорректный XML документа: {e}"))?;
                    state.push_text(&decoded);
                }
            }
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"w:t" => state.in_text = false,
                b"w:rPr" => state.in_rpr = false,
                b"w:pPr" => state.in_ppr = false,
                b"w:r" => state.finish_run(),
                b"w:p" => state.finish_paragraph(),
                _ => {}
            },
            Ok(Event::CData(data)) => {
                if state.in_text {
                    let decoded = String::from_utf8_lossy(data.as_ref()).into_owned();
                    state.push_text(&decoded);
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("не удалось разобрать документ: {e}")),
            _ => {}
        }
        buf.clear();
    }
    state.finish_paragraph();
    Ok(state.paragraphs)
}

fn apply_property(e: &quick_xml::events::BytesStart<'_>, state: &mut DocxReader) {
    let name = e.name();
    let val = attr_value(e, b"w:val");
    let truthy = || !matches!(val.as_deref(), Some("0") | Some("false") | Some("off"));
    match name.as_ref() {
        b"w:b" if state.in_rpr => {
            if let Some(run) = state.run.as_mut() {
                run.style.bold = truthy();
            }
        }
        b"w:i" if state.in_rpr => {
            if let Some(run) = state.run.as_mut() {
                run.style.italic = truthy();
            }
        }
        b"w:sz" if state.in_rpr => {
            if let (Some(run), Some(value)) = (state.run.as_mut(), val.as_deref()) {
                if let Ok(size) = value.parse::<u16>() {
                    if size > 0 {
                        run.style.half_points = size;
                    }
                }
            }
        }
        b"w:jc" if state.in_ppr => {
            if let Some(para) = state.current.as_mut() {
                para.align = match val.as_deref() {
                    Some("center") => Align::Center,
                    Some("right") | Some("end") => Align::Right,
                    _ => Align::Left,
                };
            }
        }
        b"w:pageBreakBefore" if state.in_ppr => {
            if let Some(para) = state.current.as_mut() {
                para.page_break_before = truthy();
            }
        }
        b"w:br" if name.as_ref() == b"w:br" => {
            // w:br внутри w:r (Start-вариант, если встретился не как Empty).
            if attr_value(e, b"w:type").as_deref() == Some("page") {
                state.finish_paragraph();
                state.pending_break = true;
            } else {
                state.push_text("\n");
            }
        }
        _ => {}
    }
}

fn attr_value(e: &quick_xml::events::BytesStart<'_>, key: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            return Some(String::from_utf8_lossy(attr.value.as_ref()).into_owned());
        }
    }
    None
}

struct Fonts {
    regular: FontArc,
    bold: FontArc,
    italic: FontArc,
    bold_italic: FontArc,
}

impl Fonts {
    fn load() -> Result<Self, String> {
        let dir = std::env::var_os("WINDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("C:\\Windows"))
            .join("Fonts");
        let read = |names: &[&str]| -> Option<FontArc> {
            for name in names {
                let path = dir.join(name);
                if let Ok(bytes) = fs::read(&path) {
                    if let Ok(font) = FontArc::try_from_vec(bytes) {
                        return Some(font);
                    }
                }
            }
            None
        };
        let regular = read(&["segoeui.ttf", "arial.ttf", "tahoma.ttf", "calibri.ttf"])
            .ok_or_else(|| "не найден шрифт Segoe UI для отрисовки документа".to_string())?;
        let bold = read(&["segoeuib.ttf", "arialbd.ttf"]).unwrap_or_else(|| regular.clone());
        let italic = read(&["segoeuii.ttf", "ariali.ttf"]).unwrap_or_else(|| regular.clone());
        let bold_italic = read(&["segoeuiz.ttf", "arialbi.ttf"]).unwrap_or_else(|| bold.clone());
        Ok(Self {
            regular,
            bold,
            italic,
            bold_italic,
        })
    }

    fn pick(&self, style: RunStyle) -> &FontArc {
        match (style.bold, style.italic) {
            (true, true) => &self.bold_italic,
            (true, false) => &self.bold,
            (false, true) => &self.italic,
            (false, false) => &self.regular,
        }
    }

    fn measure(&self, text: &str, style: RunStyle) -> f32 {
        let font = self.pick(style);
        let scaled = font.as_scaled(PxScale::from(style.px()));
        text.chars()
            .map(|ch| {
                let id = font.glyph_id(ch);
                if id.0 == 0 && !ch.is_whitespace() {
                    scaled.h_advance(font.glyph_id('?'))
                } else {
                    scaled.h_advance(id)
                }
            })
            .sum()
    }
}

#[derive(Clone, Debug)]
struct Fragment {
    text: String,
    style: RunStyle,
    x: f32,
}

#[derive(Clone, Debug)]
struct Line {
    fragments: Vec<Fragment>,
    width: f32,
    height: f32,
    ascent: f32,
    align: Align,
}

impl Line {
    fn new(align: Align) -> Self {
        Self {
            fragments: Vec::new(),
            width: 0.0,
            height: 0.0,
            ascent: 0.0,
            align,
        }
    }

    fn push(&mut self, text: String, style: RunStyle, width: f32, ascent: f32) {
        self.fragments.push(Fragment {
            text,
            style,
            x: self.width,
        });
        self.width += width;
        self.ascent = self.ascent.max(ascent);
        self.height = self.height.max(style.px() * 1.36);
    }

    fn is_empty(&self) -> bool {
        self.fragments.is_empty()
    }
}

fn layout_pages(paragraphs: &[Paragraph], fonts: &Fonts) -> Result<Vec<RgbImage>, String> {
    let max_text_width = PAGE_W as f32 - MARGIN_X * 2.0;
    let max_text_height = PAGE_H as f32 - MARGIN_Y * 2.0;
    let base_style = RunStyle {
        bold: false,
        italic: false,
        half_points: DEFAULT_HALF_POINTS,
    };
    let ascent_of = |fonts: &Fonts, style: RunStyle| fonts.pick(style).as_scaled(PxScale::from(style.px())).ascent();
    let space_w = fonts.measure(" ", base_style);
    let bullet_indent = 0.0_f32;

    let mut pages: Vec<RgbImage> = Vec::new();
    let mut page = RgbImage::from_pixel(PAGE_W, PAGE_H, Rgb([255, 255, 255]));
    let mut y = MARGIN_Y;
    let mut page_has_content = false;

    let new_page = |pages: &mut Vec<RgbImage>, page: &mut RgbImage, y: &mut f32, has: &mut bool| {
        pages.push(std::mem::replace(page, RgbImage::from_pixel(PAGE_W, PAGE_H, Rgb([255, 255, 255]))));
        *y = MARGIN_Y;
        *has = false;
    };

    for para in paragraphs {
        if para.page_break_before && page_has_content {
            new_page(&mut pages, &mut page, &mut y, &mut page_has_content);
        }
        if para.runs.is_empty() {
            // Пустой абзац — пустая строка.
            let h = base_style.px() * 0.9;
            if y + h > MARGIN_Y + max_text_height {
                new_page(&mut pages, &mut page, &mut y, &mut page_has_content);
            }
            y += h;
            page_has_content = true;
            continue;
        }

        // Разбиваем абзац на слова/пробелы/переводы строк с сохранением стиля.
        enum Token {
            Word(String, RunStyle, f32),
            Space(f32),
            Newline,
        }
        let mut tokens: Vec<Token> = Vec::new();
        for run in &para.runs {
            let style = run.style;
            let mut word = String::new();
            let flush_word = |word: &mut String, tokens: &mut Vec<Token>| {
                if !word.is_empty() {
                    let w = fonts.measure(word, style);
                    tokens.push(Token::Word(std::mem::take(word), style, w));
                }
            };
            for ch in run.text.chars() {
                match ch {
                    '\n' => {
                        flush_word(&mut word, &mut tokens);
                        tokens.push(Token::Newline);
                    }
                    '\r' => {}
                    '\t' => {
                        flush_word(&mut word, &mut tokens);
                        for _ in 0..4 {
                            tokens.push(Token::Space(space_w));
                        }
                    }
                    ' ' | '\u{00A0}' => {
                        flush_word(&mut word, &mut tokens);
                        tokens.push(Token::Space(space_w));
                    }
                    _ => word.push(ch),
                }
            }
            flush_word(&mut word, &mut tokens);
        }

        let mut lines: Vec<Line> = Vec::new();
        let mut line = Line::new(para.align);
        let mut pending_space: Option<f32> = None;

        let push_line = |lines: &mut Vec<Line>, line: &mut Line| {
            let finished = std::mem::replace(line, Line::new(para.align));
            lines.push(finished);
        };

        for token in tokens {
            match token {
                Token::Newline => {
                    pending_space = None;
                    push_line(&mut lines, &mut line);
                }
                Token::Space(w) => {
                    if !line.is_empty() {
                        pending_space = Some(pending_space.unwrap_or(0.0).max(w));
                    }
                }
                Token::Word(text, style, width) => {
                    let extra = pending_space.take().unwrap_or(0.0);
                    let asc = ascent_of(fonts, style);
                    if line.width + extra + width <= max_text_width {
                        if extra > 0.0 {
                            line.push(" ".into(), style, extra, asc);
                        }
                        line.push(text, style, width, asc);
                    } else if !line.is_empty() && width <= max_text_width {
                        push_line(&mut lines, &mut line);
                        line.push(text, style, width, asc);
                    } else {
                        // Слишком длинное слово — переносим посимвольно.
                        let mut chunk = String::new();
                        let mut chunk_w = 0.0;
                        for ch in text.chars() {
                            let mut tmp = [0u8; 4];
                            let s = ch.encode_utf8(&mut tmp);
                            let cw = fonts.measure(s, style);
                            if line.width + chunk_w + cw > max_text_width && (!line.is_empty() || !chunk.is_empty()) {
                                if !chunk.is_empty() {
                                    line.push(std::mem::take(&mut chunk), style, chunk_w, asc);
                                    chunk_w = 0.0;
                                }
                                push_line(&mut lines, &mut line);
                            }
                            chunk.push(ch);
                            chunk_w += cw;
                        }
                        if !chunk.is_empty() {
                            line.push(chunk, style, chunk_w, asc);
                        }
                    }
                }
            }
        }
        // Завершаем последнюю строку абзаца (даже пустую, если были только пробелы).
        if !line.is_empty() || lines.is_empty() {
            lines.push(line);
        }
        let _ = bullet_indent;

        for line in lines {
            let h = line.height.max(base_style.px() * 1.2);
            if y + h > MARGIN_Y + max_text_height && page_has_content {
                new_page(&mut pages, &mut page, &mut y, &mut page_has_content);
            }
            if !line.is_empty() {
                let offset = match line.align {
                    Align::Left => 0.0,
                    Align::Center => ((max_text_width - line.width) * 0.5).max(0.0),
                    Align::Right => (max_text_width - line.width).max(0.0),
                };
                let baseline = y + line.ascent.max(1.0) + (h - line.ascent).max(0.0) * 0.28;
                for frag in &line.fragments {
                    draw_text(
                        &mut page,
                        fonts,
                        &frag.text,
                        frag.style,
                        MARGIN_X + offset + frag.x,
                        baseline,
                    );
                }
                page_has_content = true;
            }
            y += h;
        }
    }

    // Всегда отдаём хотя бы одну страницу; последнюю пустую страницу не добавляем.
    if page_has_content || pages.is_empty() {
        pages.push(page);
    }
    Ok(pages)
}

fn draw_text(image: &mut RgbImage, fonts: &Fonts, text: &str, style: RunStyle, x: f32, baseline: f32) {
    let font = fonts.pick(style);
    let scale = PxScale::from(style.px());
    let scaled = font.as_scaled(scale);
    let mut cursor = x;
    let ink = Rgb([24u8, 28, 36]);
    let (img_w, img_h) = image.dimensions();
    for ch in text.chars() {
        let mut id = font.glyph_id(ch);
        if id.0 == 0 && !ch.is_whitespace() {
            id = font.glyph_id('?');
        }
        let advance = scaled.h_advance(id);
        if ch.is_whitespace() {
            cursor += advance;
            continue;
        }
        let glyph = id.with_scale_and_position(scale, point(cursor, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            let ox = bounds.min.x as i32;
            let oy = bounds.min.y as i32;
            outlined.draw(|gx, gy, coverage| {
                let px = ox + gx as i32;
                let py = oy + gy as i32;
                if px < 0 || py < 0 || px >= img_w as i32 || py >= img_h as i32 {
                    return;
                }
                let a = coverage.clamp(0.0, 1.0);
                if a <= 0.0 {
                    return;
                }
                let p = image.get_pixel_mut(px as u32, py as u32);
                for c in 0..3 {
                    let bg = p.0[c] as f32;
                    p.0[c] = (bg + (ink.0[c] as f32 - bg) * a).round().clamp(0.0, 255.0) as u8;
                }
            });
        }
        cursor += advance;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn write_minimal_docx(path: &Path, body_xml: &str) {
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("word/document.xml", opts).unwrap();
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body_xml}</w:body></w:document>"#
        );
        zip.write_all(xml.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn parses_paragraphs_runs_and_properties() {
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
            <w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t>Привет, </w:t></w:r><w:r><w:rPr><w:b/><w:sz w:val="32"/></w:rPr><w:t>мир!</w:t></w:r></w:p>
            <w:p><w:r><w:t xml:space="preserve">Вторая строка</w:t></w:r></w:p>
        </w:body></w:document>"#;
        let paragraphs = parse_document_xml(xml).unwrap();
        assert_eq!(paragraphs.len(), 2);
        assert_eq!(paragraphs[0].align, Align::Center);
        assert_eq!(paragraphs[0].runs.len(), 2);
        assert_eq!(paragraphs[0].runs[0].text, "Привет, ");
        assert!(paragraphs[0].runs[1].style.bold);
        assert_eq!(paragraphs[0].runs[1].style.half_points, 32);
        assert_eq!(paragraphs[1].runs[0].text, "Вторая строка");
    }

    #[test]
    fn docx_fallback_produces_valid_pdf() {
        let dir = std::env::temp_dir().join(format!("scantopdf_docx_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let docx = dir.join("тест.docx");
        let body = r#"<w:p><w:r><w:t>Первый абзац с кириллицей и латиницей. </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>Жирный текст.</w:t></w:r></w:p>
            <w:p><w:r><w:br w:type="page"/></w:r><w:r><w:t>Вторая страница документа.</w:t></w:r></w:p>"#;
        write_minimal_docx(&docx, body);
        let pdf = dir.join("out.pdf");
        convert_docx_to_pdf(&docx, &pdf, &dir).unwrap();
        let doc = lopdf::Document::load(&pdf).unwrap();
        assert_eq!(doc.get_pages().len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
