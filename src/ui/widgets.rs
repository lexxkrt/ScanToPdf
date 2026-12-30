use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Margin, Pos2, Rect, Response,
    Sense, Stroke, StrokeKind, Ui, Vec2, Widget,
};

use super::theme::{alpha, font, semibold, Palette, SEMIBOLD};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtnKind {
    Primary,
    Secondary,
    Ghost,
    Soft,
    Danger,
    DangerGhost,
}

pub fn card_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(14))
}

pub fn soft_frame(_p: &Palette, fill: Color32) -> Frame {
    Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
}

/// Кнопка с полностью настраиваемым оформлением. `width = None` — по ширине текста.
pub fn btn(
    ui: &mut Ui,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    width: Option<f32>,
    height: f32,
    p: &Palette,
) -> Response {
    btn_with_font(ui, label, kind, enabled, width, height, semibold(13.5), p)
}

fn btn_with_font(
    ui: &mut Ui,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    width: Option<f32>,
    height: f32,
    f: FontId,
    p: &Palette,
) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), f.clone(), Color32::WHITE);
    let pad_x = match kind {
        BtnKind::Ghost | BtnKind::DangerGhost => 10.0,
        _ => 16.0,
    };
    let w = width.unwrap_or((galley.size().x + pad_x * 2.0).max(36.0));
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), sense);
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hovered = enabled && resp.hovered();
    let pressed = enabled && resp.is_pointer_button_down_on();

    let (fill, stroke_color, text_color) = match kind {
        BtnKind::Primary => {
            let fill = if !enabled {
                alpha(p.accent, if p.dark { 55 } else { 70 })
            } else if pressed {
                p.accent_pressed
            } else if hovered {
                p.accent_hover
            } else {
                p.accent
            };
            let text = if enabled {
                p.on_accent
            } else {
                alpha(p.on_accent, 150)
            };
            (fill, Color32::TRANSPARENT, text)
        }
        BtnKind::Secondary => {
            let fill = if !enabled {
                alpha(p.card, 140)
            } else if pressed {
                p.accent_soft
            } else if hovered {
                p.card_hover
            } else {
                p.card
            };
            let stroke = if !enabled {
                alpha(p.border, 150)
            } else if hovered || pressed {
                p.border_strong
            } else {
                p.border
            };
            let text = if enabled { p.text } else { p.text_faint };
            (fill, stroke, text)
        }
        BtnKind::Ghost => {
            let fill = if hovered || pressed {
                alpha(p.text, 14)
            } else {
                Color32::TRANSPARENT
            };
            let text = if !enabled {
                p.text_faint
            } else if hovered {
                p.text
            } else {
                p.text_muted
            };
            (fill, Color32::TRANSPARENT, text)
        }
        BtnKind::Soft => {
            let fill = if !enabled {
                alpha(p.accent, 20)
            } else if pressed {
                p.accent
            } else if hovered {
                alpha(p.accent, 60)
            } else {
                p.accent_soft
            };
            let text = if !enabled {
                p.text_faint
            } else if pressed {
                p.on_accent
            } else {
                if p.dark { p.badge_scan_fg } else { p.accent }
            };
            (fill, Color32::TRANSPARENT, text)
        }
        BtnKind::Danger => {
            let fill = if pressed {
                p.danger
            } else if hovered {
                alpha(p.danger, 220)
            } else {
                alpha(p.danger, 150)
            };
            let text = if hovered || pressed {
                Color32::WHITE
            } else {
                p.danger
            };
            (if hovered || pressed { fill } else { p.danger_soft }, Color32::TRANSPARENT, if hovered || pressed { text } else { p.danger })
        }
        BtnKind::DangerGhost => {
            let fill = if hovered || pressed {
                p.danger_soft
            } else {
                Color32::TRANSPARENT
            };
            let text = if hovered || pressed { p.danger } else { p.text_muted };
            (fill, Color32::TRANSPARENT, text)
        }
    };

    let r = CornerRadius::same(match kind {
        BtnKind::Ghost | BtnKind::DangerGhost => 7,
        _ => 8,
    });
    let painter = ui.painter();
    if fill != Color32::TRANSPARENT {
        painter.rect_filled(rect, r, fill);
    }
    if stroke_color != Color32::TRANSPARENT {
        painter.rect_stroke(
            rect.shrink(0.5),
            r,
            Stroke::new(1.0, stroke_color),
            StrokeKind::Inside,
        );
    }
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        f,
        text_color,
    );
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    }
}

pub fn icon_btn(
    ui: &mut Ui,
    glyph: &str,
    kind: BtnKind,
    enabled: bool,
    size: f32,
    p: &Palette,
) -> Response {
    btn(ui, glyph, kind, enabled, Some(size), size, p)
}

/// Кнопка-иконка с отдельно заданным размером глифа (например, для переключателя темы).
pub fn icon_btn_sized(
    ui: &mut Ui,
    glyph: &str,
    kind: BtnKind,
    enabled: bool,
    size: f32,
    glyph_size: f32,
    p: &Palette,
) -> Response {
    btn_with_font(ui, glyph, kind, enabled, Some(size), size, font(glyph_size), p)
}

