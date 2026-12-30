//! Автоматическая обработка сканов и изображений:
//! - выравнивание наклона документа (deskew) с сохранением размера листа и полей;
//! - осветление серого фона бумаги до белого (выравнивание уровней по каналам).

use std::path::Path;

use image::imageops::FilterType;
use image::{ImageEncoder, Rgb, RgbImage};

use crate::preview::decode_image_oriented;
use crate::util::write_atomic;

/// Максимальный обнаруживаемый наклон, градусы.
const MAX_SKEW_DEG: f32 = 12.0;
/// Наклоны меньше этого порога считаются отсутствующими.
const MIN_SKEW_DEG: f32 = 0.08;
/// Качество JPEG для промежуточных обработанных файлов сессии.
const EDIT_JPEG_QUALITY: u8 = 93;
/// Максимальная сторона изображения для анализа наклона.
const ANALYSIS_MAX_SIDE: u32 = 720;
/// Сколько тёмных точек анализируем (остальные прореживаются).
const MAX_ANALYSIS_POINTS: usize = 40_000;

#[derive(Clone, Debug)]
pub struct DeskewOutcome {
    pub width: u32,
    pub height: u32,
    /// Применённый поворот по часовой стрелке, градусы (0, если наклон не найден).
    pub angle_deg: f32,
    /// false — изображение уже ровное, результирующий файл не создавался.
    pub changed: bool,
}

#[derive(Clone, Debug)]
pub struct WhitenOutcome {
    pub width: u32,
    pub height: u32,
    /// Оценённый цвет фона до обработки.
    #[allow(dead_code)]
    pub background_before: [u8; 3],
    /// false — фон уже белый (или изображение слишком тёмное), файл не создавался.
    pub changed: bool,
}

#[derive(Clone, Debug)]
pub struct ShiftOutcome {
    pub width: u32,
    pub height: u32,
    /// Выполненный сдвиг в пикселях: > 0 — вправо, < 0 — влево.
    pub shift_px: i32,
    pub changed: bool,
}

/// Шаг ручного сдвига по горизонтали: ~2 % ширины изображения (не меньше 8 px).
pub fn shift_step_px(width: u32) -> i32 {
    ((width as f32 * 0.02).round() as i32).max(8)
}

/// Сдвигает изображение по горизонтали на один шаг в направлении `direction`
/// (-1 — влево, +1 — вправо), но только в пределах пустых (белых) полей:
/// срезается лишь пустое поле с той стороны, куда уходит картинка, содержимое
/// страницы не обрезается. Если пустого поля меньше шага, сдвиг выполняется
/// на остаток поля; если поля нет совсем — файл не создаётся (`changed = false`).
/// Освободившаяся полоса заполняется цветом бумаги, размер листа не меняется.
pub fn shift_horizontal_file(
    source: &Path,
    dest: &Path,
    direction: i32,
) -> Result<ShiftOutcome, String> {
    let rgb = decode_image_oriented(source)?.to_rgb8();
    let (width, height) = rgb.dimensions();
    let dir = direction.signum();
    if dir == 0 || width == 0 || height == 0 {
        return Ok(ShiftOutcome {
            width,
            height,
            shift_px: 0,
            changed: false,
        });
    }
    let fill = estimate_background_rgb(&rgb);
    let (left_blank, right_blank) = blank_margin_columns(&rgb, fill);
    let available = if dir < 0 { left_blank } else { right_blank } as i32;
    let dx = dir * shift_step_px(width).min(available);
    if dx == 0 {
        return Ok(ShiftOutcome {
            width,
            height,
            shift_px: 0,
            changed: false,
        });
    }
    let shifted = shift_rgb_horizontal(&rgb, dx, fill);
    save_jpeg(&shifted, dest)?;
    Ok(ShiftOutcome {
        width,
        height,
        shift_px: dx,
        changed: true,
    })
}

/// Количество пустых (без «чернил») столбцов у левого и правого краёв изображения.
///
/// Пустым считается столбец, в котором нет пикселей, заметно отличающихся от цвета
/// бумаги (темнее или другого оттенка). Единичные пылинки/шум не считаются содержимым.
fn blank_margin_columns(rgb: &RgbImage, bg: [u8; 3]) -> (u32, u32) {
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return (0, 0);
    }
    let raw = rgb.as_raw();
    let row_bytes = w as usize * 3;
    let hu = h as usize;
    let bg_luma = (77 * bg[0] as i32 + 150 * bg[1] as i32 + 29 * bg[2] as i32) >> 8;
    // Допуск на шум: в высоких сканах несколько «чернильных» пикселей на столбец —
    // это ещё не содержимое, а пылинка.
    let min_ink_per_col = (h / 1500).max(1);
    let column_has_ink = |x: usize| -> bool {
        let mut ink = 0u32;
        for y in 0..hu {
            let i = y * row_bytes + x * 3;
            let r = raw[i] as i32;
            let g = raw[i + 1] as i32;
            let b = raw[i + 2] as i32;
            let luma = (77 * r + 150 * g + 29 * b) >> 8;
            let color_diff = (r - bg[0] as i32)
                .abs()
                .max((g - bg[1] as i32).abs())
                .max((b - bg[2] as i32).abs());
            let is_ink = luma + 38 < bg_luma || color_diff > 45;
            if is_ink {
                ink += 1;
                if ink >= min_ink_per_col {
                    return true;
                }
            }
        }
        false
    };
    let mut left = 0u32;
    while (left as usize) < w as usize && !column_has_ink(left as usize) {
        left += 1;
    }
    let mut right = 0u32;
    while (right as usize) < w as usize && !column_has_ink((w - 1 - right) as usize) {
        right += 1;
    }
    (left, right)
}

