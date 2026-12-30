use std::sync::Arc;

use eframe::egui::{
    self, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow,
    Stroke, TextStyle, Theme, ThemePreference, Visuals,
};

use crate::model::ThemeMode;

pub const SEMIBOLD: &str = "semibold";

#[derive(Clone, Debug)]
pub struct Palette {
    pub dark: bool,
    #[allow(dead_code)]
    pub bg: Color32,
    pub panel: Color32,
    pub panel_alt: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub canvas: Color32,
    pub input: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub text_muted: Color32,
    pub text_faint: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_pressed: Color32,
    pub accent_soft: Color32,
    pub on_accent: Color32,
    pub success: Color32,
    pub success_soft: Color32,
    pub warning: Color32,
    pub warning_soft: Color32,
    pub danger: Color32,
    pub danger_soft: Color32,
    pub badge_scan_bg: Color32,
    pub badge_scan_fg: Color32,
    pub badge_img_bg: Color32,
    pub badge_img_fg: Color32,
    pub badge_pdf_bg: Color32,
    pub badge_pdf_fg: Color32,
    pub badge_word_bg: Color32,
    pub badge_word_fg: Color32,
    pub overlay: Color32,
    pub shadow: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub fn alpha(color: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

pub fn palette(mode: ThemeMode) -> Palette {
    match mode {
        ThemeMode::Dark => Palette {
            dark: true,
            bg: rgb(0x0F141B),
            panel: rgb(0x131A23),
            panel_alt: rgb(0x18212C),
            card: rgb(0x1A2431),
            card_hover: rgb(0x202C3B),
            canvas: rgb(0x0B1016),
            input: rgb(0x0E151E),
            border: rgb(0x263243),
            border_strong: rgb(0x35455B),
            text: rgb(0xE8EEF6),
            text_muted: rgb(0x93A3B8),
            text_faint: rgb(0x64758C),
            accent: rgb(0x2D7FF9),
            accent_hover: rgb(0x4A92FF),
            accent_pressed: rgb(0x1F6BE0),
            accent_soft: rgb(0x16294A),
            on_accent: rgb(0xFFFFFF),
            success: rgb(0x35C98A),
            success_soft: rgb(0x123227),
            warning: rgb(0xF2B04A),
            warning_soft: rgb(0x352913),
            danger: rgb(0xF26A6A),
            danger_soft: rgb(0x3A1B20),
            badge_scan_bg: rgb(0x163459),
            badge_scan_fg: rgb(0x7DB8FF),
            badge_img_bg: rgb(0x143A31),
            badge_img_fg: rgb(0x63DDB1),
            badge_pdf_bg: rgb(0x42201E),
            badge_pdf_fg: rgb(0xFF9B8F),
            badge_word_bg: rgb(0x1E2B56),
            badge_word_fg: rgb(0x9EB7FF),
            overlay: rgb(0x060A0F),
            shadow: Color32::from_rgba_premultiplied(0, 0, 0, 120),
        },
        ThemeMode::Light => Palette {
            dark: false,
            bg: rgb(0xF1F4F9),
            panel: rgb(0xF7F9FC),
            panel_alt: rgb(0xEDF1F6),
            card: rgb(0xFFFFFF),
            card_hover: rgb(0xF3F6FB),
            canvas: rgb(0xE6EBF2),
            input: rgb(0xFFFFFF),
            border: rgb(0xD9E1EB),
            border_strong: rgb(0xBFCCDB),
            text: rgb(0x152131),
            text_muted: rgb(0x5B6B80),
            text_faint: rgb(0x8B99AB),
            accent: rgb(0x2D7FF9),
            accent_hover: rgb(0x1E6FE8),
            accent_pressed: rgb(0x175FCC),
            accent_soft: rgb(0xE4EFFF),
            on_accent: rgb(0xFFFFFF),
            success: rgb(0x16925F),
            success_soft: rgb(0xE1F6EC),
            warning: rgb(0xB2730E),
            warning_soft: rgb(0xFCF1DC),
            danger: rgb(0xD14343),
            danger_soft: rgb(0xFBE8E8),
            badge_scan_bg: rgb(0xE1EEFF),
            badge_scan_fg: rgb(0x1C5FBF),
            badge_img_bg: rgb(0xDFF5EC),
            badge_img_fg: rgb(0x127A56),
            badge_pdf_bg: rgb(0xFCE7E4),
            badge_pdf_fg: rgb(0xB43A2E),
            badge_word_bg: rgb(0xE6EBFF),
            badge_word_fg: rgb(0x2E45A8),
            overlay: rgb(0x0B1220),
            shadow: Color32::from_rgba_premultiplied(20, 35, 60, 45),
        },
    }
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

fn read_font(file: &str) -> Option<Vec<u8>> {
    let dir = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    std::fs::read(dir.join("Fonts").join(file)).ok()
}

/// Устанавливает шрифты Segoe UI (обычный, Semibold, Symbol) и Consolas.
pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, file: &str| -> bool {
        match read_font(file) {
            Some(bytes) => {
                fonts
                    .font_data
                    .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
                true
            }
            None => false,
        }
    };
    let has_regular = add("SegoeUI", "segoeui.ttf");
    let has_semibold = add("SegoeUI-Semibold", "seguisb.ttf");
    let has_symbol = add("SegoeUISymbol", "seguisym.ttf");
    let has_mono = add("Consolas", "consola.ttf");

    if has_regular || has_semibold || has_symbol {
        let fallback = fonts
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        let mut proportional: Vec<String> = Vec::new();
        if has_regular {
            proportional.push("SegoeUI".into());
        }
        if has_semibold {
            proportional.push("SegoeUI-Semibold".into());
        }
        if has_symbol {
            proportional.push("SegoeUISymbol".into());
        }
        proportional.extend(fallback);
        fonts
            .families
            .insert(FontFamily::Proportional, proportional);

        let mut semibold_family: Vec<String> = Vec::new();
        if has_semibold {
            semibold_family.push("SegoeUI-Semibold".into());
        }
        if has_regular {
            semibold_family.push("SegoeUI".into());
        }
        if has_symbol {
            semibold_family.push("SegoeUISymbol".into());
        }
        semibold_family.extend(
            fonts
                .families
                .get(&FontFamily::Proportional)
                .cloned()
                .unwrap_or_default(),
        );
        fonts
            .families
            .insert(FontFamily::Name(SEMIBOLD.into()), semibold_family);
    }
    if has_mono {
        let fallback = fonts
            .families
            .get(&FontFamily::Monospace)
            .cloned()
            .unwrap_or_default();
        let mut family = vec!["Consolas".to_string()];
        if has_symbol {
            family.push("SegoeUISymbol".into());
        }
        family.extend(fallback);
        fonts.families.insert(FontFamily::Monospace, family);
    }
    ctx.set_fonts(fonts);
}

fn make_visuals(p: &Palette) -> Visuals {
    let mut v = if p.dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.dark_mode = p.dark;
    v.override_text_color = None;
    v.panel_fill = p.panel;
    v.window_fill = p.card;
    v.window_stroke = Stroke::new(1.0, p.border_strong);
    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = CornerRadius::same(10);
    v.extreme_bg_color = p.input;
    v.faint_bg_color = p.panel_alt;
    v.text_edit_bg_color = Some(p.input);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.danger;
    v.window_shadow = Shadow {
        offset: [0, 12],
        blur: 36,
        spread: 0,
        color: p.shadow,
    };
    v.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 20,
        spread: 0,
        color: p.shadow,
    };
    v.selection.bg_fill = alpha(p.accent, 80);
    v.selection.stroke = Stroke::new(1.0, p.accent);

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.panel;
    w.noninteractive.weak_bg_fill = p.panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.noninteractive.corner_radius = CornerRadius::same(8);

    w.inactive.bg_fill = p.panel_alt;
    w.inactive.weak_bg_fill = p.card;
    w.inactive.bg_stroke = Stroke::new(1.0, p.border);
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.corner_radius = CornerRadius::same(8);

    w.hovered.bg_fill = p.card_hover;
    w.hovered.weak_bg_fill = p.card_hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.border_strong);
    w.hovered.fg_stroke = Stroke::new(1.0, p.text);
    w.hovered.corner_radius = CornerRadius::same(8);