/// Сегментированный переключатель. Возвращает выбранный элемент, если пользователь кликнул.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    id_salt: &str,
    options: &[(T, &str)],
    selected: T,
    full_width: bool,
    enabled: bool,
    p: &Palette,
) -> Option<T> {
    if options.is_empty() {
        return None;
    }
    let f = semibold(12.5);
    let pad_x = 11.0;
    let h = 32.0;
    let widths: Vec<f32> = options
        .iter()
        .map(|(_, label)| {
            ui.painter()
                .layout_no_wrap((*label).to_owned(), f.clone(), Color32::WHITE)
                .size()
                .x
                + pad_x * 2.0
        })
        .collect();
    let full_w = ui.available_width();
    let natural: f32 = widths.iter().sum::<f32>() + 6.0;
    let total_w = if full_width { full_w } else { natural };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(total_w, h), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(9), alpha(p.input, if p.dark { 255 } else { 255 }));
    painter.rect_stroke(
        rect.shrink(0.5),
        CornerRadius::same(9),
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    let inner = rect.shrink(3.0);
    let mut clicked = None;
    let base_id = ui.make_persistent_id(id_salt);
    let mut x = inner.left();
    for (i, (value, label)) in options.iter().enumerate() {
        let seg_w = if full_width {
            inner.width() / options.len() as f32
        } else {
            widths[i]
        };
        let seg_rect = Rect::from_min_size(Pos2::new(x, inner.top()), Vec2::new(seg_w, inner.height()));
        x += seg_w;
        let resp = ui.interact(
            seg_rect,
            base_id.with(i),
            if enabled { Sense::click() } else { Sense::hover() },
        );
        let is_selected = *value == selected;
        let hovered = enabled && resp.hovered();
        if is_selected {
            painter.rect_filled(seg_rect, CornerRadius::same(7), p.accent_soft);
            painter.rect_stroke(
                seg_rect.shrink(0.5),
                CornerRadius::same(7),
                Stroke::new(1.0, alpha(p.accent, 130)),
                StrokeKind::Inside,
            );
        } else if hovered {
            painter.rect_filled(seg_rect, CornerRadius::same(7), alpha(p.text, 12));
        }
        let text_color = if !enabled {
            p.text_faint
        } else if is_selected {
            if p.dark { p.badge_scan_fg } else { p.accent }
        } else {
            p.text_muted
        };
        painter.text(
            seg_rect.center(),
            Align2::CENTER_CENTER,
            *label,
            f.clone(),
            text_color,
        );
        if enabled && resp.clicked() {
            clicked = Some(*value);
        }
        if enabled && resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
    }
    clicked
}

pub fn badge(ui: &mut Ui, text: &str, bg: Color32, fg: Color32) -> Response {
    let f = semibold(10.5);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), f.clone(), fg);
    let w = galley.size().x + 14.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 20.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    painter.text(rect.center(), Align2::CENTER_CENTER, text, f, fg);
    resp
}

/// Отрисовывает бейдж в заданном прямоугольнике (для ручной раскладки строк списка).
pub fn paint_badge(painter: &egui::Painter, pos: Pos2, text: &str, bg: Color32, fg: Color32) -> f32 {
    let f = semibold(10.0);
    let galley = painter.layout_no_wrap(text.to_owned(), f.clone(), fg);
    let w = galley.size().x + 12.0;
    let rect = Rect::from_min_size(pos, Vec2::new(w, 19.0));
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    painter.text(rect.center(), Align2::CENTER_CENTER, text, f, fg);
    w
}

pub fn truncate_to_width(ui: &Ui, text: &str, font_id: FontId, max_w: f32) -> String {
    let measure = |s: &str| {
        ui.painter()
            .layout_no_wrap(s.to_owned(), font_id.clone(), Color32::WHITE)
            .size()
            .x
    };
    if max_w <= 0.0 {
        return String::new();
    }
    if measure(text) <= max_w {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut cand: String = chars.iter().take(mid).collect();
        cand.push('…');
        if measure(&cand) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars.iter().take(lo).collect();
    out.push('…');
    out
}

/// Строка-заголовок секции: название и необязательная подпись справа.
pub fn section_header(ui: &mut Ui, title: &str, right: Option<&str>, p: &Palette) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(title)
                .font(semibold(15.0))
                .color(p.text),
        );
        if let Some(right) = right {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(right).font(font(11.5)).color(p.text_faint));
            });
        }
    });
}

pub fn field_label(ui: &mut Ui, text: &str, p: &Palette) {
    ui.label(
        egui::RichText::new(text)
            .font(semibold(11.5))
            .color(p.text_muted),
    );
}