/// Сдвигает пиксели по горизонтали на `dx` (вправо при dx > 0, влево при dx < 0).
/// Освободившаяся полоса заполняется цветом `fill`.
fn shift_rgb_horizontal(src: &RgbImage, dx: i32, fill: [u8; 3]) -> RgbImage {
    let (w, h) = src.dimensions();
    let mut out = RgbImage::from_pixel(w, h, Rgb(fill));
    let w_us = w as usize;
    let dx_abs = dx.unsigned_abs() as usize;
    if dx == 0 || w_us == 0 || h == 0 || dx_abs >= w_us {
        return out;
    }
    let src_raw = src.as_raw();
    let out_raw = out.as_mut();
    let row_bytes = w_us * 3;
    let copy_bytes = (w_us - dx_abs) * 3;
    for y in 0..h as usize {
        let row = y * row_bytes;
        if dx > 0 {
            let src_start = row;
            let dst_start = row + dx_abs * 3;
            out_raw[dst_start..dst_start + copy_bytes]
                .copy_from_slice(&src_raw[src_start..src_start + copy_bytes]);
        } else {
            let src_start = row + dx_abs * 3;
            let dst_start = row;
            out_raw[dst_start..dst_start + copy_bytes]
                .copy_from_slice(&src_raw[src_start..src_start + copy_bytes]);
        }
    }
    out
}

/// Выравнивает наклон отсканированного документа.
///
/// Изображение поворачивается вокруг центра; размеры листа не меняются,
/// поэтому поля остаются такими же, как в оригинале, а освободившиеся углы
/// заполняются цветом бумаги, определённым по исходному изображению.
pub fn deskew_file(source: &Path, dest: &Path) -> Result<DeskewOutcome, String> {
    let rgb = decode_image_oriented(source)?.to_rgb8();
    let (width, height) = rgb.dimensions();
    let angle = detect_skew_radians(&rgb).unwrap_or(0.0);
    let angle_deg = angle.to_degrees();
    if angle_deg.abs() < MIN_SKEW_DEG {
        return Ok(DeskewOutcome {
            width,
            height,
            angle_deg: 0.0,
            changed: false,
        });
    }
    let fill = estimate_background_rgb(&rgb);
    let rotated = rotate_rgb(&rgb, angle, fill);
    save_jpeg(&rotated, dest)?;
    Ok(DeskewOutcome {
        width,
        height,
        angle_deg,
        changed: true,
    })
}

/// Автоматически убирает серый фон бумаги, в том числе неравномерный: тени, градиенты,
/// полосы и пятна сканера, а также фон, занимающий только часть листа.
///
/// Локальная яркость бумаги оценивается по плиткам (90-й процентиль), сглаживается
/// билинейно и используется как «белая точка» для каждого пикселя (выравнивание
/// освещённости). Дополнительно компенсируется общий цветовой оттенок бумаги.
/// Тёмный текст, тонкие линии таблиц и цветные подписи/печати сохраняются.
pub fn whiten_background_file(source: &Path, dest: &Path) -> Result<WhitenOutcome, String> {
    let rgb = decode_image_oriented(source)?.to_rgb8();
    let (width, height) = rgb.dimensions();
    let background_before = estimate_background_rgb(&rgb);
    let Some(white) = whiten_rgb(&rgb) else {
        return Ok(WhitenOutcome {
            width,
            height,
            background_before,
            changed: false,
        });
    };
    save_jpeg(&white, dest)?;
    Ok(WhitenOutcome {
        width,
        height,
        background_before,
        changed: true,
    })
}