    w.active.bg_fill = p.accent_soft;
    w.active.weak_bg_fill = p.accent_soft;
    w.active.bg_stroke = Stroke::new(1.0, p.accent);
    w.active.fg_stroke = Stroke::new(1.0, p.text);
    w.active.corner_radius = CornerRadius::same(8);

    w.open.bg_fill = p.card_hover;
    w.open.weak_bg_fill = p.card_hover;
    w.open.bg_stroke = Stroke::new(1.0, p.border_strong);
    w.open.fg_stroke = Stroke::new(1.0, p.text);
    w.open.corner_radius = CornerRadius::same(8);

    // Более компактные и аккуратные флажки/переключатели.
    v.handle_shape = egui::style::HandleShape::Circle;
    v
}

/// Применяет палитру и типографику для выбранной темы.
pub fn apply_theme(ctx: &Context, mode: ThemeMode) {
    for (theme, mode_variant) in [(Theme::Dark, ThemeMode::Dark), (Theme::Light, ThemeMode::Light)] {
        let p = palette(mode_variant);
        let mut style = (*ctx.style_of(theme)).clone();
        style.visuals = make_visuals(&p);
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 7.0);
        style.spacing.interact_size.y = 32.0;
        style.spacing.scroll.bar_width = 8.0;
        style.spacing.scroll.floating = true;
        style.text_styles.insert(TextStyle::Body, font(14.0));
        style.text_styles.insert(TextStyle::Button, font(13.5));
        style.text_styles.insert(TextStyle::Small, font(11.5));
        style.text_styles.insert(TextStyle::Heading, semibold(20.0));
        style.text_styles.insert(TextStyle::Monospace, mono(12.5));
        ctx.set_style_of(theme, style);
    }
    ctx.set_theme(match mode {
        ThemeMode::Dark => ThemePreference::Dark,
        ThemeMode::Light => ThemePreference::Light,
    });
}