/// Стилизованное однострочное поле ввода.
pub fn text_field(ui: &mut Ui, id_salt: &str, value: &mut String, hint: &str, p: &Palette) -> Response {
    let frame = Frame::new()
        .fill(p.input)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8));
    ui.scope(|ui| {
        ui.make_persistent_id(id_salt);
        let resp = ui.add(
            egui::TextEdit::singleline(value)
                .id(ui.make_persistent_id(id_salt))
                .hint_text(egui::RichText::new(hint).color(p.text_faint))
                .font(font(13.5))
                .text_color(p.text)
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(0, 1))
                .frame(frame),
        );
        resp
    })
    .inner
}

pub fn progress_bar(ui: &mut Ui, frac: f32, height: f32, p: &Palette, color: Color32) -> Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same((height / 2.0).round() as u8), p.panel_alt);
    let frac = frac.clamp(0.0, 1.0);
    if frac > 0.0 {
        let mut fill = rect;
        fill.set_width((rect.width() * frac).max(height.min(rect.width())));
        painter.rect_filled(fill, CornerRadius::same((height / 2.0).round() as u8), color);
    }
    resp
}

/// Тонкая заливка-подложка с рамкой (для пустых состояний, подсказок).
pub fn info_box(ui: &mut Ui, fill: Color32, stroke: Color32, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, add);
}

/// Пустая строка-разделитель с заданной высотой.
pub fn spacer(ui: &mut Ui, h: f32) {
    ui.add_space(h);
}

/// Рисует галочку для чекбоксов вручную нет необходимости — используется egui::Checkbox.
pub fn checkbox(ui: &mut Ui, checked: &mut bool, text: &str, enabled: bool, p: &Palette) -> Response {
    ui.add_enabled(
        enabled,
        egui::Checkbox::new(checked, egui::RichText::new(text).font(font(13.0)).color(p.text)),
    )
}

/// Простейший выпадающий список на стандартном ComboBox со стилизованной подложкой.
pub fn combo_box<'a, T: PartialEq + Copy>(
    ui: &mut Ui,
    id_salt: &str,
    selected_text: &str,
    width: f32,
    options: &[(T, String, bool)],
    selected: Option<T>,
    p: &Palette,
) -> Option<T> {
    let mut chosen = None;
    egui::ComboBox::from_id_salt(id_salt)
        .width(width)
        .selected_text(
            egui::RichText::new(selected_text)
                .font(font(13.0))
                .color(p.text),
        )
        .show_ui(ui, |ui| {
            ui.set_min_width(width);
            for (value, label, enabled) in options {
                if !*enabled {
                    continue;
                }
                let is_sel = selected == Some(*value);
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(label).font(font(13.0)).color(p.text),
                        )
                        .fill(if is_sel { p.accent_soft } else { Color32::TRANSPARENT })
                        .stroke(Stroke::NONE)
                        .min_size(Vec2::new(width, 28.0)),
                    )
                    .clicked()
                {
                    chosen = Some(*value);
                    ui.close();
                }
            }
        });
    chosen
}

/// Декоративная иконка страницы для пустых состояний.
pub fn paint_empty_page(painter: &egui::Painter, center: Pos2, p: &Palette) {
    let page = Rect::from_center_size(center, Vec2::new(72.0, 92.0));
    painter.rect_filled(
        page.translate(Vec2::new(4.0, 6.0)),
        CornerRadius::same(10),
        alpha(p.accent, 18),
    );
    painter.rect_filled(page, CornerRadius::same(10), p.card);
    painter.rect_stroke(
        page.shrink(0.5),
        CornerRadius::same(10),
        Stroke::new(1.5, p.border_strong),
        StrokeKind::Inside,
    );
    for i in 0..4 {
        let y = page.top() + 24.0 + i as f32 * 13.0;
        let right = if i == 3 { page.right() - 26.0 } else { page.right() - 16.0 };
        painter.line_segment(
            [Pos2::new(page.left() + 16.0, y), Pos2::new(right, y)],
            Stroke::new(2.5, alpha(p.text_muted, 110)),
        );
    }
    painter.circle_filled(
        Pos2::new(page.right() - 6.0, page.top() + 8.0),
        13.0,
        p.accent,
    );
    painter.text(
        Pos2::new(page.right() - 6.0, page.top() + 8.0),
        Align2::CENTER_CENTER,
        "+",
        semibold(18.0),
        Color32::WHITE,
    );
}

pub fn rich(text: impl Into<String>, size: f32, color: Color32) -> egui::RichText {
    egui::RichText::new(text.into()).font(font(size)).color(color)
}

pub fn rich_bold(text: impl Into<String>, size: f32, color: Color32) -> egui::RichText {
    egui::RichText::new(text.into())
        .font(FontId::new(size, egui::FontFamily::Name(SEMIBOLD.into())))
        .color(color)
}

#[allow(dead_code)]
pub fn label_with(ui: &mut Ui, text: impl Into<String>, font_id: FontId, color: Color32) -> Response {
    egui::Label::new(egui::RichText::new(text.into()).font(font_id).color(color)).ui(ui)
}