/// Адаптивное выравнивание фона: возвращает новое изображение или `None`,
/// если фон уже белый (или изображение слишком тёмное).
fn whiten_rgb(rgb: &RgbImage) -> Option<RgbImage> {
    let (width, height) = rgb.dimensions();
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let n = w * h;
    let raw = rgb.as_raw();

    let mut luma = vec![0u8; n];
    let mut global_hist = [0u32; 256];
    for i in 0..n {
        let y = ((77 * raw[i * 3] as u32
            + 150 * raw[i * 3 + 1] as u32
            + 29 * raw[i * 3 + 2] as u32)
            >> 8) as u8;
        luma[i] = y;
        global_hist[y as usize] += 1;
    }
    // Глобальный уровень бумаги — 95-й процентиль яркости.
    let paper_global = percentile(&global_hist, n as u64, 0.95);
    if paper_global < 96 {
        // Слишком тёмное изображение — бумаги/фона не видно, не трогаем.
        return None;
    }

    // Локальный уровень бумаги: 90-й процентиль яркости в плитках.
    let tile = (width.min(height) / 80).clamp(8, 24) as usize;
    let tw = w.div_ceil(tile);
    let th = h.div_ceil(tile);
    let mut bg_tiles = vec![0u8; tw * th];
    let mut hist = [0u32; 256];
    for ty in 0..th {
        let y0 = ty * tile;
        let y1 = ((ty + 1) * tile).min(h);
        for tx in 0..tw {
            let x0 = tx * tile;
            let x1 = ((tx + 1) * tile).min(w);
            hist.fill(0);
            let mut count = 0u32;
            for y in y0..y1 {
                let row = y * w;
                for x in x0..x1 {
                    hist[luma[row + x] as usize] += 1;
                    count += 1;
                }
            }
            bg_tiles[ty * tw + tx] = percentile(&hist, count as u64, 0.90);
        }
    }
    // Бумага уже везде белая — обрабатывать нечего. Плитки, почти целиком занятые
    // содержимым (жирный текст, плашки), не считаем фоном: у них 90-й процентиль тёмный.
    let paper_tile_floor = (paper_global as f32 * 0.5) as u8;
    let mut paper_tiles: Vec<u8> = bg_tiles
        .iter()
        .copied()
        .filter(|&v| v >= paper_tile_floor)
        .collect();
    paper_tiles.sort_unstable();
    let paper_low = paper_tiles
        .get(paper_tiles.len() / 10)
        .copied()
        .unwrap_or(paper_global);
    if paper_low >= 244 {
        return None;
    }

    // Нижняя граница фона защищает плотные тёмные участки (жирные плашки, крупные
    // тёмные фрагменты) от «выбеливания»: их нельзя принимать за тень на бумаге.
    let floor = (paper_global as f32 * 0.40).max(48.0);
    let bgf: Vec<f32> = bg_tiles.iter().map(|&v| (v as f32).max(floor)).collect();

    // Цветовой баланс по светлым «бумажным» пикселям (убирает желтизну/зелень фона).
    let paper_thresh = paper_global.saturating_sub(22);
    let mut sums = [0u64; 3];
    let mut cnt = 0u64;
    let step = ((n / 400_000).max(1)) | 1;
    let mut i = 0usize;
    while i < n {
        if luma[i] >= paper_thresh {
            let b = i * 3;
            sums[0] += raw[b] as u64;
            sums[1] += raw[b + 1] as u64;
            sums[2] += raw[b + 2] as u64;
            cnt += 1;
        }
        i += step;
    }
    let balance = if cnt > 0 {
        let mean = [
            sums[0] as f32 / cnt as f32,
            sums[1] as f32 / cnt as f32,
            sums[2] as f32 / cnt as f32,
        ];
        let mean_luma = (77.0 * mean[0] + 150.0 * mean[1] + 29.0 * mean[2]) / 256.0;
        [
            (mean_luma / mean[0].max(1.0)).clamp(0.75, 1.35),
            (mean_luma / mean[1].max(1.0)).clamp(0.75, 1.35),
            (mean_luma / mean[2].max(1.0)).clamp(0.75, 1.35),
        ]
    } else {
        [1.0, 1.0, 1.0]
    };

    // Координаты и веса билинейной интерполяции карты фона по плиткам.
    let axis = |size: usize, tiles: usize| -> (Vec<usize>, Vec<usize>, Vec<f32>) {
        let mut a = vec![0usize; size];
        let mut b = vec![0usize; size];
        let mut f = vec![0f32; size];
        let last = (tiles - 1) as f32;
        for i in 0..size {
            let g = (((i as f32 + 0.5) / tile as f32) - 0.5).clamp(0.0, last);
            let i0 = g.floor() as usize;
            a[i] = i0;
            b[i] = (i0 + 1).min(tiles - 1);
            f[i] = g - i0 as f32;
        }
        (a, b, f)
    };
    let (x0s, x1s, xfs) = axis(w, tw);
    let (y0s, y1s, yfs) = axis(h, th);

    // Локальный максимум яркости (радиус 3 px) уточняет карту фона у резких границ
    // «серый фон → белое поле»: там смешанные плитки завышают фон и оставляли бы
    // светло-серую кайму. Уточнение применяется только к светлым участкам (бумаге),
    // поэтому плотные тёмные фрагменты (жирный текст, плашки) не затрагиваются.
    let lmax = local_max_luma(&luma, w, h, 3);
    let bright_gate = paper_global as f32 * 0.55;

    // Финальная тоновая кривая после выравнивания фона:
    //  - «белая точка» 206: остаточная светло-серая вуаль и артефакты фона становятся белыми;
    //  - гамма 1.3 слегка повышает контраст: тёмный текст и линии становятся плотнее,
    //    цветные подписи и печати остаются видимыми.
    const WHITE_POINT: f32 = 206.0;
    const CONTRAST_GAMMA: f32 = 1.3;
    let lut_len = (WHITE_POINT * 4.0) as usize + 1;
    let tone_lut: Vec<u8> = (0..lut_len)
        .map(|i| {
            let n = i as f32 / 4.0;
            let t = (n / WHITE_POINT).clamp(0.0, 1.0);
            (255.0 * t.powf(CONTRAST_GAMMA)).round().clamp(0.0, 255.0) as u8
        })
        .collect();

    let mut out = Vec::with_capacity(n * 3);
    for y in 0..h {
        let r0 = y0s[y] * tw;
        let r1 = y1s[y] * tw;
        let fy = yfs[y];
        let row = y * w;
        for x in 0..w {
            let x0 = x0s[x];
            let x1 = x1s[x];
            let fx = xfs[x];
            let top = bgf[r0 + x0] * (1.0 - fx) + bgf[r0 + x1] * fx;
            let bot = bgf[r1 + x0] * (1.0 - fx) + bgf[r1 + x1] * fx;
            let coarse = (top * (1.0 - fy) + bot * fy).max(1.0);
            let local = lmax[row + x] as f32;
            let bg_local = if local >= bright_gate {
                coarse.min(local).max(floor).max(1.0)
            } else {
                coarse
            };
            let gain = 255.0 / bg_local;
            let idx = (row + x) * 3;
            for c in 0..3 {
                let n = raw[idx + c] as f32 * gain * balance[c];
                out.push(if n >= WHITE_POINT {
                    255
                } else {
                    tone_lut[(n * 4.0) as usize]
                });
            }
        }
    }
    RgbImage::from_raw(width, height, out)
}

// ---------------------------------------------------------------------------
// Вспомогательные функции
// ---------------------------------------------------------------------------

fn save_jpeg(img: &RgbImage, dest: &Path) -> Result<(), String> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, EDIT_JPEG_QUALITY)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| format!("Не удалось сохранить изображение: {e}"))?;
    write_atomic(dest, &bytes).map_err(|e| format!("Не удалось записать изображение: {e}"))
}

/// Оценка цвета фона (бумаги) по 88-му процентилю каждого канала.
fn estimate_background_rgb(img: &RgbImage) -> [u8; 3] {
    let raw = img.as_raw();
    let pixels = raw.len() / 3;
    if pixels == 0 {
        return [255, 255, 255];
    }
    let step = ((pixels / 250_000).max(1)) | 1;
    let mut hists = [[0u32; 256]; 3];
    let mut count = 0u64;
    let mut i = 0usize;
    while i < pixels {
        let base = i * 3;
        hists[0][raw[base] as usize] += 1;
        hists[1][raw[base + 1] as usize] += 1;
        hists[2][raw[base + 2] as usize] += 1;
        count += 1;
        i += step;
    }
    let mut out = [255u8; 3];
    if count == 0 {
        return out;
    }
    let target = (count as f64 * 0.88).ceil() as u64;
    for ch in 0..3 {
        let mut acc = 0u64;
        for (v, &c) in hists[ch].iter().enumerate() {
            acc += c as u64;
            if acc >= target {
                out[ch] = v as u8;
                break;
            }
        }
    }
    out
}

/// Скользящий максимум по квадратному окну радиуса `radius` (разделимо:
/// сначала по строкам, затем по столбцам; O(N) через монотонную очередь).
fn local_max_luma(src: &[u8], w: usize, h: usize, radius: usize) -> Vec<u8> {
    use std::collections::VecDeque;
    let mut tmp = vec![0u8; w * h];
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let out = &mut tmp[y * w..(y + 1) * w];
        let mut dq: VecDeque<usize> = VecDeque::new();
        for x in 0..(w + radius) {
            if x < w {
                while let Some(&back) = dq.back() {
                    if row[back] <= row[x] {
                        dq.pop_back();
                    } else {
                        break;
                    }
                }
                dq.push_back(x);
            }
            if x >= radius {
                let c = x - radius;
                let min_idx = c.saturating_sub(radius);
                while let Some(&front) = dq.front() {
                    if front < min_idx {
                        dq.pop_front();
                    } else {
                        break;
                    }
                }
                if let Some(&front) = dq.front() {
                    out[c] = row[front];
                }
            }
        }
    }
    let mut out = vec![0u8; w * h];
    for x in 0..w {
        let mut dq: VecDeque<usize> = VecDeque::new();
        for y in 0..(h + radius) {
            if y < h {
                let cur = tmp[y * w + x];
                while let Some(&back) = dq.back() {
                    if tmp[back * w + x] <= cur {
                        dq.pop_back();
                    } else {
                        break;
                    }
                }
                dq.push_back(y);
            }
            if y >= radius {
                let c = y - radius;
                let min_idx = c.saturating_sub(radius);
                while let Some(&front) = dq.front() {
                    if front < min_idx {
                        dq.pop_front();
                    } else {
                        break;
                    }
                }
                if let Some(&front) = dq.front() {
                    out[c * w + x] = tmp[front * w + x];
                }
            }
        }
    }
    out
}

fn percentile(hist: &[u32; 256], total: u64, frac: f64) -> u8 {
    if total == 0 {
        return 255;
    }
    let target = (total as f64 * frac).ceil() as u64;
    let mut acc = 0u64;
    for (v, &c) in hist.iter().enumerate() {
        acc += c as u64;
        if acc >= target {
            return v as u8;
        }
    }
    255
}

/// Определяет угол (радианы, по часовой стрелке), на который нужно повернуть
/// изображение, чтобы строки документа стали горизонтальными.
///
/// Метод проекций: изображение уменьшается, выделяются тёмные «чернильные» точки,
/// и ищется угол, при котором их горизонтальная проекция наиболее концентрирована.
fn detect_skew_radians(img: &RgbImage) -> Option<f32> {
    let (w, h) = img.dimensions();
    if w < 48 || h < 48 {
        return None;
    }
    let max_side = w.max(h);
    let factor = (ANALYSIS_MAX_SIDE as f32 / max_side as f32).min(1.0);
    let aw = ((w as f32 * factor).round() as u32).max(16);
    let ah = ((h as f32 * factor).round() as u32).max(16);
    let small: RgbImage = if factor < 0.999 {
        image::imageops::resize(img, aw, ah, FilterType::Triangle)
    } else {
        img.clone()
    };
    let (aw, ah) = small.dimensions();
    let total = (aw as usize) * (ah as usize);
    if total == 0 {
        return None;
    }

    let mut luma = vec![0u8; total];
    let mut hist = [0u32; 256];
    for (i, px) in small.as_raw().chunks_exact(3).enumerate() {
        let y = ((77 * px[0] as u32 + 150 * px[1] as u32 + 29 * px[2] as u32) >> 8) as u8;
        luma[i] = y;
        hist[y as usize] += 1;
    }

    // Уровень бумаги — 85-й процентиль яркости; всё заметно темнее считаем «чернилами».
    let paper = percentile(&hist, total as u64, 0.85) as f32;
    let threshold = (paper * 0.70).max(24.0);
    let cx = aw as f32 * 0.5;
    let cy = ah as f32 * 0.5;
    let mut points: Vec<(f32, f32)> = Vec::new();
    for y in 0..ah {
        let row = (y * aw) as usize;
        for x in 0..aw {
            if (luma[row + x as usize] as f32) < threshold {
                points.push((x as f32 + 0.5 - cx, y as f32 + 0.5 - cy));
            }
        }
    }
    // Слишком мало «чернил» (пустой лист) или почти сплошная темнота (фото) — не выравниваем.
    if points.len() < 80 || points.len() * 100 > total * 60 {
        return None;
    }
    let stride = if points.len() > MAX_ANALYSIS_POINTS {
        points.len() / MAX_ANALYSIS_POINTS + 1
    } else {
        1
    };
    let pts: Vec<(f32, f32)> = if stride > 1 {
        points.into_iter().step_by(stride).collect()
    } else {
        points
    };

    let offset = (aw + ah) as f32 * 0.5 + 2.0;
    let bins = (aw + ah) as usize + 8;
    let mut buf = vec![0u32; bins];
    let score = |angle_deg: f32, buf: &mut [u32]| -> f64 {
        buf.fill(0);
        let (s, c) = angle_deg.to_radians().sin_cos();
        for &(x, y) in &pts {
            let yy = x * s + y * c + offset;
            if yy >= 0.0 {
                let idx = yy as usize;
                if idx < buf.len() {
                    buf[idx] += 1;
                }
            }
        }
        buf.iter().map(|&v| (v as f64) * (v as f64)).sum()
    };

    // Грубый поиск с шагом 0.5°, затем два уточнения (0.1° и 0.02°).
    let mut best_angle = 0.0f32;
    let mut best_score = f64::NEG_INFINITY;
    let mut a = -MAX_SKEW_DEG;
    while a <= MAX_SKEW_DEG + 1e-4 {
        let sc = score(a, &mut buf);
        if sc > best_score {
            best_score = sc;
            best_angle = a;
        }
        a += 0.5;
    }
    for (half, step) in [(0.55f32, 0.1f32), (0.12f32, 0.02f32)] {
        let center = best_angle;
        let mut a = center - half;
        let end = center + half;
        while a <= end + 1e-4 {
            let sc = score(a, &mut buf);
            if sc > best_score {
                best_score = sc;
                best_angle = a;
            }
            a += step;
        }
    }
    let zero_score = score(0.0, &mut buf);
    if best_angle.abs() < MIN_SKEW_DEG || best_score <= zero_score * 1.0005 {
        return None;
    }
    Some(best_angle.to_radians())
}

/// Поворачивает изображение вокруг центра на `angle` радиан по часовой стрелке.
/// Размеры холста сохраняются, пиксели за пределами исходника заполняются `fill`.
fn rotate_rgb(src: &RgbImage, angle: f32, fill: [u8; 3]) -> RgbImage {
    let (w, h) = src.dimensions();
    if w == 0 || h == 0 {
        return RgbImage::new(w, h);
    }
    let (wf, hf) = (w as f32, h as f32);
    let (s, c) = angle.sin_cos();
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let src_raw = src.as_raw();
    let mut out = RgbImage::new(w, h);
    let out_raw = out.as_mut();
    let wi = w as i32;
    let hi = h as i32;
    let fill_f = [fill[0] as f32, fill[1] as f32, fill[2] as f32];
    let sample = |xi: i32, yi: i32| -> [f32; 3] {
        if xi < 0 || yi < 0 || xi >= wi || yi >= hi {
            fill_f
        } else {
            let idx = ((yi as usize) * (w as usize) + xi as usize) * 3;
            [
                src_raw[idx] as f32,
                src_raw[idx + 1] as f32,
                src_raw[idx + 2] as f32,
            ]
        }
    };
    for y in 0..h {
        let dy = y as f32 + 0.5 - cy;
        let mut sx = (0.5 - cx) * c + dy * s + cx - 0.5;
        let mut sy = -(0.5 - cx) * s + dy * c + cy - 0.5;
        let row = (y as usize) * (w as usize) * 3;
        for x in 0..w {
            let base = row + (x as usize) * 3;
            if sx >= -0.5 && sy >= -0.5 && sx <= wf - 0.5 && sy <= hf - 0.5 {
                let x0 = sx.floor();
                let y0 = sy.floor();
                let fx = sx - x0;
                let fy = sy - y0;
                let x0i = x0 as i32;
                let y0i = y0 as i32;
                let p00 = sample(x0i, y0i);
                let p10 = sample(x0i + 1, y0i);
                let p01 = sample(x0i, y0i + 1);
                let p11 = sample(x0i + 1, y0i + 1);
                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;
                for k in 0..3 {
                    let v = p00[k] * w00 + p10[k] * w10 + p01[k] * w01 + p11[k] * w11;
                    out_raw[base + k] = v.round().clamp(0.0, 255.0) as u8;
                }
            } else {
                out_raw[base] = fill[0];
                out_raw[base + 1] = fill[1];
                out_raw[base + 2] = fill[2];
            }
            sx += c;
            sy -= s;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    use std::fs;

    /// Синтетическая страница документа: светлая бумага и несколько строк «текста».
    fn document_image(w: u32, h: u32, bg: [u8; 3], lines: u32) -> RgbImage {
        let mut img = RgbImage::from_pixel(w, h, Rgb(bg));
        let margin = (w / 10).max(4);
        let line_h = (h / (lines * 4 + 4)).max(2);
        for i in 0..lines {
            let y0 = margin + i * (line_h * 4);
            if y0 + line_h >= h.saturating_sub(margin) {
                break;
            }
            let x_start = margin + (i % 2) * 8;
            let x_end = (w - margin - if i % 3 == 0 { w / 4 } else { 0 }).max(x_start + 1);
            for y in y0..(y0 + line_h).min(h) {
                for x in x_start..x_end.min(w) {
                    img.put_pixel(x, y, Rgb([25, 25, 28]));
                }
            }
        }
        img
    }

    #[test]
    fn detects_and_fixes_skew() {
        let bg = [236, 234, 230];
        let base = document_image(600, 820, bg, 18);
        for &deg in &[3.2f32, -2.4, 0.6] {
            let rotated = rotate_rgb(&base, deg.to_radians(), bg);
            let detected = detect_skew_radians(&rotated).expect("наклон должен обнаруживаться");
            let detected_deg = detected.to_degrees();
            assert!(
                (detected_deg + deg).abs() < 0.25,
                "поворот {deg}°, определено {detected_deg}°"
            );
            let fixed = rotate_rgb(&rotated, detected, bg);
            let after = detect_skew_radians(&fixed)
                .map(|a| a.to_degrees())
                .unwrap_or(0.0);
            assert!(after.abs() < 0.2, "после выравнивания остался наклон {after}°");
        }
    }

    #[test]
    fn straight_document_is_not_rotated() {
        let base = document_image(600, 820, [236, 234, 230], 18);
        let detected = detect_skew_radians(&base);
        assert!(
            detected.map(|a| a.to_degrees().abs()).unwrap_or(0.0) < 0.2,
            "ровный документ не должен поворачиваться"
        );
    }

    #[test]
    fn deskew_keeps_size_and_whiten_removes_gray_background() {
        let dir = std::env::temp_dir().join(format!("scantopdf_test_edit_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let bg = [226, 224, 218];
        let base = document_image(620, 860, bg, 16);
        let rotated = rotate_rgb(&base, (2.2f32).to_radians(), bg);
        let src = dir.join("crooked.png");
        rotated.save(&src).unwrap();

        let deskewed = dir.join("deskewed.jpg");
        let out = deskew_file(&src, &deskewed).unwrap();
        assert!(out.changed);
        assert_eq!((out.width, out.height), (620, 860));
        assert!((out.angle_deg + 2.2).abs() < 0.3, "angle {}", out.angle_deg);
        let after = image::open(&deskewed).unwrap().to_rgb8();
        assert_eq!(after.dimensions(), (620, 860));
        // Освободившийся угол заполнен цветом бумаги, а не белым или чёрным.
        let corner = after.get_pixel(4, 4);
        assert!(
            corner[0] > 180 && corner[2] > 170,
            "цвет угла: {corner:?}"
        );

        let whitened = dir.join("whitened.jpg");
        let wout = whiten_background_file(&deskewed, &whitened).unwrap();
        assert!(wout.changed);
        assert_eq!((wout.width, wout.height), (620, 860));
        assert!(wout.background_before[0] < 245, "bg {:?}", wout.background_before);
        let white_img = image::open(&whitened).unwrap().to_rgb8();
        let p = white_img.get_pixel(20, 20);
        assert!(
            p[0] >= 250 && p[1] >= 250 && p[2] >= 250,
            "фон не белый: {p:?}"
        );
        let dark_count = white_img
            .pixels()
            .filter(|p| (p[0] as u32 + p[1] as u32 + p[2] as u32) < 240)
            .count();
        assert!(dark_count > 200, "текст должен сохраниться: {dark_count}");

        // Повторное применение к белому фону ничего не меняет.
        let again = dir.join("again.jpg");
        let repeat = whiten_background_file(&whitened, &again).unwrap();
        assert!(!repeat.changed);
        assert!(!again.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn horizontal_shift_moves_content_and_fills_vacated_strip_with_paper() {
        let bg = [230, 228, 222];
        let mut img = RgbImage::from_pixel(100, 20, Rgb(bg));
        // Тёмный прямоугольник в колонках 20..60 — «граница страницы».
        for y in 0..20 {
            for x in 20..60 {
                img.put_pixel(x, y, Rgb([30, 30, 40]));
            }
        }

        // Сдвиг вправо на 10 px: прямоугольник переезжает в 30..70, слева полоса бумаги.
        let right = shift_rgb_horizontal(&img, 10, bg);
        assert_eq!(right.dimensions(), (100, 20));
        assert_eq!(right.get_pixel(30, 10).0, [30, 30, 40]);
        assert_eq!(right.get_pixel(65, 10).0, [30, 30, 40]);
        assert_eq!(right.get_pixel(25, 10).0, bg);
        assert_eq!(right.get_pixel(5, 10).0, bg);
        assert_eq!(right.get_pixel(75, 10).0, bg);
        assert_eq!(right.get_pixel(29, 10).0, bg);

        // Сдвиг влево на 10 px: прямоугольник переезжает в 10..50, справа полоса бумаги.
        let left = shift_rgb_horizontal(&img, -10, bg);
        assert_eq!(left.get_pixel(15, 10).0, [30, 30, 40]);
        assert_eq!(left.get_pixel(45, 10).0, [30, 30, 40]);
        assert_eq!(left.get_pixel(55, 10).0, bg);
        assert_eq!(left.get_pixel(9, 10).0, bg);

        // Сдвиг больше ширины — всё поле становится цветом бумаги.
        let full = shift_rgb_horizontal(&img, 150, bg);
        assert_eq!(full.get_pixel(50, 10).0, bg);
        assert!(full.pixels().all(|p| p.0 == bg));

        // Файловый вариант: шаг ≈ 2 % ширины, размеры и формат сохраняются.
        let dir = std::env::temp_dir().join(format!("scantopdf_test_shift_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("page.png");
        img.save(&src).unwrap();
        let step = shift_step_px(100);
        assert_eq!(step, 8);
        let out_right = dir.join("right.jpg");
        let r = shift_horizontal_file(&src, &out_right, 1).unwrap();
        assert!(r.changed);
        assert_eq!((r.width, r.height, r.shift_px), (100, 20, step));
        let out_left = dir.join("left.jpg");
        let l = shift_horizontal_file(&src, &out_left, -1).unwrap();
        assert_eq!((l.width, l.height, l.shift_px), (100, 20, -step));
        let left_img = image::open(&out_left).unwrap().to_rgb8();
        // После сдвига влево на 8 px тёмный прямоугольник начинается с колонки 12.
        let dark_first = (0..100)
            .find(|&x| left_img.get_pixel(x, 10).0.iter().all(|&c| c < 90))
            .unwrap();
        assert!((dark_first as i32 - 12).abs() <= 1, "dark_first={dark_first}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shift_is_limited_to_blank_margins() {
        let bg = [235, 233, 228];
        let dir = std::env::temp_dir().join(format!(
            "scantopdf_test_shift_limits_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Слева пустое поле 20 px, справа — 5 px (меньше шага 8 px), содержимое 20..95.
        let mut img = RgbImage::from_pixel(100, 20, Rgb(bg));
        for y in 0..20 {
            for x in 20..95 {
                img.put_pixel(x, y, Rgb([20, 20, 25]));
            }
        }
        let src = dir.join("page.png");
        img.save(&src).unwrap();

        // Вправо: доступно только 5 px пустого поля — сдвиг ровно на 5 px, содержимое не режется.
        let right = dir.join("right.jpg");
        let r = shift_horizontal_file(&src, &right, 1).unwrap();
        assert!(r.changed);
        assert_eq!(r.shift_px, 5);
        let shifted = image::open(&right).unwrap().to_rgb8();
        assert!(
            shifted.get_pixel(99, 10).0.iter().all(|&c| c < 80),
            "правый край содержимого должен сохраниться"
        );
        assert!(shifted.get_pixel(24, 10).0.iter().all(|&c| c > 200));
        assert!(shifted.get_pixel(25, 10).0.iter().all(|&c| c < 80));

        // Повторный сдвиг вправо невозможен: пустого поля справа больше нет.
        let right2 = dir.join("right2.jpg");
        let blocked = shift_horizontal_file(&right, &right2, 1).unwrap();
        assert!(!blocked.changed);
        assert_eq!(blocked.shift_px, 0);
        assert!(!right2.exists());

        // Влево: пустое поле 20 px → шаг 8 px, содержимое не обрезается.
        let left = dir.join("left.jpg");
        let l = shift_horizontal_file(&src, &left, -1).unwrap();
        assert_eq!(l.shift_px, -8);
        let limg = image::open(&left).unwrap().to_rgb8();
        assert!(limg.get_pixel(11, 10).0.iter().all(|&c| c > 200));
        assert!(limg.get_pixel(12, 10).0.iter().all(|&c| c < 80));
        assert!(limg.get_pixel(86, 10).0.iter().all(|&c| c < 80));
        assert!(limg.get_pixel(87, 10).0.iter().all(|&c| c > 200));

        // Содержимое у левого края: сдвиг влево запрещён.
        let mut edge = RgbImage::from_pixel(100, 20, Rgb(bg));
        for y in 0..20 {
            for x in 0..40 {
                edge.put_pixel(x, y, Rgb([20, 20, 25]));
            }
        }
        let edge_src = dir.join("edge.png");
        edge.save(&edge_src).unwrap();
        let blocked_left = dir.join("blocked.jpg");
        let b = shift_horizontal_file(&edge_src, &blocked_left, -1).unwrap();
        assert!(!b.changed);
        assert!(!blocked_left.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    /// Синтетический скан, похожий на пример с неравномерным серым фоном:
    /// верхняя часть листа с градиентом, полосами и шумом, белое поле снизу,
    /// тёмный текст и таблица, синяя подпись, красные точки на белом поле.
    fn uneven_gray_example() -> RgbImage {
        let (w, h) = (640u32, 900u32);
        let mut img = RgbImage::from_pixel(w, h, Rgb([253, 253, 253]));
        let doc_h = 330u32;
        for y in 0..doc_h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let mut v = 208.0 - 52.0 * fx; // справа фон темнее
                v -= 16.0 * ((fx * 7.0 * std::f32::consts::TAU).sin() * 0.5 + 0.5); // полосы
                let noise = (((x * 7 + y * 13) % 15) as f32) - 7.0;
                let v = (v + noise).clamp(0.0, 255.0) as u8;
                img.put_pixel(x, y, Rgb([v, v.saturating_sub(1), v.saturating_sub(3)]));
            }
        }
        let ink = Rgb([24, 24, 28]);
        for (y0, x0, x1, t) in [
            (40u32, 60u32, 420u32, 10u32),
            (70, 60, 520, 8),
            (95, 60, 330, 6),
        ] {
            for y in y0..(y0 + t) {
                for x in x0..x1 {
                    img.put_pixel(x, y, ink);
                }
            }
        }
        for x in 60..562 {
            for t in 0..2 {
                img.put_pixel(x, 130 + t, ink);
                img.put_pixel(x, 200 + t, ink);
            }
        }
        for y in 130..202 {
            for t in 0..2 {
                img.put_pixel(60 + t, y, ink);
                img.put_pixel(558 + t, y, ink);
            }
        }
        for x in 60..560 {
            for y in 160..166 {
                img.put_pixel(x, y, ink);
            }
        }
        // Синяя рукописная подпись.
        for i in 0..90u32 {
            let x = 150 + i;
            let y = (270.0 + (i as f32 * 0.22).sin() * 14.0) as u32;
            for dy in 0..3 {
                img.put_pixel(x, (y + dy).min(h - 1), Rgb([45, 60, 165]));
            }
        }
        // Красные точки на белом поле.
        for (x, y) in [(70u32, 500u32), (71, 501), (72, 502), (71, 504)] {
            img.put_pixel(x, y, Rgb([190, 40, 40]));
        }
        img
    }

    fn luma_of(p: [u8; 3]) -> u32 {
        (77 * p[0] as u32 + 150 * p[1] as u32 + 29 * p[2] as u32) >> 8
    }

    #[test]
    fn whiten_handles_uneven_gray_background_and_keeps_content() {
        let dir = std::env::temp_dir().join(format!("scantopdf_test_gray_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let source = uneven_gray_example();
        // Сначала проверяем сам алгоритм (до JPEG-сжатия) — точные пиксели.
        let processed = whiten_rgb(&source).expect("неравномерный серый фон должен обрабатываться");
        assert_eq!(processed.dimensions(), (640, 900));

        // Фон в верхней серой области (слева, в центре и в самой тёмной части справа) стал белым.
        for (x, y) in [
            (30u32, 20u32),
            (320, 20),
            (600, 25),
            (600, 220),
            (30, 300),
            (480, 110),
        ] {
            let p = processed.get_pixel(x, y).0;
            assert!(
                luma_of(p) >= 248,
                "фон в ({x},{y}) не белый: {p:?}, яркость {}",
                luma_of(p)
            );
        }

        // Белое поле снизу осталось белым, красные точки сохранились.
        let bottom = processed.get_pixel(320, 700).0;
        assert!(luma_of(bottom) >= 248, "низ не белый: {bottom:?}");
        let red = processed.get_pixel(71, 501).0;
        assert!(
            red[0] as i32 > red[1] as i32 + 60 && red[0] > 150,
            "красная точка потеряна: {red:?}"
        );

        // Тёмный текст и линии таблицы остались тёмными.
        for (x, y, name) in [
            (100u32, 44u32, "текст"),
            (300, 130, "линия таблицы"),
            (300, 162, "жирная строка"),
        ] {
            let p = processed.get_pixel(x, y).0;
            assert!(
                luma_of(p) < 110,
                "{name} высветлен: {p:?}, яркость {}",
                luma_of(p)
            );
        }

        // Синяя подпись осталась синей и видимой.
        let mut blue_found = 0;
        for y in 250..300 {
            for x in 150..240 {
                let p = processed.get_pixel(x, y).0;
                if p[2] as i32 > p[0] as i32 + 50 && p[2] > 150 {
                    blue_found += 1;
                }
            }
        }
        assert!(blue_found > 30, "синяя подпись потеряна: {blue_found} пикс.");

        // Файловый вариант: JPEG-файл создаётся, размеры сохраняются.
        let src = dir.join("example.png");
        source.save(&src).unwrap();
        let out = dir.join("out.jpg");
        let res = whiten_background_file(&src, &out).unwrap();
        assert!(res.changed);
        assert_eq!((res.width, res.height), (640, 900));
        let jpeg_img = image::open(&out).unwrap().to_rgb8();
        assert!(luma_of(jpeg_img.get_pixel(600, 25).0) >= 235);
        assert!(luma_of(jpeg_img.get_pixel(100, 44).0) < 130);

        // Повторная обработка уже не требуется.
        let again = dir.join("again.jpg");
        assert!(!whiten_background_file(&out, &again).unwrap().changed);
        assert!(!again.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
