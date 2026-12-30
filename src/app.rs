use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, CentralPanel, Color32, CornerRadius, CursorIcon, Frame, Id, Label,
    Layout, Margin, Order, Panel, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind,
    TextureHandle, TextureOptions, Ui, Vec2, ViewportCommand,
};
use pagescan::{Progress as ScanProgress, ScanEvent, ScanHandle};

use crate::convert::{PreparedStore, pdf_page_count};
use crate::export;
use crate::formats::{
    ALL_SUPPORTED_EXTENSIONS, ExportEntry, ExportFormat, ExportOutcome, ExportRequest,
    IMAGE_EXTENSIONS, ItemKind, WORD_EXTENSIONS,
};
use crate::image_edit;
use crate::pdf_split;
use crate::updater::{self, UpdateInfo};
use crate::model::{CompressionLevel, ScanColor, Settings, ThemeMode};
use crate::paths::AppPaths;
use crate::preview::{PreviewBitmap, load_bitmap, load_thumbnail, winrt_pdf_page_count};
use crate::scan::{self, ScanMode, ScannerInfo};
use crate::ui::theme::{self, Palette, alpha, font, mono, palette, semibold};
use crate::ui::widgets::{
    BtnKind, badge, btn, card_frame, checkbox, combo_box, field_label, icon_btn, icon_btn_sized,
    info_box, paint_badge, paint_empty_page, progress_bar, rich, rich_bold, section_header,
    segmented, soft_frame, spacer, text_field, truncate_to_width,
};
use crate::util::{
    file_name_lossy, format_bytes, reveal_in_explorer, sanitize_filename, scan_file_name,
};

// ---------------------------------------------------------------------------
// Вспомогательные типы
// ---------------------------------------------------------------------------

struct DocItem {
    id: u64,
    kind: ItemKind,
    source_path: PathBuf,
    original_name: String,
    size: u64,
    modified: Option<std::time::SystemTime>,
    pages: Option<usize>,
    scan_dims: Option<(u32, u32)>,
}

struct ThumbState {
    texture: Option<TextureHandle>,
    dims: (usize, usize),
    loading: bool,
    error: Option<String>,
}

struct ThumbJob {
    id: u64,
    kind: ItemKind,
    path: PathBuf,
}

struct ThumbResult {
    id: u64,
    result: Result<PreviewBitmap, String>,
    pages: Option<usize>,
}

struct PreviewJob {
    generation: u64,
    item_id: u64,
    kind: ItemKind,
    path: PathBuf,
    page: usize,
    max_width: u32,
}

struct PreviewResult {
    generation: u64,
    item_id: u64,
    page: usize,
    max_width: u32,
    result: Result<PreviewBitmap, String>,
}

/// Команды обработки изображения в окне просмотра.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageEditKind {
    /// Автоматическое выравнивание наклона документа.
    Deskew,
    /// Автоматическое удаление серого фона бумаги.
    Whiten,
    /// Сдвиг изображения влево для выравнивания границ страницы.
    ShiftLeft,
    /// Сдвиг изображения вправо для выравнивания границ страницы.
    ShiftRight,
}

impl ImageEditKind {
    fn slug(self) -> &'static str {
        match self {
            Self::Deskew => "deskew",
            Self::Whiten => "whiten",
            Self::ShiftLeft => "shift_left",
            Self::ShiftRight => "shift_right",
        }
    }
}

struct EditJob {
    item_id: u64,
    kind: ImageEditKind,
    source: PathBuf,
    dest: PathBuf,
}

struct EditDone {
    dest: PathBuf,
    width: u32,
    height: u32,
    changed: bool,
    angle_deg: f32,
    shift_px: i32,
}

struct EditResult {
    item_id: u64,
    kind: ImageEditKind,
    result: Result<EditDone, String>,
}

struct ActiveEdit {
    item_id: u64,
    #[allow(dead_code)]
    kind: ImageEditKind,
}

/// Команды фоновому потоку обновлений.
enum UpdateCmd {
    Check,
    Download { info: UpdateInfo, dest: PathBuf },
}

enum UpdateMsg {
    CheckDone(Result<Option<UpdateInfo>, String>),
    DownloadProgress { downloaded: u64, total: u64 },
    DownloadDone(Result<PathBuf, String>),
}

/// Задание на разбор PDF по страницам в JPG.
struct SplitJob {
    item_id: u64,
    path: PathBuf,
    dest_dir: PathBuf,
    stem: String,
}

struct SplitResult {
    item_id: u64,
    result: Result<Vec<pdf_split::SplitPage>, String>,
}

struct ActiveScan {
    run_id: u64,
    mode: ScanMode,
    pages: usize,
    percent: Option<i32>,
    note: Option<String>,
    cancelling: bool,
}

enum ScanMsg {
    Progress {
        run_id: u64,
        percent: Option<i32>,
        note: Option<String>,
    },
    Page {
        run_id: u64,
        number: usize,
        path: PathBuf,
        width: u32,
        height: u32,
        size: u64,
    },
    PageError {
        run_id: u64,
        message: String,
    },
    Done {
        run_id: u64,
        delivered: usize,
        error: Option<(bool, String)>,
    },
}

enum ExportMsg {
    Progress { percent: u8, message: String },
    Done(Result<ExportOutcome, String>),
}

struct ActiveExport {
    format: ExportFormat,
    percent: u8,
    message: String,
    cancel: Arc<AtomicBool>,
    #[allow(dead_code)]
    target: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ZoomMode {
    Fit,
    Custom,
}

/// Пределы масштаба просмотра (1.0 = 100 %, «1:1»).
const ZOOM_MIN: f32 = 0.10;
const ZOOM_MAX: f32 = 5.0;

struct PreviewState {
    texture: Option<TextureHandle>,
    size: (usize, usize),
    loading: bool,
    error: Option<String>,
}

impl Default for PreviewState {
    fn default() -> Self {
        Self {
            texture: None,
            size: (0, 0),
            loading: false,
            error: None,
        }
    }
}

#[derive(Clone)]
enum ModalKind {
    ConfirmOverwrite(Box<ExportRequest>),
    ConfirmClear,
    ExportDone(ExportOutcome),
    ExportError(String),
    ScanError(String),
    UpdateAvailable(UpdateInfo),
    Help,
}

#[derive(Clone, Copy)]
enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

struct Toast {
    text: String,
    kind: ToastKind,
    born: Instant,
}

struct DragState {
    id: u64,
    #[allow(dead_code)]
    start_index: usize,
    target: usize,
}

enum ListCmd {
    Select(u64),
    Up(u64),
    Down(u64),
    Remove(u64),
    Move { id: u64, target: usize },
    /// Разобрать PDF на страницы-JPG и заменить им элемент списка.
    SplitPdf(u64),
}

#[derive(Clone)]
enum ThumbVisual {
    Ready(egui::TextureId, usize, usize),
    Loading,
    Error,
}

struct RowModel {
    id: u64,
    kind: ItemKind,
    splitting: bool,
    name: String,
    badge: String,
    badge_bg: Color32,
    badge_fg: Color32,
    meta: String,
    thumb: ThumbVisual,
}

struct PreviewSnapshot {
    kind: ItemKind,
    name: String,
    badge: String,
    badge_bg: Color32,
    badge_fg: Color32,
    meta: String,
    pages: Option<usize>,
}

struct ActiveScannerRefresh {
    seq: u64,
}

// ---------------------------------------------------------------------------
// Приложение
// ---------------------------------------------------------------------------

pub struct ScanToPdfApp {
    paths: AppPaths,
    settings: Settings,
    pal: Palette,
    renderer_info: String,
    prepared: Arc<PreparedStore>,

    scanners: Vec<ScannerInfo>,
    scanners_loading: bool,
    scanner_error: Option<String>,
    scanner_refresh: ActiveScannerRefresh,
    scanner_tx: mpsc::Sender<(u64, Result<Vec<ScannerInfo>, String>)>,
    scanner_rx: mpsc::Receiver<(u64, Result<Vec<ScannerInfo>, String>)>,

    scan_mode: ScanMode,
    scan_seq: u64,
    scan_active: Option<ActiveScan>,
    scan_tx: mpsc::Sender<ScanMsg>,
    scan_rx: mpsc::Receiver<ScanMsg>,
    scan_handle_slot: Arc<Mutex<Option<ScanHandle>>>,

    next_id: u64,
    items: Vec<DocItem>,
    thumbs: HashMap<u64, ThumbState>,
    thumb_job_tx: mpsc::Sender<ThumbJob>,
    thumb_res_rx: mpsc::Receiver<ThumbResult>,

    selected: Option<u64>,
    preview_page: usize,
    zoom_mode: ZoomMode,
    zoom: f32,
    last_fit_scale: f32,
    preview: PreviewState,
    preview_generation: u64,
    preview_key: Option<(u64, usize, u32)>,
    preview_job_tx: mpsc::Sender<PreviewJob>,
    preview_res_rx: mpsc::Receiver<PreviewResult>,

    edit_job_tx: mpsc::Sender<EditJob>,
    edit_res_rx: mpsc::Receiver<EditResult>,
    edit_active: Option<ActiveEdit>,
    edit_seq: u64,

    update_cmd_tx: mpsc::Sender<UpdateCmd>,
    update_rx: mpsc::Receiver<UpdateMsg>,
    update_checking: bool,
    update_available: Option<UpdateInfo>,
    update_download: Option<(u64, u64)>,
    update_error: Option<String>,
    update_dismissed: Option<String>,
    update_pending_manual: bool,
    update_next_check: Instant,

    split_job_tx: mpsc::Sender<SplitJob>,
    split_res_rx: mpsc::Receiver<SplitResult>,
    split_pending: HashSet<u64>,
    /// Папка последнего добавленного в сеансе файла (для диалога «Добавить файлы»).
    last_add_dir: Option<PathBuf>,

    drag: Option<DragState>,
    row_rects: Vec<(u64, Rect)>,

    format: ExportFormat,
    export_active: Option<ActiveExport>,
    export_tx: mpsc::Sender<ExportMsg>,
    export_rx: mpsc::Receiver<ExportMsg>,
    last_export: Option<ExportOutcome>,

    modal: Option<ModalKind>,
    toasts: Vec<Toast>,

    settings_dirty: bool,
    settings_dirty_since: Option<Instant>,
    smoke_deadline: Option<Instant>,
    smoke_export: Option<(ExportFormat, Instant)>,
    smoke_accept: bool,
}

impl ScanToPdfApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        paths: AppPaths,
        settings: Settings,
        renderer_info: String,
    ) -> Self {
        let ctx = cc.egui_ctx.clone();
        theme::install_fonts(&ctx);
        theme::apply_theme(&ctx, settings.theme);
        let pal = palette(settings.theme);
        if let Err(err) = paths.ensure_session_dirs() {
            log::warn!("не удалось создать временные папки сессии: {err}");
        }
        let prepared = Arc::new(PreparedStore::new());
        let converted_dir = paths.converted_dir.clone();

        let (thumb_job_tx, thumb_job_rx) = mpsc::channel::<ThumbJob>();
        let (thumb_res_tx, thumb_res_rx) = mpsc::channel::<ThumbResult>();
        {
            let store = prepared.clone();
            let cdir = converted_dir.clone();
            let _ = thread::Builder::new()
                .name("thumbnails".into())
                .spawn(move || {
                    while let Ok(job) = thumb_job_rx.recv() {
                        let result = load_thumbnail(job.id, job.kind, &job.path, &store, &cdir);
                        let pages = match job.kind {
                            ItemKind::Image | ItemKind::Scan => Some(1),
                            ItemKind::Pdf => pdf_page_count(&job.path)
                                .or_else(|_| winrt_pdf_page_count(&job.path))
                                .ok(),
                            ItemKind::Word => store
                                .ensure_word_pdf(job.id, &job.path, &cdir)
                                .ok()
                                .map(|d| d.pages),
                        };
                        if thumb_res_tx
                            .send(ThumbResult {
                                id: job.id,
                                result,
                                pages,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
        }

        let (preview_job_tx, preview_job_rx) = mpsc::channel::<PreviewJob>();
        let (preview_res_tx, preview_res_rx) = mpsc::channel::<PreviewResult>();
        {
            let store = prepared.clone();
            let cdir = converted_dir.clone();
            let _ = thread::Builder::new()
                .name("preview".into())
                .spawn(move || {
                    while let Ok(job) = preview_job_rx.recv() {
                        let result = load_bitmap(
                            job.item_id,
                            job.kind,
                            &job.path,
                            job.page,
                            job.max_width,
                            &store,
                            &cdir,
                        );
                        if preview_res_tx
                            .send(PreviewResult {
                                generation: job.generation,
                                item_id: job.item_id,
                                page: job.page,
                                max_width: job.max_width,
                                result,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
        }

        let (edit_job_tx, edit_job_rx) = mpsc::channel::<EditJob>();
        let (edit_res_tx, edit_res_rx) = mpsc::channel::<EditResult>();
        {
            let _ = thread::Builder::new()
                .name("image-edit".into())
                .spawn(move || {
                    while let Ok(job) = edit_job_rx.recv() {
                        let result = match job.kind {
                            ImageEditKind::Deskew => {
                                image_edit::deskew_file(&job.source, &job.dest).map(|o| EditDone {
                                    dest: job.dest.clone(),
                                    width: o.width,
                                    height: o.height,
                                    changed: o.changed,
                                    angle_deg: o.angle_deg,
                                    shift_px: 0,
                                })
                            }
                            ImageEditKind::Whiten => image_edit::whiten_background_file(
                                &job.source, &job.dest,
                            )
                            .map(|o| EditDone {
                                dest: job.dest.clone(),
                                width: o.width,
                                height: o.height,
                                changed: o.changed,
                                angle_deg: 0.0,
                                shift_px: 0,
                            }),
                            ImageEditKind::ShiftLeft | ImageEditKind::ShiftRight => {
                                let direction = if job.kind == ImageEditKind::ShiftLeft {
                                    -1
                                } else {
                                    1
                                };
                                image_edit::shift_horizontal_file(
                                    &job.source, &job.dest, direction,
                                )
                                .map(|o| EditDone {
                                    dest: job.dest.clone(),
                                    width: o.width,
                                    height: o.height,
                                    changed: o.changed,
                                    angle_deg: 0.0,
                                    shift_px: o.shift_px,
                                })
                            }
                        };
                        if !matches!(&result, Ok(done) if done.changed) {
                            let _ = fs::remove_file(&job.dest);
                        }
                        if edit_res_tx
                            .send(EditResult {
                                item_id: job.item_id,
                                kind: job.kind,
                                result,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
        }

        let (update_cmd_tx, update_cmd_rx) = mpsc::channel::<UpdateCmd>();
        let (update_tx, update_rx) = mpsc::channel::<UpdateMsg>();
        {
            let _ = thread::Builder::new()
                .name("updater".into())
                .spawn(move || {
                    while let Ok(cmd) = update_cmd_rx.recv() {
                        match cmd {
                            UpdateCmd::Check => {
                                let res = updater::check_for_update();
                                if update_tx.send(UpdateMsg::CheckDone(res)).is_err() {
                                    break;
                                }
                            }
                            UpdateCmd::Download { info, dest } => {
                                let tx = update_tx.clone();
                                let total_hint = info.asset_size;
                                let res = updater::download_update(&info, &dest, |downloaded, total| {
                                    let _ = tx.send(UpdateMsg::DownloadProgress {
                                        downloaded,
                                        total: if total > 0 { total } else { total_hint },
                                    });
                                });
                                if update_tx
                                    .send(UpdateMsg::DownloadDone(res.map(|_| dest)))
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                });
        }

        let (split_job_tx, split_job_rx) = mpsc::channel::<SplitJob>();
        let (split_res_tx, split_res_rx) = mpsc::channel::<SplitResult>();
        {
            let _ = thread::Builder::new()
                .name("pdf-split".into())
                .spawn(move || {
                    while let Ok(job) = split_job_rx.recv() {
                        let result = pdf_split::split_pdf_to_jpegs(
                            &job.path,
                            &job.dest_dir,
                            &job.stem,
                            pdf_split::SPLIT_DPI,
                        );
                        if split_res_tx
                            .send(SplitResult {
                                item_id: job.item_id,
                                result,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
        }

        let (scan_tx, scan_rx) = mpsc::channel::<ScanMsg>();
        let (export_tx, export_rx) = mpsc::channel::<ExportMsg>();
        let (scanner_tx, scanner_rx) = mpsc::channel();

        let mut app = Self {
            paths,
            settings,
            pal,
            renderer_info,
            prepared,
            scanners: Vec::new(),
            scanners_loading: false,
            scanner_error: None,
            scanner_refresh: ActiveScannerRefresh { seq: 0 },
            scanner_tx,
            scanner_rx,
            scan_mode: ScanMode::Single,
            scan_seq: 0,
            scan_active: None,
            scan_tx,
            scan_rx,
            scan_handle_slot: Arc::new(Mutex::new(None)),
            next_id: 1,
            items: Vec::new(),
            thumbs: HashMap::new(),
            thumb_job_tx,
            thumb_res_rx,
            selected: None,
            preview_page: 0,
            zoom_mode: ZoomMode::Fit,
            zoom: 1.0,
            last_fit_scale: 1.0,
            preview: PreviewState::default(),
            preview_generation: 0,
            preview_key: None,
            preview_job_tx,
            preview_res_rx,
            edit_job_tx,
            edit_res_rx,
            edit_active: None,
            edit_seq: 0,
            update_cmd_tx,
            update_rx,
            update_checking: false,
            update_available: None,
            update_download: None,
            update_error: None,
            update_dismissed: None,
            update_pending_manual: false,
            update_next_check: Instant::now() + Duration::from_secs(6 * 60 * 60),
            split_job_tx,
            split_res_rx,
            split_pending: HashSet::new(),
            last_add_dir: None,
            drag: None,
            row_rects: Vec::new(),
            format: ExportFormat::Folder,
            export_active: None,
            export_tx,
            export_rx,
            last_export: None,
            modal: None,
            toasts: Vec::new(),
            settings_dirty: false,
            settings_dirty_since: None,
            smoke_deadline: std::env::var("SCANTOPDF_SMOKE_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms)),
            smoke_export: std::env::var("SCANTOPDF_SMOKE_EXPORT")
                .ok()
                .and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
                    "folder" | "папка" => Some(ExportFormat::Folder),
                    "zip" => Some(ExportFormat::Zip),
                    "pdf" => Some(ExportFormat::Pdf),
                    _ => None,
                })
                .map(|format| {
                    let delay = std::env::var("SCANTOPDF_SMOKE_EXPORT_DELAY")
                        .ok()
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .unwrap_or(2500);
                    (format, Instant::now() + Duration::from_millis(delay))
                }),
            smoke_accept: std::env::var("SCANTOPDF_SMOKE_ACCEPT")
                .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
        };
        app.zoom_mode = ZoomMode::Fit;
        app.refresh_scanners(&ctx);
        // Автоматическая проверка обновлений при запуске (в фоновом потоке).
        app.request_update_check(false, &ctx);
        // Тестовый хук: предзагрузка файлов для автоматических смоук-проверок
        // (пути разделяются точкой с запятой).
        if let Ok(list) = std::env::var("SCANTOPDF_SMOKE_FILES") {
            let files: Vec<PathBuf> = list
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect();
            if !files.is_empty() {
                app.add_paths(files, &ctx);
            }
        }
        app
    }

    // -----------------------------------------------------------------------
    // Настройки и уведомления
    // -----------------------------------------------------------------------

    fn mark_dirty(&mut self) {
        self.settings_dirty = true;
        if self.settings_dirty_since.is_none() {
            self.settings_dirty_since = Some(Instant::now());
        }
    }

    fn flush_settings(&mut self) {
        if let Err(err) = self.settings.save(&self.paths.settings_file) {
            log::warn!("не удалось сохранить настройки: {err}");
        }
        self.settings_dirty = false;
        self.settings_dirty_since = None;
    }

    fn toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.toasts.push(Toast {
            text: text.into(),
            kind,
            born: Instant::now(),
        });
        if self.toasts.len() > 6 {
            let extra = self.toasts.len() - 6;
            self.toasts.drain(0..extra);
        }
    }

    // -----------------------------------------------------------------------
    // Сканеры
    // -----------------------------------------------------------------------

    fn selected_scanner(&self) -> Option<&ScannerInfo> {
        if let Some(id) = &self.settings.scanner_id {
            if let Some(found) = self.scanners.iter().find(|s| &s.id == id) {
                return Some(found);
            }
        }
        self.scanners.first()
    }

    fn refresh_scanners(&mut self, ctx: &egui::Context) {
        if self.scanners_loading {
            return;
        }
        self.scanners_loading = true;
        self.scanner_error = None;
        self.scanner_refresh.seq += 1;
        let seq = self.scanner_refresh.seq;
        let tx = self.scanner_tx.clone();
        let _ = thread::Builder::new()
            .name("scanner-list".into())
            .spawn(move || {
                let res = scan::list_scanners();
                let _ = tx.send((seq, res));
            });
        ctx.request_repaint();
    }

    fn poll_scanners(&mut self) -> bool {
        let mut changed = false;
        while let Ok((seq, res)) = self.scanner_rx.try_recv() {
            if seq != self.scanner_refresh.seq {
                continue;
            }
            self.scanners_loading = false;
            changed = true;
            match res {
                Ok(list) => {
                    self.scanner_error = None;
                    self.scanners = list;
                    if self.scanners.is_empty() {
                        self.settings.scanner_id = None;
                        self.scan_active = None;
                    } else {
                        let exists = self
                            .settings
                            .scanner_id
                            .as_ref()
                            .map(|id| self.scanners.iter().any(|s| &s.id == id))
                            .unwrap_or(false);
                        if !exists {
                            self.settings.scanner_id = Some(self.scanners[0].id.clone());
                            self.mark_dirty();
                        }
                        self.sync_scan_mode();
                    }
                }
                Err(err) => {
                    self.scanners.clear();
                    self.scanner_error = Some(err);
                }
            }
        }
        changed
    }

    fn sync_scan_mode(&mut self) {
        if let Some(sc) = self.selected_scanner() {
            if self.scan_mode == ScanMode::Single && !sc.has_flatbed() && sc.has_feeder() {
                self.scan_mode = ScanMode::Batch;
            } else if self.scan_mode == ScanMode::Batch && !sc.has_feeder() && sc.has_flatbed() {
                self.scan_mode = ScanMode::Single;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Сканирование
    // -----------------------------------------------------------------------

    fn start_scan(&mut self, mode: ScanMode, ctx: &egui::Context) {
        if self.scan_active.is_some() {
            return;
        }
        let Some(scanner) = self.selected_scanner().cloned() else {
            self.toast(ToastKind::Warning, "Сканер не выбран — обновите список сканеров.");
            return;
        };
        let gray = self.settings.scan_color == ScanColor::Gray;
        let options = match scan::build_options(&scanner, mode, self.settings.scan_dpi, gray, self.settings.duplex) {
            Ok(o) => o,
            Err(err) => {
                self.toast(ToastKind::Warning, err);
                return;
            }
        };
        self.scan_seq += 1;
        let run_id = self.scan_seq;
        self.scan_active = Some(ActiveScan {
            run_id,
            mode,
            pages: 0,
            percent: Some(0),
            note: None,
            cancelling: false,
        });
        let tx = self.scan_tx.clone();
        let slot = self.scan_handle_slot.clone();
        let scans_dir = self.paths.scans_dir.clone();
        let _ = thread::Builder::new()
            .name("scan-manager".into())
            .spawn(move || {
                let tx_cb = tx.clone();
                let slot_cb = slot.clone();
                let dir_cb = scans_dir.clone();
                let result = pagescan::start_scan(&options, move |_handle, event| match event {
                    ScanEvent::Progress(ScanProgress::Percent(p)) => {
                        let _ = tx_cb.send(ScanMsg::Progress {
                            run_id,
                            percent: Some(p.clamp(0, 100)),
                            note: None,
                        });
                    }
                    ScanEvent::Progress(ScanProgress::Receiving) => {
                        let _ = tx_cb.send(ScanMsg::Progress {
                            run_id,
                            percent: None,
                            note: None,
                        });
                    }
                    ScanEvent::Progress(ScanProgress::PageDone(n)) => {
                        let _ = tx_cb.send(ScanMsg::Progress {
                            run_id,
                            percent: Some(100),
                            note: Some(format!("Стр. {n} готова")),
                        });
                    }
                    ScanEvent::Progress(_) => {}
                    ScanEvent::Page { number, image } => {
                        let path = dir_cb.join(format!(
                            "scan_{}_{}_{}.jpg",
                            run_id,
                            number,
                            crate::paths::unix_millis()
                        ));
                        match scan::save_scan_page_jpeg(&image, &path, 95) {
                            Ok((width, height)) => {
                                let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                                let _ = tx_cb.send(ScanMsg::Page {
                                    run_id,
                                    number,
                                    path,
                                    width,
                                    height,
                                    size,
                                });
                            }
                            Err(err) => {
                                log::error!("не удалось сохранить страницу скана: {err}");
                                let _ = tx_cb.send(ScanMsg::PageError {
                                    run_id,
                                    message: err,
                                });
                            }
                        }
                    }
                    ScanEvent::Done(outcome) => {
                        if let Ok(mut guard) = slot_cb.lock() {
                            *guard = None;
                        }
                        let error = outcome
                            .error
                            .map(|e| (e.kind == pagescan::ErrorKind::Cancelled, e.message));
                        let _ = tx_cb.send(ScanMsg::Done {
                            run_id,
                            delivered: outcome.delivered,
                            error,
                        });
                    }
                    _ => {}
                });
                match result {
                    Ok(handle) => {
                        if let Ok(mut guard) = slot.lock() {
                            *guard = Some(handle);
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(ScanMsg::Done {
                            run_id,
                            delivered: 0,
                            error: Some((false, err.message)),
                        });
                    }
                }
            });
        ctx.request_repaint();
    }

    fn cancel_scan(&mut self) {
        if let Some(active) = &mut self.scan_active {
            active.cancelling = true;
        }
        if let Ok(guard) = self.scan_handle_slot.lock() {
            if let Some(handle) = guard.as_ref() {
                handle.cancel();
            }
        }
    }

    fn poll_scan(&mut self, ctx: &egui::Context) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.scan_rx.try_recv() {
            changed = true;
            match msg {
                ScanMsg::Progress { run_id, percent, note } => {
                    if let Some(active) = &mut self.scan_active {
                        if active.run_id == run_id {
                            if let Some(p) = percent {
                                active.percent = Some(p);
                            }
                            if note.is_some() {
                                active.note = note;
                            }
                        }
                    }
                }
                ScanMsg::PageError { run_id, message } => {
                    let current = self.scan_active.as_ref().map(|a| a.run_id) == Some(run_id);
                    if current {
                        self.toast(ToastKind::Error, format!("Ошибка сохранения страницы: {message}"));
                    }
                }
                ScanMsg::Page {
                    run_id,
                    number,
                    path,
                    width,
                    height,
                    size,
                } => {
                    let current = self.scan_active.as_ref().map(|a| a.run_id) == Some(run_id);
                    if !current {
                        continue;
                    }
                    let id = self.next_id;
                    self.next_id += 1;
                    self.items.push(DocItem {
                        id,
                        kind: ItemKind::Scan,
                        source_path: path.clone(),
                        original_name: String::new(),
                        size,
                        modified: None,
                        pages: Some(1),
                        scan_dims: Some((width, height)),
                    });
                    self.thumbs.insert(
                        id,
                        ThumbState {
                            texture: None,
                            dims: (0, 0),
                            loading: true,
                            error: None,
                        },
                    );
                    let _ = self.thumb_job_tx.send(ThumbJob {
                        id,
                        kind: ItemKind::Scan,
                        path,
                    });
                    if let Some(active) = &mut self.scan_active {
                        active.pages += 1;
                        active.note = Some(format!("Получена страница {number}"));
                    }
                    self.select_item(id);
                }
                ScanMsg::Done {
                    run_id,
                    delivered,
                    error,
                } => {
                    let is_current = self.scan_active.as_ref().map(|a| a.run_id) == Some(run_id);
                    if !is_current {
                        continue;
                    }
                    let active = self.scan_active.take().unwrap();
                    if let Ok(mut guard) = self.scan_handle_slot.lock() {
                        *guard = None;
                    }
                    let pages = active.pages.max(if error.is_none() { delivered } else { 0 });
                    let mode_label = match active.mode {
                        ScanMode::Single => "сканирование",
                        ScanMode::Batch => "пакетное сканирование",
                    };
                    match error {
                        None => {
                            if pages == 0 {
                                self.toast(
                                    ToastKind::Warning,
                                    "Сканер завершил работу, но не вернул ни одной страницы.",
                                );
                            } else {
                                self.toast(
                                    ToastKind::Success,
                                    format!("Готово: получено страниц — {pages}."),
                                );
                            }
                        }
                        Some((true, _)) => {
                            self.toast(
                                ToastKind::Info,
                                format!("{mode_label} отменено. Получено страниц: {pages}."),
                            );
                        }
                        Some((false, message)) => {
                            if pages > 0 {
                                self.toast(
                                    ToastKind::Warning,
                                    format!(
                                        "Сканирование прервано после {pages} стр. Причина: {message}"
                                    ),
                                );
                            } else {
                                self.modal = Some(ModalKind::ScanError(message));
                            }
                        }
                    }
                }
            }
        }
        if changed {
            ctx.request_repaint();
        }
        changed
    }

    // -----------------------------------------------------------------------
    // Файлы и миниатюры
    // -----------------------------------------------------------------------

    fn add_paths(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        let mut added = 0usize;
        let mut skipped = 0usize;
        let mut first_id: Option<u64> = None;
        let mut first_dir: Option<PathBuf> = None;
        for path in paths {
            if !path.is_file() {
                skipped += 1;
                continue;
            }
            let Some(kind) = ItemKind::from_path(&path) else {
                skipped += 1;
                continue;
            };
            let meta = match fs::metadata(&path) {
                Ok(m) => m,
                Err(err) => {
                    log::warn!("файл недоступен {}: {err}", path.display());
                    skipped += 1;
                    continue;
                }
            };
            let id = self.next_id;
            self.next_id += 1;
            let name = file_name_lossy(&path);
            self.items.push(DocItem {
                id,
                kind,
                source_path: path.clone(),
                original_name: name,
                size: meta.len(),
                modified: meta.modified().ok(),
                pages: if kind.is_image_like() { Some(1) } else { None },
                scan_dims: None,
            });
            self.thumbs.insert(
                id,
                ThumbState {
                    texture: None,
                    dims: (0, 0),
                    loading: true,
                    error: None,
                },
            );
            if first_dir.is_none() {
                first_dir = path.parent().filter(|p| p.is_dir()).map(|p| p.to_path_buf());
            }
            let _ = self.thumb_job_tx.send(ThumbJob { id, kind, path });
            if first_id.is_none() {
                first_id = Some(id);
            }
            added += 1;
        }
        if added > 0 {
            // Запоминаем папку добавленных файлов на время сеанса: в ней же откроется
            // следующий диалог выбора файлов.
            if let Some(dir) = first_dir {
                self.last_add_dir = Some(dir);
            }
            if let Some(id) = first_id {
                self.select_item(id);
            }
            self.toast(
                ToastKind::Success,
                format!("Добавлено файлов: {added}."),
            );
        }
        if skipped > 0 {
            self.toast(
                ToastKind::Warning,
                format!("Пропущено неподдерживаемых или недоступных файлов: {skipped}."),
            );
        }
        ctx.request_repaint();
    }

    fn pick_files(&mut self, ctx: &egui::Context) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Добавить файлы")
            .add_filter("Поддерживаемые файлы", ALL_SUPPORTED_EXTENSIONS)
            .add_filter("Изображения", IMAGE_EXTENSIONS)
            .add_filter("PDF", &["pdf"])
            .add_filter("Документы Word", WORD_EXTENSIONS);
        // В течение сеанса диалог открывается в папке последнего добавленного файла
        // (независимо от того, выбран он диалогом или перетащен в окно); при первом
        // открытии — папка рядом с папкой сохранения.
        let start_dir = self
            .last_add_dir
            .clone()
            .filter(|p| p.is_dir())
            .or_else(|| {
                let out = PathBuf::from(self.settings.output_dir.trim());
                out.parent().filter(|p| p.is_dir()).map(|p| p.to_path_buf())
            });
        if let Some(dir) = start_dir {
            dialog = dialog.set_directory(dir);
        }
        if let Some(files) = dialog.pick_files() {
            self.add_paths(files, ctx);
        }
    }

    fn pick_output_dir(&mut self, ctx: &egui::Context) {
        let current = PathBuf::from(self.settings.output_dir.trim());
        let start = if current.is_dir() {
            Some(current)
        } else {
            current.parent().filter(|p| p.is_dir()).map(|p| p.to_path_buf())
        };
        let mut dialog = rfd::FileDialog::new().set_title("Выберите папку для сохранения");
        if let Some(dir) = start {
            dialog = dialog.set_directory(dir);
        }
        if let Some(dir) = dialog.pick_folder() {
            self.settings.output_dir = dir.to_string_lossy().into_owned();
            self.mark_dirty();
        }
        ctx.request_repaint();
    }

    fn poll_thumbs(&mut self, ctx: &egui::Context) -> bool {
        let mut any_loading = false;
        let mut changed = false;
        while let Ok(res) = self.thumb_res_rx.try_recv() {
            let exists = self.items.iter().any(|i| i.id == res.id);
            if !exists {
                continue;
            }
            changed = true;
            if let Some(pages) = res.pages {
                if pages > 0 {
                    if let Some(item) = self.items.iter_mut().find(|i| i.id == res.id) {
                        if item.pages.is_none() {
                            item.pages = Some(pages);
                        }
                    }
                }
            }
            let state = match res.result {
                Ok(bmp) => {
                    let image = egui::ColorImage::from_rgb([bmp.width, bmp.height], &bmp.rgb);
                    let tex = ctx.load_texture(
                        format!("thumb_{}", res.id),
                        image,
                        TextureOptions::LINEAR,
                    );
                    ThumbState {
                        texture: Some(tex),
                        dims: (bmp.width, bmp.height),
                        loading: false,
                        error: None,
                    }
                }
                Err(err) => {
                    log::warn!("не удалось построить миниатюру для элемента {}: {err}", res.id);
                    ThumbState {
                        texture: None,
                        dims: (0, 0),
                        loading: false,
                        error: Some(err),
                    }
                }
            };
            self.thumbs.insert(res.id, state);
        }
        if changed {
            ctx.request_repaint();
        }
        for item in &self.items {
            if let Some(state) = self.thumbs.get(&item.id) {
                if state.loading {
                    any_loading = true;
                }
            } else {
                any_loading = true;
            }
        }
        any_loading
    }

    fn remove_item(&mut self, id: u64) {
        let Some(pos) = self.items.iter().position(|i| i.id == id) else {
            return;
        };
        self.items.remove(pos);
        self.thumbs.remove(&id);
        if self.drag.as_ref().map(|d| d.id) == Some(id) {
            self.drag = None;
        }
        if self.selected == Some(id) {
            self.preview_key = None;
            self.preview_page = 0;
            self.selected = if self.items.is_empty() {
                None
            } else {
                Some(self.items[pos.min(self.items.len() - 1)].id)
            };
        }
    }

    fn clear_all(&mut self) {
        self.items.clear();
        self.thumbs.clear();
        self.selected = None;
        self.drag = None;
        self.row_rects.clear();
        self.preview_key = None;
        self.preview_page = 0;
    }

    fn move_item_up(&mut self, id: u64) {
        if let Some(pos) = self.items.iter().position(|i| i.id == id) {
            if pos > 0 {
                self.items.swap(pos - 1, pos);
            }
        }
    }

    fn move_item_down(&mut self, id: u64) {
        if let Some(pos) = self.items.iter().position(|i| i.id == id) {
            if pos + 1 < self.items.len() {
                self.items.swap(pos, pos + 1);
            }
        }
    }

    fn apply_list_cmd(&mut self, cmd: ListCmd, ctx: &egui::Context) {
        match cmd {
            ListCmd::Select(id) => self.select_item(id),
            ListCmd::Up(id) => self.move_item_up(id),
            ListCmd::Down(id) => self.move_item_down(id),
            ListCmd::Remove(id) => {
                self.remove_item(id);
                ctx.request_repaint();
            }
            ListCmd::Move { id, target } => {
                let Some(from) = self.items.iter().position(|i| i.id == id) else {
                    return;
                };
                let len = self.items.len();
                let target = target.min(len);
                if target == from || target == from + 1 {
                    return;
                }
                let item = self.items.remove(from);
                let insert_at = if target > from { target - 1 } else { target };
                let insert_at = insert_at.min(self.items.len());
                self.items.insert(insert_at, item);
                ctx.request_repaint();
            }
            ListCmd::SplitPdf(id) => self.request_pdf_split(id, ctx),
        }
    }

    fn select_item(&mut self, id: u64) {
        if self.selected != Some(id) {
            self.selected = Some(id);
            self.preview_page = 0;
            self.preview_key = None;
            self.zoom_mode = ZoomMode::Fit;
        }
    }

    fn scan_ordinal(&self, id: u64) -> usize {
        let mut ordinal = 0usize;
        for item in &self.items {
            if item.kind == ItemKind::Scan {
                ordinal += 1;
            }
            if item.id == id {
                return ordinal;
            }
        }
        ordinal.max(1)
    }

    fn display_name(&self, item: &DocItem) -> String {
        if item.kind == ItemKind::Scan {
            scan_file_name(&self.settings.title, self.scan_ordinal(item.id))
        } else {
            item.original_name.clone()
        }
    }

    fn selected_item(&self) -> Option<&DocItem> {
        let id = self.selected?;
        self.items.iter().find(|i| i.id == id)
    }

    fn badge_for(&self, item: &DocItem) -> (String, Color32, Color32) {
        let text = item.kind.badge(&item.source_path);
        let (bg, fg) = badge_colors(&self.pal, item.kind);
        (text, bg, fg)
    }

    fn meta_for(&self, item: &DocItem) -> String {
        match item.kind {
            ItemKind::Scan => match item.scan_dims {
                Some((w, h)) => format!("{w}×{h} px · {}", format_bytes(item.size)),
                None => format!("Скан · {}", format_bytes(item.size)),
            },
            ItemKind::Image => format!("Изображение · {}", format_bytes(item.size)),
            ItemKind::Pdf | ItemKind::Word => match item.pages {
                Some(n) if n > 0 => format!("{} стр. · {}", n, format_bytes(item.size)),
                _ => format!("{} · {}", item.kind.label(), format_bytes(item.size)),
            },
        }
    }

    fn build_rows(&self) -> Vec<RowModel> {
        let mut scan_counter = 0usize;
        let mut rows = Vec::with_capacity(self.items.len());
        for item in &self.items {
            let name = if item.kind == ItemKind::Scan {
                scan_counter += 1;
                scan_file_name(&self.settings.title, scan_counter)
            } else {
                item.original_name.clone()
            };
            let (badge, badge_bg, badge_fg) = self.badge_for(item);
            let thumb = match self.thumbs.get(&item.id) {
                Some(ThumbState {
                    texture: Some(tex),
                    dims: (w, h),
                    ..
                }) => ThumbVisual::Ready(tex.id(), (*w).max(1), (*h).max(1)),
                Some(state) if state.error.is_some() => ThumbVisual::Error,
                _ => ThumbVisual::Loading,
            };
            rows.push(RowModel {
                id: item.id,
                kind: item.kind,
                splitting: self.split_pending.contains(&item.id),
                name,
                badge,
                badge_bg,
                badge_fg,
                meta: self.meta_for(item),
                thumb,
            });
        }
        rows
    }

    fn preview_snapshot(&self) -> Option<PreviewSnapshot> {
        let item = self.selected_item()?;
        let (badge, badge_bg, badge_fg) = self.badge_for(item);
        Some(PreviewSnapshot {
            kind: item.kind,
            name: self.display_name(item),
            badge,
            badge_bg,
            badge_fg,
            meta: self.meta_for(item),
            pages: item.pages,
        })
    }

    // -----------------------------------------------------------------------
    // Предпросмотр
    // -----------------------------------------------------------------------

    fn max_preview_width(&self) -> u32 {
        match self.zoom_mode {
            ZoomMode::Fit => 2400,
            ZoomMode::Custom => 3000,
        }
    }

    fn request_preview_if_needed(&mut self, ctx: &egui::Context) {
        let Some((item_id, kind, path, pages)) = self
            .selected_item()
            .map(|item| (item.id, item.kind, item.source_path.clone(), item.pages))
        else {
            if self.preview_key.is_some() || self.preview.texture.is_some() || self.preview.loading {
                self.preview_key = None;
                self.preview = PreviewState::default();
                self.preview_generation += 1;
            }
            return;
        };
        let max_page = pages.unwrap_or(1).max(1);
        if self.preview_page >= max_page {
            self.preview_page = max_page - 1;
        }
        let max_width = self.max_preview_width();
        let key = (item_id, self.preview_page, max_width);
        if self.preview_key == Some(key) {
            return;
        }
        self.preview_key = Some(key);
        self.preview_generation += 1;
        self.preview = PreviewState {
            texture: None,
            size: (0, 0),
            loading: true,
            error: None,
        };
        let _ = self.preview_job_tx.send(PreviewJob {
            generation: self.preview_generation,
            item_id,
            kind,
            path,
            page: self.preview_page,
            max_width,
        });
        ctx.request_repaint();
    }

    fn poll_preview(&mut self, ctx: &egui::Context) -> bool {
        let mut loading = false;
        while let Ok(res) = self.preview_res_rx.try_recv() {
            if res.generation != self.preview_generation {
                continue;
            }
            let key_matches = self.preview_key == Some((res.item_id, res.page, res.max_width));
            if !key_matches {
                continue;
            }
            match res.result {
                Ok(bmp) => {
                    let image = egui::ColorImage::from_rgb([bmp.width, bmp.height], &bmp.rgb);
                    let tex = ctx.load_texture(
                        format!("preview_{}", res.generation),
                        image,
                        TextureOptions::LINEAR,
                    );
                    self.preview = PreviewState {
                        texture: Some(tex),
                        size: (bmp.width, bmp.height),
                        loading: false,
                        error: None,
                    };
                }
                Err(err) => {
                    log::warn!("не удалось построить предпросмотр: {err}");
                    self.preview = PreviewState {
                        texture: None,
                        size: (0, 0),
                        loading: false,
                        error: Some(err),
                    };
                }
            }
            ctx.request_repaint();
        }
        if self.preview.loading {
            loading = true;
        }
        loading
    }

    // -----------------------------------------------------------------------
    // Обработка изображения: выравнивание и удаление фона
    // -----------------------------------------------------------------------

    fn request_image_edit(&mut self, kind: ImageEditKind, ctx: &egui::Context) {
        if self.edit_active.is_some() || self.export_active.is_some() {
            return;
        }
        let Some((item_id, source)) = self.selected_item().and_then(|item| {
            if item.kind.is_image_like() {
                Some((item.id, item.source_path.clone()))
            } else {
                None
            }
        }) else {
            return;
        };
        if let Err(err) = fs::create_dir_all(&self.paths.temp_dir) {
            self.toast(
                ToastKind::Error,
                format!("Не удалось подготовить папку для обработки: {err}"),
            );
            return;
        }
        self.edit_seq += 1;
        let dest = self.paths.temp_dir.join(format!(
            "edit_{item_id}_{}_{}.jpg",
            self.edit_seq,
            kind.slug()
        ));
        let job = EditJob {
            item_id,
            kind,
            source,
            dest,
        };
        if self.edit_job_tx.send(job).is_err() {
            self.toast(ToastKind::Error, "Обработчик изображений недоступен.");
            return;
        }
        log::info!("запуск обработки изображения {item_id}: {kind:?}");
        self.edit_active = Some(ActiveEdit { item_id, kind });
        ctx.request_repaint();
    }

    fn poll_edits(&mut self, ctx: &egui::Context) -> bool {
        while let Ok(res) = self.edit_res_rx.try_recv() {
            if self
                .edit_active
                .as_ref()
                .is_some_and(|a| a.item_id == res.item_id && a.kind == res.kind)
            {
                self.edit_active = None;
            }
            let kind = res.kind;
            let Some(index) = self.items.iter().position(|i| i.id == res.item_id) else {
                if let Ok(done) = &res.result {
                    let _ = fs::remove_file(&done.dest);
                }
                ctx.request_repaint();
                continue;
            };
            match res.result {
                Ok(done) if done.changed => {
                    let (old_path, item_kind) = {
                        let item = &mut self.items[index];
                        let old = std::mem::replace(&mut item.source_path, done.dest.clone());
                        if let Ok(meta) = fs::metadata(&done.dest) {
                            item.size = meta.len();
                            item.modified = meta.modified().ok();
                        }
                        item.pages = Some(1);
                        if item.kind == ItemKind::Scan {
                            item.scan_dims = Some((done.width, done.height));
                        }
                        (old, item.kind)
                    };
                    // Убираем прежний промежуточный файл обработки (если он наш, временный).
                    if old_path != done.dest
                        && old_path.parent() == Some(self.paths.temp_dir.as_path())
                        && old_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("edit_"))
                    {
                        let _ = fs::remove_file(&old_path);
                    }
                    // Перестраиваем миниатюру и предпросмотр по новому файлу.
                    self.thumbs.insert(
                        res.item_id,
                        ThumbState {
                            texture: None,
                            dims: (0, 0),
                            loading: true,
                            error: None,
                        },
                    );
                    let _ = self.thumb_job_tx.send(ThumbJob {
                        id: res.item_id,
                        kind: item_kind,
                        path: done.dest.clone(),
                    });
                    self.preview_key = None;
                    self.preview = PreviewState::default();
                    self.preview_generation += 1;
                    let text = match kind {
                        ImageEditKind::Deskew => format!(
                            "Изображение выровнено: поворот на {:.1}°.",
                            done.angle_deg.abs()
                        ),
                        ImageEditKind::Whiten => "Фон бумаги осветлён до белого.".to_string(),
                        ImageEditKind::ShiftLeft => format!(
                            "Изображение сдвинуто влево на {} px.",
                            done.shift_px.abs()
                        ),
                        ImageEditKind::ShiftRight => format!(
                            "Изображение сдвинуто вправо на {} px.",
                            done.shift_px.abs()
                        ),
                    };
                    self.toast(ToastKind::Success, text);
                }
                Ok(_) => {
                    let text = match kind {
                        ImageEditKind::Deskew => {
                            "Изображение уже выровнено — наклон не обнаружен."
                        }
                        ImageEditKind::Whiten => "Фон уже белый — обработка не требуется.",
                        ImageEditKind::ShiftLeft => {
                            "Слева нет пустого белого поля — сдвиг влево невозможен."
                        }
                        ImageEditKind::ShiftRight => {
                            "Справа нет пустого белого поля — сдвиг вправо невозможен."
                        }
                    };
                    self.toast(ToastKind::Info, text);
                }
                Err(err) => {
                    let action = match kind {
                        ImageEditKind::Deskew => "выровнять изображение",
                        ImageEditKind::Whiten => "убрать фон",
                        ImageEditKind::ShiftLeft | ImageEditKind::ShiftRight => {
                            "сдвинуть изображение"
                        }
                    };
                    log::warn!("не удалось {action}: {err}");
                    self.toast(ToastKind::Error, format!("Не удалось {action}: {err}"));
                }
            }
            ctx.request_repaint();
        }
        self.edit_active.is_some()
    }

    // -----------------------------------------------------------------------
    // Разбор PDF на страницы-JPG
    // -----------------------------------------------------------------------

    fn request_pdf_split(&mut self, item_id: u64, ctx: &egui::Context) {
        if self.split_pending.contains(&item_id) {
            return;
        }
        let Some(item) = self
            .items
            .iter()
            .find(|i| i.id == item_id && i.kind == ItemKind::Pdf)
        else {
            return;
        };
        let path = item.source_path.clone();
        let stem = Path::new(&item.original_name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "PDF".to_string());
        let dest_dir = self.paths.temp_dir.join(format!("pdfsplit_{item_id}"));
        let _ = fs::remove_dir_all(&dest_dir);
        if let Err(err) = fs::create_dir_all(&dest_dir) {
            self.toast(
                ToastKind::Error,
                format!("Не удалось подготовить папку для разбора PDF: {err}"),
            );
            return;
        }
        let job = SplitJob {
            item_id,
            path,
            dest_dir,
            stem,
        };
        if self.split_job_tx.send(job).is_err() {
            self.toast(ToastKind::Error, "Обработчик PDF недоступен.");
            return;
        }
        self.split_pending.insert(item_id);
        log::info!("запуск разбора PDF на страницы: элемент {item_id}");
        ctx.request_repaint();
    }

    fn poll_split(&mut self, ctx: &egui::Context) -> bool {
        while let Ok(res) = self.split_res_rx.try_recv() {
            self.split_pending.remove(&res.item_id);
            let Some(index) = self.items.iter().position(|i| i.id == res.item_id) else {
                // Элемент уже удалён из списка — убираем временные страницы.
                if let Ok(pages) = res.result {
                    for page in pages {
                        let _ = fs::remove_file(&page.path);
                    }
                }
                ctx.request_repaint();
                continue;
            };
            match res.result {
                Ok(pages) if !pages.is_empty() => {
                    let was_selected = self.selected == Some(res.item_id);
                    let mut new_items = Vec::with_capacity(pages.len());
                    let mut new_ids = Vec::with_capacity(pages.len());
                    for page in &pages {
                        let id = self.next_id;
                        self.next_id += 1;
                        new_ids.push(id);
                        new_items.push(DocItem {
                            id,
                            kind: ItemKind::Image,
                            source_path: page.path.clone(),
                            original_name: page.name.clone(),
                            size: page.size,
                            modified: fs::metadata(&page.path)
                                .ok()
                                .and_then(|m| m.modified().ok()),
                            pages: Some(1),
                            scan_dims: None,
                        });
                    }
                    let count = new_items.len();
                    let first_id = new_ids[0];
                    // Заменяем PDF-элемент страницами на том же месте списка.
                    self.items.remove(index);
                    let tail = self.items.split_off(index);
                    self.items.extend(new_items);
                    self.items.extend(tail);
                    for (id, page) in new_ids.iter().zip(pages.iter()) {
                        self.thumbs.insert(
                            *id,
                            ThumbState {
                                texture: None,
                                dims: (0, 0),
                                loading: true,
                                error: None,
                            },
                        );
                        let _ = self.thumb_job_tx.send(ThumbJob {
                            id: *id,
                            kind: ItemKind::Image,
                            path: page.path.clone(),
                        });
                    }
                    if was_selected {
                        self.selected = Some(first_id);
                        self.preview_page = 0;
                        self.preview_key = None;
                        self.preview = PreviewState::default();
                        self.preview_generation += 1;
                        self.zoom_mode = ZoomMode::Fit;
                    }
                    log::info!("PDF разобран: элемент {} → {} стр.", res.item_id, count);
                    self.toast(
                        ToastKind::Success,
                        format!("PDF разобран на страницы: {count} JPG."),
                    );
                }
                Ok(_) => {
                    self.toast(ToastKind::Warning, "В PDF нет страниц.");
                }
                Err(err) => {
                    log::warn!("не удалось разобрать PDF: {err}");
                    self.toast(
                        ToastKind::Error,
                        format!("Не удалось разобрать PDF: {err}"),
                    );
                }
            }
            ctx.request_repaint();
        }
        !self.split_pending.is_empty()
    }

    // -----------------------------------------------------------------------
    // Автоматическое обновление
    // -----------------------------------------------------------------------

    fn request_update_check(&mut self, manual: bool, ctx: &egui::Context) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        self.update_pending_manual = manual;
        self.update_error = None;
        if manual {
            self.update_next_check = Instant::now() + Duration::from_secs(6 * 60 * 60);
        }
        if self.update_cmd_tx.send(UpdateCmd::Check).is_err() {
            self.update_checking = false;
            self.update_pending_manual = false;
            self.update_error = Some("служба обновлений недоступна".into());
            if manual {
                self.toast(ToastKind::Error, "Служба обновлений недоступна.");
            }
        }
        ctx.request_repaint();
    }

    fn start_update_download(&mut self, info: UpdateInfo, ctx: &egui::Context) {
        if self.update_download.is_some() {
            return;
        }
        let dest = std::env::temp_dir().join(format!("ScanToPdf-Setup-{}.exe", info.version));
        self.update_error = None;
        if self
            .update_cmd_tx
            .send(UpdateCmd::Download {
                info: info.clone(),
                dest,
            })
            .is_err()
        {
            self.toast(ToastKind::Error, "Служба обновлений недоступна.");
            return;
        }
        log::info!("загрузка обновления {}", info.version);
        self.update_download = Some((0, info.asset_size));
        ctx.request_repaint();
    }

    fn poll_updates(&mut self, ctx: &egui::Context) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.update_rx.try_recv() {
            changed = true;
            match msg {
                UpdateMsg::CheckDone(res) => {
                    self.update_checking = false;
                    let manual = self.update_pending_manual;
                    self.update_pending_manual = false;
                    match res {
                        Ok(Some(info)) => {
                            log::info!(
                                "доступно обновление {} (установлена {})",
                                info.version,
                                updater::CURRENT_VERSION
                            );
                            self.update_available = Some(info.clone());
                            let dismissed =
                                self.update_dismissed.as_deref() == Some(info.version.as_str());
                            if !dismissed && self.modal.is_none() {
                                self.update_error = None;
                                self.modal = Some(ModalKind::UpdateAvailable(info.clone()));
                            } else if manual {
                                self.toast(
                                    ToastKind::Info,
                                    format!("Доступно обновление {}.", info.version),
                                );
                            }
                        }
                        Ok(None) => {
                            log::info!(
                                "проверка обновлений: установлена последняя версия ({})",
                                updater::CURRENT_VERSION
                            );
                            self.update_available = None;
                            if manual {
                                self.toast(
                                    ToastKind::Success,
                                    format!(
                                        "Установлена последняя версия ({}).",
                                        updater::CURRENT_VERSION
                                    ),
                                );
                            }
                        }
                        Err(err) => {
                            log::warn!("не удалось проверить обновления: {err}");
                            self.update_error = Some(err.clone());
                            if manual {
                                self.toast(
                                    ToastKind::Warning,
                                    format!("Не удалось проверить обновления: {err}"),
                                );
                            }
                        }
                    }
                }
                UpdateMsg::DownloadProgress { downloaded, total } => {
                    self.update_download = Some((downloaded, total));
                }
                UpdateMsg::DownloadDone(res) => {
                    self.update_download = None;
                    match res {
                        Ok(path) => {
                            log::info!("обновление загружено: {}", path.display());
                            match updater::spawn_installer_after_exit(&path, std::process::id()) {
                                Ok(()) => {
                                    log::info!("запуск установщика обновления и выход из приложения");
                                    ctx.send_viewport_cmd(ViewportCommand::Close);
                                }
                                Err(err) => {
                                    log::warn!("{err}");
                                    self.update_error = Some(err.clone());
                                    self.toast(
                                        ToastKind::Error,
                                        format!("Не удалось запустить установщик: {err}"),
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            log::warn!("не удалось скачать обновление: {err}");
                            self.update_error = Some(err.clone());
                            self.toast(
                                ToastKind::Error,
                                format!("Не удалось скачать обновление: {err}"),
                            );
                        }
                    }
                }
            }
            ctx.request_repaint();
        }
        changed
    }

    fn zoom_in(&mut self) {
        let base = if self.zoom_mode == ZoomMode::Fit {
            self.last_fit_scale.max(0.05)
        } else {
            self.zoom
        };
        let next = (base * 1.2 * 20.0).round() / 20.0;
        self.zoom = next.clamp(ZOOM_MIN, ZOOM_MAX);
        self.zoom_mode = ZoomMode::Custom;
    }

    fn zoom_out(&mut self) {
        let base = if self.zoom_mode == ZoomMode::Fit {
            self.last_fit_scale.max(0.05)
        } else {
            self.zoom
        };
        let next = (base / 1.2 * 20.0).round() / 20.0;
        self.zoom = next.clamp(ZOOM_MIN, ZOOM_MAX);
        self.zoom_mode = ZoomMode::Custom;
    }

    fn set_fit(&mut self) {
        self.zoom_mode = ZoomMode::Fit;
    }

    fn set_actual(&mut self) {
        self.zoom_mode = ZoomMode::Custom;
        self.zoom = 1.0;
    }

    // -----------------------------------------------------------------------
    // Экспорт
    // -----------------------------------------------------------------------

    fn build_export_request(
        &self,
        format: ExportFormat,
        title: String,
        output_dir: PathBuf,
    ) -> ExportRequest {
        let mut scan_index = 0usize;
        let entries = self
            .items
            .iter()
            .map(|item| {
                let export_name = if item.kind == ItemKind::Scan {
                    scan_index += 1;
                    scan_file_name(&title, scan_index)
                } else if item.original_name.is_empty() {
                    // Например, картинка после обработки: путь ведёт во временный файл,
                    // а имя для экспорта должно остаться исходным.
                    file_name_lossy(&item.source_path)
                } else {
                    item.original_name.clone()
                };
                ExportEntry {
                    id: item.id,
                    kind: item.kind,
                    source_path: item.source_path.clone(),
                    export_name,
                    source_size: item.size,
                    modified: item.modified,
                }
            })
            .collect();
        ExportRequest {
            format,
            title,
            output_dir,
            compression: self.settings.compression,
            entries,
        }
    }

    fn request_export(&mut self, ctx: &egui::Context) {
        if self.export_active.is_some() {
            return;
        }
        if self.items.is_empty() {
            self.toast(
                ToastKind::Warning,
                "Список файлов пуст — добавьте файлы или отсканируйте документ.",
            );
            return;
        }
        let title = self.settings.title.trim().to_string();
        if title.is_empty() {
            self.toast(ToastKind::Warning, "Укажите имя файла для сохранения.");
            return;
        }
        let out_text = self.settings.output_dir.trim().to_string();
        if out_text.is_empty() {
            self.toast(ToastKind::Warning, "Укажите папку для сохранения.");
            return;
        }
        let request = self.build_export_request(self.format, title, PathBuf::from(out_text));
        let target = request.target_path();
        if target.exists() && !self.smoke_accept {
            self.modal = Some(ModalKind::ConfirmOverwrite(Box::new(request)));
        } else {
            self.start_export(request, ctx);
        }
    }

    fn start_export(&mut self, request: ExportRequest, ctx: &egui::Context) {
        let format = request.format;
        let target = request.target_path();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_thread = cancel.clone();
        let prepared = self.prepared.clone();
        let converted_dir = self.paths.converted_dir.clone();
        let tx = self.export_tx.clone();
        let tx_done = tx.clone();
        self.export_active = Some(ActiveExport {
            format,
            percent: 0,
            message: "Подготовка…".into(),
            cancel,
            target,
        });
        self.last_export = None;
        let _ = thread::Builder::new()
            .name("export".into())
            .spawn(move || {
                let mut emit = |percent: u8, message: String| {
                    let _ = tx.send(ExportMsg::Progress { percent, message });
                };
                let result = export::run_export(
                    &request,
                    &prepared,
                    &converted_dir,
                    &mut emit,
                    &cancel_thread,
                );
                let _ = tx_done.send(ExportMsg::Done(result));
            });
        ctx.request_repaint();
    }

    fn cancel_export(&mut self) {
        if let Some(active) = &mut self.export_active {
            active.cancel.store(true, Ordering::SeqCst);
            active.message = "Отмена…".into();
        }
    }

    fn poll_export(&mut self, ctx: &egui::Context) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.export_rx.try_recv() {
            changed = true;
            match msg {
                ExportMsg::Progress { percent, message } => {
                    if let Some(active) = &mut self.export_active {
                        active.percent = percent;
                        active.message = message;
                    }
                }
                ExportMsg::Done(result) => {
                    let was_active = self.export_active.take();
                    let format = was_active.as_ref().map(|a| a.format).unwrap_or(self.format);
                    match result {
                        Ok(outcome) => {
                            self.last_export = Some(outcome.clone());
                            self.toast(ToastKind::Success, outcome.summary.clone());
                            self.modal = Some(ModalKind::ExportDone(outcome));
                        }
                        Err(err) => {
                            if err.contains("отменено") {
                                self.toast(ToastKind::Info, "Сохранение отменено.");
                            } else if let Some(active) = &was_active {
                                if active.cancel.load(Ordering::SeqCst) {
                                    self.toast(ToastKind::Info, "Сохранение отменено.");
                                } else {
                                    self.modal = Some(ModalKind::ExportError(format!(
                                        "{}: {err}",
                                        format.label()
                                    )));
                                }
                            } else {
                                self.modal = Some(ModalKind::ExportError(err));
                            }
                        }
                    }
                }
            }
        }
        if changed {
            ctx.request_repaint();
        }
        self.export_active.is_some()
    }

    // -----------------------------------------------------------------------
    // Ввод
    // -----------------------------------------------------------------------

    fn handle_input(&mut self, ctx: &egui::Context) {
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if esc && self.modal.is_some() {
            self.modal = None;
        }
        // F1 — краткая справка «Как пользоваться» (повторное нажатие закрывает).
        let f1 = ctx.input(|i| i.key_pressed(egui::Key::F1));
        if f1 {
            match &self.modal {
                Some(ModalKind::Help) => self.modal = None,
                None => self.modal = Some(ModalKind::Help),
                _ => {}
            }
        }
        let open = ctx.input(|i| {
            i.modifiers.command && i.key_pressed(egui::Key::O) && !i.modifiers.shift
        });
        if open && self.modal.is_none() {
            self.pick_files(ctx);
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }
        let mut paths = Vec::new();
        for file in dropped {
            let file_path = file.path();
            if !file_path.as_os_str().is_empty() {
                paths.push(file_path.to_path_buf());
            } else if let Ok(bytes) = file.bytes() {
                let id = self.next_id;
                let name = sanitize_filename("dropped");
                let path = self.paths.temp_dir.join(format!("drop_{id}_{name}"));
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if fs::write(&path, &bytes).is_ok() {
                    paths.push(path);
                }
            }
        }
        if !paths.is_empty() {
            self.add_paths(paths, ctx);
        }
    }

    fn poll_all(&mut self, ctx: &egui::Context) -> bool {
        let mut busy = false;
        if self.poll_scanners() {
            busy = true;
        }
        if self.poll_scan(ctx) {
            busy = true;
        }
        if self.poll_thumbs(ctx) {
            busy = true;
        }
        if self.poll_preview(ctx) {
            busy = true;
        }
        if self.poll_export(ctx) {
            busy = true;
        }
        if self.poll_edits(ctx) {
            busy = true;
        }
        if self.poll_updates(ctx) {
            busy = true;
        }
        if self.poll_split(ctx) {
            busy = true;
        }
        busy
    }

    fn update_window_size(&mut self, ctx: &egui::Context) {
        let size = ctx.content_rect().size();
        if size.x < 640.0 || size.y < 480.0 {
            return;
        }
        let stored = self
            .settings
            .window_size
            .map(|[w, h]| Vec2::new(w, h))
            .unwrap_or(Vec2::new(1440.0, 900.0));
        if (stored.x - size.x).abs() > 2.0 || (stored.y - size.y).abs() > 2.0 {
            self.settings.window_size = Some([size.x.round(), size.y.round()]);
            self.mark_dirty();
        }
    }
}

// ---------------------------------------------------------------------------
// Свободные вспомогательные функции
// ---------------------------------------------------------------------------

fn badge_colors(p: &Palette, kind: ItemKind) -> (Color32, Color32) {
    match kind {
        ItemKind::Scan => (p.badge_scan_bg, p.badge_scan_fg),
        ItemKind::Image => (p.badge_img_bg, p.badge_img_fg),
        ItemKind::Pdf => (p.badge_pdf_bg, p.badge_pdf_fg),
        ItemKind::Word => (p.badge_word_bg, p.badge_word_fg),
    }
}

fn compute_drop_target(row_rects: &[(u64, Rect)], pointer_y: f32) -> usize {
    for (i, (_, rect)) in row_rects.iter().enumerate() {
        if pointer_y < rect.center().y {
            return i;
        }
    }
    row_rects.len()
}

fn insertion_line_y(row_rects: &[(u64, Rect)], target: usize) -> Option<f32> {
    if row_rects.is_empty() {
        return None;
    }
    if target < row_rects.len() {
        Some(row_rects[target].1.top() - 3.0)
    } else {
        Some(row_rects.last().unwrap().1.bottom() + 3.0)
    }
}

fn row_button(
    ui: &mut Ui,
    painter: &egui::Painter,
    rect: Rect,
    glyph: &str,
    enabled: bool,
    danger: bool,
    p: &Palette,
) -> bool {
    enabled && row_button_response(ui, painter, rect, glyph, enabled, danger, p).clicked()
}

fn row_button_response(
    ui: &mut Ui,
    painter: &egui::Painter,
    rect: Rect,
    glyph: &str,
    enabled: bool,
    danger: bool,
    p: &Palette,
) -> egui::Response {
    let id = Id::unique(("row_btn", rect.left().to_bits(), rect.top().to_bits(), glyph));
    let resp = ui.interact(
        rect,
        id,
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let hovered = enabled && resp.hovered();
    if hovered {
        painter.rect_filled(
            rect,
            CornerRadius::same(6),
            if danger { p.danger_soft } else { alpha(p.text, 18) },
        );
    }
    let color = if !enabled {
        alpha(p.text_faint, 80)
    } else if hovered && danger {
        p.danger
    } else if hovered {
        p.text
    } else {
        p.text_muted
    };
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        font(14.5),
        color,
    );
    if enabled && hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

fn modal_icon(ui: &mut Ui, glyph: &str, fg: Color32, bg: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(46.0, 46.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 23.0, bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        semibold(22.0),
        fg,
    );
}

fn modal_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border_strong))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(22))
        .shadow(egui::Shadow {
            offset: [0, 18],
            blur: 48,
            spread: 0,
            color: p.shadow,
        })
}

fn path_box(ui: &mut Ui, text: &str, p: &Palette) {
    Frame::new()
        .fill(p.input)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                Label::new(
                    RichText::new(text)
                        .font(mono(11.5))
                        .color(p.text_muted),
                )
                .wrap(),
            );
        });
}

// ---------------------------------------------------------------------------
// Отрисовка
// ---------------------------------------------------------------------------

impl ScanToPdfApp {
    fn draw_top_bar(&mut self, ui: &mut Ui) {
        let p = self.pal.clone();
        let mut toggle_theme = false;
        let mut open_update_modal = false;
        // Иконка показывает тему, на которую переключится кнопка: солнце — на светлую, луна — на тёмную.
        let (theme_icon, theme_hint) = match self.settings.theme {
            ThemeMode::Dark => ("☀", "Переключить на светлую тему"),
            ThemeMode::Light => ("☾", "Переключить на тёмную тему"),
        };
        // Индикатор обновления в верхней панели (рядом с кнопкой темы и чипом рендерера):
        // показывается, только если доступна новая версия.
        let update_chip: Option<String> = self.update_available.as_ref().map(|info| {
            if let Some((downloaded, total)) = self.update_download {
                let pct = if total > 0 {
                    ((downloaded as f32 / total as f32) * 100.0).round() as i32
                } else {
                    0
                };
                format!("↑ Загрузка обновления… {pct} %")
            } else {
                format!("↑ Доступно обновление {}", info.version)
            }
        });
        let renderer_text = self.renderer_info.clone();
        Panel::top("top_bar")
            .exact_size(60.0)
            .frame(
                Frame::new()
                    .fill(p.panel)
                    .inner_margin(Margin::symmetric(18, 0)),
            )
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let (logo_rect, _) =
                        ui.allocate_exact_size(Vec2::new(34.0, 34.0), Sense::hover());
                    let painter = ui.painter();
                    painter.rect_filled(logo_rect, CornerRadius::same(9), p.accent);
                    painter.text(
                        logo_rect.center(),
                        Align2::CENTER_CENTER,
                        "PDF",
                        semibold(10.5),
                        Color32::WHITE,
                    );
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.add_space(1.0);
                        ui.label(rich_bold("ScanToPdf", 17.0, p.text));
                        ui.label(rich(
                            "Сканирование и сборка документов",
                            11.0,
                            p.text_faint,
                        ));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_btn_sized(ui, theme_icon, BtnKind::Secondary, true, 32.0, 17.0, &p)
                            .on_hover_text(theme_hint)
                            .clicked()
                        {
                            toggle_theme = true;
                        }
                        ui.add_space(6.0);
                        if let Some(label) = &update_chip {
                            if btn(ui, label, BtnKind::Soft, true, None, 30.0, &p)
                                .on_hover_text("Открыть окно обновления")
                                .clicked()
                            {
                                open_update_modal = true;
                            }
                            ui.add_space(6.0);
                        }
                        let info_font = font(12.0);
                        let short = truncate_to_width(ui, &renderer_text, info_font.clone(), 300.0);
                        let text_w = ui
                            .painter()
                            .layout_no_wrap(short.clone(), info_font.clone(), Color32::WHITE)
                            .size()
                            .x;
                        let chip_w = text_w + 44.0;
                        let (chip_rect, _) =
                            ui.allocate_exact_size(Vec2::new(chip_w, 30.0), Sense::hover());
                        let painter = ui.painter();
                        painter.rect(
                            chip_rect,
                            CornerRadius::same(15),
                            p.panel_alt,
                            Stroke::new(1.0, p.border),
                            StrokeKind::Inside,
                        );
                        let dot_color =
                            if renderer_text.contains("WARP") || renderer_text.contains("Basic Render") {
                                p.warning
                            } else {
                                p.success
                            };
                        painter.circle_filled(
                            Pos2::new(chip_rect.left() + 15.0, chip_rect.center().y),
                            4.0,
                            dot_color,
                        );
                        painter.text(
                            Pos2::new(chip_rect.left() + 26.0, chip_rect.center().y),
                            Align2::LEFT_CENTER,
                            short,
                            info_font,
                            p.text_muted,
                        );
                    });
                });
            });
        if open_update_modal {
            if let Some(info) = self.update_available.clone() {
                self.modal = Some(ModalKind::UpdateAvailable(info));
                ui.ctx().request_repaint();
            }
        }
        if toggle_theme {
            let next = match self.settings.theme {
                ThemeMode::Dark => ThemeMode::Light,
                ThemeMode::Light => ThemeMode::Dark,
            };
            self.settings.theme = next;
            self.pal = palette(next);
            theme::apply_theme(ui.ctx(), next);
            self.mark_dirty();
            ui.ctx().request_repaint();
        }
    }

    fn status_text(&self) -> (&'static str, Color32) {
        let p = &self.pal;
        if let Some(active) = &self.scan_active {
            let text = if active.cancelling {
                "Отмена сканирования…"
            } else {
                "Сканирование…"
            };
            (text, p.accent)
        } else if self.export_active.is_some() {
            ("Сохранение…", p.accent)
        } else if self.edit_active.is_some() {
            ("Обработка изображения…", p.accent)
        } else if !self.split_pending.is_empty() {
            ("Разбор PDF на страницы…", p.accent)
        } else if self.update_download.is_some() {
            ("Загрузка обновления…", p.accent)
        } else if self.scanners_loading {
            ("Поиск сканеров…", p.warning)
        } else {
            ("Готово к работе", p.success)
        }
    }

    fn draw_status_bar(&mut self, ui: &mut Ui) {
        let p = self.pal.clone();
        let (status, dot_color) = self.status_text();
        let count = self.items.len();
        let total: u64 = self.items.iter().map(|i| i.size).sum();
        let right_text = if count == 0 {
            "Файлов пока нет".to_string()
        } else {
            format!("Файлов: {count}  ·  Общий размер: {}", format_bytes(total))
        };
        Panel::bottom("status_bar")
            .exact_size(30.0)
            .frame(
                Frame::new()
                    .fill(p.panel)
                    .inner_margin(Margin::symmetric(16, 0)),
            )
            .show_separator_line(false)
            .show(ui, |ui| {
                // Тонкая линия сверху.
                let line_rect = Rect::from_min_size(ui.max_rect().min, Vec2::new(ui.max_rect().width(), 1.0));
                ui.painter().rect_filled(line_rect, 0, p.border);
                ui.horizontal_centered(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 3.5, dot_color);
                    ui.label(rich(status, 12.0, p.text_muted));
                    if let Some(last) = &self.last_export {
                        if self.export_active.is_none() {
                            let name = file_name_lossy(&last.target);
                            ui.label(rich(format!("·  Последнее сохранение: {name}"), 12.0, p.text_faint));
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(rich(right_text, 12.0, p.text_faint));
                    });
                });
            });
    }

    fn draw_left_panel(&mut self, ui: &mut Ui) {
        let p = self.pal.clone();
        // Фиксированная ширина: у resizable-панели egui сохраняет ширину содержимого
        // первого кадра, из-за чего она «плавала» в зависимости от момента загрузки списка.
        Panel::left("left_panel")
            .exact_size(472.0)
            .frame(
                Frame::new()
                    .fill(p.panel)
                    .inner_margin(Margin::symmetric(14, 14)),
            )
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("left_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.draw_scanner_card(ui);
                        spacer(ui, 10.0);
                        self.draw_files_card(ui);
                        spacer(ui, 10.0);
                        self.draw_export_card(ui);
                        ui.add_space(10.0);
                    });
            });
    }

    fn draw_scanner_card(&mut self, ui: &mut Ui) {
        let p = self.pal.clone();
        let ctx = ui.ctx().clone();
        let scanner = self.selected_scanner().cloned();
        let scanners = self.scanners.clone();
        let loading = self.scanners_loading;
        let scanner_error = self.scanner_error.clone();
        let scanning = self.scan_active.is_some();
        let exporting = self.export_active.is_some();

        let mut refresh_clicked = false;
        let mut picked_scanner: Option<String> = None;
        let mut start_mode: Option<ScanMode> = None;
        let mut cancel_clicked = false;

        card_frame(&p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(rich_bold("Сканер", 15.0, p.text));
                if loading {
                    ui.add(egui::Spinner::new().size(13.0).color(p.text_muted));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_btn(ui, "↻", BtnKind::Ghost, !loading && !scanning, 28.0, &p)
                        .on_hover_text("Обновить список сканеров")
                        .clicked()
                    {
                        refresh_clicked = true;
                    }
                });
            });
            spacer(ui, 4.0);

            if let Some(err) = &scanner_error {
                info_box(ui, p.danger_soft, alpha(p.danger, 80), |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(rich("Не удалось получить список сканеров", 12.5, p.danger));
                    ui.label(rich(err, 11.5, p.text_muted));
                });
                spacer(ui, 6.0);
            }

            if scanners.is_empty() {
                if loading {
                    info_box(ui, p.panel_alt, p.border, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                            ui.label(rich("Поиск сканеров WIA…", 12.5, p.text_muted));
                        });
                    });
                } else {
                    info_box(ui, p.panel_alt, p.border, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(rich_bold("Сканеры не найдены", 13.0, p.text));
                        ui.add_space(2.0);
                        ui.label(rich(
                            "Подключите сканер и обновите список. Загружать файлы и собирать документы можно и без сканера.",
                            12.0,
                            p.text_muted,
                        ));
                    });
                }
            } else {
                let selected_idx = scanner
                    .as_ref()
                    .and_then(|s| scanners.iter().position(|x| x.id == s.id))
                    .unwrap_or(0);
                let options: Vec<(usize, String, bool)> = scanners
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (i, s.name.clone(), true))
                    .collect();
                let combo_w = ui.available_width();
                let sel_text = scanner
                    .as_ref()
                    .map(|s| truncate_to_width(ui, &s.name, font(13.0), combo_w - 48.0))
                    .unwrap_or_else(|| "Сканер не выбран".to_string());
                if let Some(idx) = combo_box(
                    ui,
                    "scanner_combo",
                    &sel_text,
                    combo_w,
                    &options,
                    Some(selected_idx),
                    &p,
                ) {
                    if let Some(s) = scanners.get(idx) {
                        picked_scanner = Some(s.id.clone());
                    }
                }
                if let Some(sc) = &scanner {
                    spacer(ui, 5.0);
                    ui.label(rich(sc.capabilities_label(), 11.5, p.text_muted));
                    if let Some(err) = &sc.error {
                        ui.label(rich(format!("Драйвер сообщает: {err}"), 11.5, p.warning));
                    }
                }
            }

            if let Some(sc) = &scanner {
                spacer(ui, 10.0);
                // Разрешение и цветность.
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        field_label(ui, "Разрешение", &p);
                        let dpi_options: Vec<(u32, String, bool)> = [150u32, 200, 300, 600]
                            .into_iter()
                            .map(|d| (d, format!("{d} DPI"), true))
                            .collect();
                        let current = self.settings.scan_dpi;
                        if let Some(dpi) = combo_box(
                            ui,
                            "dpi_combo",
                            &format!("{current} DPI"),
                            112.0,
                            &dpi_options,
                            Some(current),
                            &p,
                        ) {
                            self.settings.scan_dpi = dpi;
                            self.mark_dirty();
                        }
                    });
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        field_label(ui, "Цветность", &p);
                        let color_options = [
                            (ScanColor::Color, "Цветной"),
                            (ScanColor::Gray, "Ч/Б"),
                        ];
                        if let Some(color) = segmented(
                            ui,
                            "scan_color",
                            &color_options,
                            self.settings.scan_color,
                            false,
                            !scanning,
                            &p,
                        ) {
                            self.settings.scan_color = color;
                            self.mark_dirty();
                        }
                    });
                });

                spacer(ui, 8.0);
                let duplex_available = sc.supports_duplex();
                let mut duplex = self.settings.duplex && duplex_available;
                if checkbox(
                    ui,
                    &mut duplex,
                    "Двустороннее сканирование (ADF)",
                    duplex_available && !scanning,
                    &p,
                )
                .changed()
                {
                    self.settings.duplex = duplex;
                    self.mark_dirty();
                }
                if !duplex_available && sc.has_feeder() {
                    ui.label(rich(
                        "Драйвер не поддерживает двустороннее сканирование.",
                        11.0,
                        p.text_faint,
                    ));
                }

                spacer(ui, 6.0);
                field_label(ui, "Режим сканирования", &p);
                if let Some(mode) = segmented(
                    ui,
                    "scan_mode",
                    &[(ScanMode::Single, "Один лист"), (ScanMode::Batch, "Пакет (ADF)")],
                    self.scan_mode,
                    true,
                    !scanning,
                    &p,
                ) {
                    self.scan_mode = mode;
                }
                let mode_hint = match self.scan_mode {
                    ScanMode::Single => "Планшетный режим: один лист за одно сканирование.",
                    ScanMode::Batch => "Автоподатчик: все листы из лотка за одно сканирование.",
                };
                ui.label(rich(mode_hint, 11.0, p.text_faint));

                spacer(ui, 10.0);
                if let Some(active) = &self.scan_active {
                    let frac = active.percent.unwrap_or(0).clamp(0, 100) as f32 / 100.0;
                    progress_bar(ui, frac, 8.0, &p, p.accent);
                    spacer(ui, 6.0);
                    let status = if active.cancelling {
                        format!("Отмена… получено стр.: {}", active.pages)
                    } else {
                        format!("Сканирование… получено стр.: {}", active.pages)
                    };
                    ui.horizontal(|ui| {
                        ui.label(rich_bold(status, 12.5, p.text));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if btn(
                                ui,
                                if active.cancelling { "Отмена…" } else { "Отменить" },
                                BtnKind::Secondary,
                                !active.cancelling,
                                None,
                                30.0,
                                &p,
                            )
                            .clicked()
                            {
                                cancel_clicked = true;
                            }
                            if let Some(note) = &active.note {
                                ui.label(rich(note, 11.5, p.text_faint));
                            } else if let Some(pct) = active.percent {
                                ui.label(rich(format!("{pct}%"), 11.5, p.text_faint));
                            }
                        });
                    });
                } else {
                    let (label, available, hint) = match self.scan_mode {
                        ScanMode::Single => (
                            "Сканировать",
                            sc.has_flatbed(),
                            "У выбранного сканера нет планшета — выберите пакетный режим (ADF).",
                        ),
                        ScanMode::Batch => (
                            "Сканировать пакет",
                            sc.has_feeder(),
                            "У выбранного сканера нет автоподатчика — выберите режим «Один лист».",
                        ),
                    };
                    let can_scan = available && !loading && !scanning && !exporting;
                    let w = ui.available_width();
                    if btn(ui, label, BtnKind::Primary, can_scan, Some(w), 38.0, &p).clicked() {
                        start_mode = Some(self.scan_mode);
                    }
                    if !available {
                        ui.label(rich(hint, 11.0, p.warning));
                    }
                }
            }
        });

        if refresh_clicked {
            self.refresh_scanners(&ctx);
        }
        if let Some(id) = picked_scanner {
            self.settings.scanner_id = Some(id);
            self.mark_dirty();
            self.sync_scan_mode();
        }
        if let Some(mode) = start_mode {
            self.start_scan(mode, &ctx);
        }
        if cancel_clicked {
            self.cancel_scan();
        }
    }

    fn draw_files_card(&mut self, ui: &mut Ui) {
        let p = self.pal.clone();
        let ctx = ui.ctx().clone();
        let rows = self.build_rows();
        let selected_id = self.selected;
        let exporting = self.export_active.is_some();

        // Позиция курсора для перетаскивания строк.
        if self.drag.is_some() {
            if let Some(pos) = ui.ctx().pointer_interact_pos() {
                let target = compute_drop_target(&self.row_rects, pos.y);
                if let Some(drag) = self.drag.as_mut() {
                    drag.target = target;
                }
            }
        }

        let mut cmds: Vec<ListCmd> = Vec::new();
        let mut add_clicked = false;
        let mut clear_clicked = false;

        card_frame(&p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(rich_bold("Файлы", 15.0, p.text));
                let (bg, fg) = (p.accent_soft, if p.dark { p.badge_scan_fg } else { p.accent });
                badge(ui, &rows.len().to_string(), bg, fg);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if btn(
                        ui,
                        "Очистить",
                        BtnKind::DangerGhost,
                        !rows.is_empty() && !exporting,
                        None,
                        30.0,
                        &p,
                    )
                    .clicked()
                    {
                        clear_clicked = true;
                    }
                    if btn(
                        ui,
                        "+ Добавить",
                        BtnKind::Soft,
                        !exporting,
                        None,
                        30.0,
                        &p,
                    )
                    .on_hover_text("Добавить изображения, PDF или документы Word (Ctrl+O)")
                    .clicked()
                    {
                        add_clicked = true;
                    }
                });
            });
            spacer(ui, 8.0);

            if rows.is_empty() {
                let (rect, resp) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 98.0), Sense::click());
                let hovered = resp.hovered() && !exporting;
                let painter = ui.painter();
                painter.rect(
                    rect,
                    CornerRadius::same(10),
                    if hovered { p.card_hover } else { p.panel_alt },
                    Stroke::new(1.0, if hovered { alpha(p.accent, 170) } else { p.border_strong }),
                    StrokeKind::Inside,
                );
                let c = rect.center();
                painter.text(
                    Pos2::new(c.x, c.y - 15.0),
                    Align2::CENTER_CENTER,
                    "Перетащите файлы сюда",
                    semibold(13.5),
                    p.text,
                );
                painter.text(
                    Pos2::new(c.x, c.y + 5.0),
                    Align2::CENTER_CENTER,
                    "или нажмите, чтобы выбрать на диске",
                    font(11.5),
                    p.text_muted,
                );
                painter.text(
                    Pos2::new(c.x, c.y + 25.0),
                    Align2::CENTER_CENTER,
                    "JPG · PNG · TIFF · BMP · WEBP · PDF · DOCX · DOC · RTF · ODT",
                    font(10.0),
                    p.text_faint,
                );
                if !exporting && resp.clicked() {
                    add_clicked = true;
                }
                if !exporting && hovered {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
            } else {
                let full_w = ui.available_width();
                let row_h = 62.0;
                let can_edit = !exporting;
                let mut new_rects: Vec<(u64, Rect)> = Vec::with_capacity(rows.len());
                let drag_id = self.drag.as_ref().map(|d| d.id);
                for (i, row) in rows.iter().enumerate() {
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(full_w, row_h), Sense::click_and_drag());
                    new_rects.push((row.id, rect));

                    let selected = selected_id == Some(row.id);
                    let hovered = resp.hovered();
                    let bg = if selected {
                        p.accent_soft
                    } else if hovered {
                        p.card_hover
                    } else {
                        p.panel_alt
                    };
                    let border_color = if selected {
                        alpha(p.accent, 165)
                    } else {
                        p.border
                    };
                    let painter = ui.painter().clone();
                    painter.rect(
                        rect,
                        CornerRadius::same(10),
                        bg,
                        Stroke::new(1.0, border_color),
                        StrokeKind::Inside,
                    );
                    if drag_id == Some(row.id) {
                        painter.rect_stroke(
                            rect.shrink(0.5),
                            CornerRadius::same(10),
                            Stroke::new(1.5, p.accent),
                            StrokeKind::Inside,
                        );
                    }
                    // Ручка перетаскивания.
                    painter.text(
                        Pos2::new(rect.left() + 14.0, rect.center().y),
                        Align2::CENTER_CENTER,
                        "≡",
                        semibold(16.0),
                        alpha(p.text_faint, 220),
                    );
                    // Миниатюра.
                    let thumb_rect = Rect::from_min_size(
                        Pos2::new(rect.left() + 26.0, rect.top() + 6.0),
                        Vec2::new(40.0, 50.0),
                    );
                    painter.rect_filled(thumb_rect, CornerRadius::same(6), p.canvas);
                    painter.rect_stroke(
                        thumb_rect,
                        CornerRadius::same(6),
                        Stroke::new(1.0, p.border),
                        StrokeKind::Inside,
                    );
                    match &row.thumb {
                        ThumbVisual::Ready(tex_id, tw, th) => {
                            let tw = (*tw).max(1) as f32;
                            let th = (*th).max(1) as f32;
                            let scale = ((thumb_rect.width() - 4.0) / tw)
                                .min((thumb_rect.height() - 4.0) / th)
                                .max(0.01);
                            let size = Vec2::new(tw * scale, th * scale);
                            let img_rect = Rect::from_center_size(thumb_rect.center(), size);
                            painter.image(
                                *tex_id,
                                img_rect,
                                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        }
                        ThumbVisual::Error => {
                            painter.text(
                                thumb_rect.center(),
                                Align2::CENTER_CENTER,
                                "!",
                                semibold(17.0),
                                p.danger,
                            );
                        }
                        ThumbVisual::Loading => {
                            painter.text(
                                thumb_rect.center(),
                                Align2::CENTER_CENTER,
                                "…",
                                semibold(18.0),
                                p.text_faint,
                            );
                        }
                    }

                    // Кнопки справа.
                    let btn_y = rect.center().y - 12.0;
                    let del_rect = Rect::from_min_size(
                        Pos2::new(rect.right() - 8.0 - 24.0, btn_y),
                        Vec2::splat(24.0),
                    );
                    let down_rect = Rect::from_min_size(
                        Pos2::new(del_rect.left() - 2.0 - 24.0, btn_y),
                        Vec2::splat(24.0),
                    );
                    let up_rect = Rect::from_min_size(
                        Pos2::new(down_rect.left() - 2.0 - 24.0, btn_y),
                        Vec2::splat(24.0),
                    );
                    // Для PDF перед стрелками сортировки — кнопка «разобрать по файлам» (✂).
                    let split_rect = if row.kind == ItemKind::Pdf {
                        Some(Rect::from_min_size(
                            Pos2::new(up_rect.left() - 2.0 - 24.0, btn_y),
                            Vec2::splat(24.0),
                        ))
                    } else {
                        None
                    };
                    let hover_pos = ui.ctx().pointer_interact_pos();
                    let over_buttons = hover_pos
                        .map(|pos| {
                            up_rect.contains(pos)
                                || down_rect.contains(pos)
                                || del_rect.contains(pos)
                                || split_rect.is_some_and(|r| r.contains(pos))
                        })
                        .unwrap_or(false);

                    // Текст.
                    let text_x = thumb_rect.right() + 12.0;
                    let text_max_right =
                        split_rect.map_or(up_rect.left(), |r| r.left()) - 8.0;
                    let max_w = (text_max_right - text_x).max(10.0);
                    let name_font = semibold(13.0);
                    let name = truncate_to_width(ui, &row.name, name_font.clone(), max_w);
                    painter.text(
                        Pos2::new(text_x, rect.top() + 19.0),
                        Align2::LEFT_CENTER,
                        name,
                        name_font,
                        p.text,
                    );
                    let bw = paint_badge(
                        &painter,
                        Pos2::new(text_x, rect.top() + 32.0),
                        &row.badge,
                        row.badge_bg,
                        row.badge_fg,
                    );
                    let meta_font = font(11.5);
                    let meta_x = text_x + bw + 7.0;
                    let meta_max = (text_max_right - meta_x).max(0.0);
                    if meta_max > 16.0 {
                        let meta = truncate_to_width(ui, &row.meta, meta_font.clone(), meta_max);
                        painter.text(
                            Pos2::new(meta_x, rect.top() + 41.5),
                            Align2::LEFT_CENTER,
                            meta,
                            meta_font,
                            p.text_muted,
                        );
                    }

                    // Взаимодействие с кнопками.
                    let mut split_clicked = false;
                    if let Some(sr) = split_rect {
                        let can_split = can_edit && !row.splitting;
                        let glyph = if row.splitting { "…" } else { "✂" };
                        let resp = row_button_response(
                            ui, &painter, sr, glyph, can_split, false, &p,
                        );
                        let tip = if row.splitting {
                            "PDF разбирается на страницы…"
                        } else {
                            "Разобрать PDF по страницам в JPG и заменить им файл"
                        };
                        if can_split && resp.on_hover_text(tip).clicked() {
                            split_clicked = true;
                        }
                    }
                    let up_clicked = row_button(
                        ui,
                        &painter,
                        up_rect,
                        "↑",
                        can_edit && i > 0,
                        false,
                        &p,
                    );
                    let down_clicked = row_button(
                        ui,
                        &painter,
                        down_rect,
                        "↓",
                        can_edit && i + 1 < rows.len(),
                        false,
                        &p,
                    );
                    let del_clicked = row_button(
                        ui,
                        &painter,
                        del_rect,
                        "✕",
                        can_edit,
                        true,
                        &p,
                    );
                    if up_clicked {
                        cmds.push(ListCmd::Up(row.id));
                    }
                    if down_clicked {
                        cmds.push(ListCmd::Down(row.id));
                    }
                    if del_clicked {
                        cmds.push(ListCmd::Remove(row.id));
                    }
                    if split_clicked {
                        cmds.push(ListCmd::SplitPdf(row.id));
                    }

                    // Клик по строке — выбор; перетаскивание — смена порядка.
                    if resp.clicked() && !over_buttons {
                        cmds.push(ListCmd::Select(row.id));
                    }
                    if can_edit && resp.drag_started() && !over_buttons && self.drag.is_none() {
                        self.drag = Some(DragState {
                            id: row.id,
                            start_index: i,
                            target: i,
                        });
                    }
                    if resp.hovered() && !over_buttons && self.drag.is_none() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                }

                self.row_rects = new_rects;
                if let Some(drag) = &self.drag {
                    if let Some(y) = insertion_line_y(&self.row_rects, drag.target) {
                        let x0 = ui.max_rect().left();
                        let x1 = ui.max_rect().right();
                        let painter = ui.painter();
                        painter.line_segment(
                            [Pos2::new(x0, y), Pos2::new(x1, y)],
                            Stroke::new(2.5, p.accent),
                        );
                        painter.circle_filled(Pos2::new(x0, y), 3.5, p.accent);
                        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                    }
                }
                let pointer_down = ui.input(|i| i.pointer.primary_down());
                if !pointer_down {
                    if let Some(drag) = self.drag.take() {
                        cmds.push(ListCmd::Move {
                            id: drag.id,
                            target: drag.target,
                        });
                    }
                }
                spacer(ui, 4.0);
                ui.label(rich(
                    "Перетаскивайте строки для изменения порядка. Сканы нумеруются по порядку в списке.",
                    11.0,
                    p.text_faint,
                ));
            }
        });

        if clear_clicked {
            self.modal = Some(ModalKind::ConfirmClear);
        }
        if add_clicked {
            self.pick_files(&ctx);
        }
        for cmd in cmds {
            self.apply_list_cmd(cmd, &ctx);
        }
    }

    fn draw_export_card(&mut self, ui: &mut Ui) {
        let p = self.pal.clone();
        let ctx = ui.ctx().clone();
        let exporting = self.export_active.as_ref().map(|a| {
            (
                a.format,
                a.percent,
                a.message.clone(),
                a.cancel.load(Ordering::SeqCst),
            )
        });
        let items_empty = self.items.is_empty();
        let mut browse_clicked = false;
        let mut save_clicked = false;
        let mut cancel_clicked = false;

        card_frame(&p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            section_header(ui, "Сохранение", None, &p);
            spacer(ui, 8.0);

            field_label(ui, "Имя файла", &p);
            if text_field(ui, "title_field", &mut self.settings.title, "Документ", &p).changed() {
                self.settings_dirty = true;
                if self.settings_dirty_since.is_none() {
                    self.settings_dirty_since = Some(Instant::now());
                }
            }
            spacer(ui, 8.0);

            field_label(ui, "Папка сохранения", &p);
            ui.horizontal(|ui| {
                let btn_w = 86.0;
                let field_w = (ui.available_width() - btn_w - 8.0).max(120.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(field_w, 34.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(field_w);
                        if text_field(
                            ui,
                            "output_field",
                            &mut self.settings.output_dir,
                            "Путь к папке",
                            &p,
                        )
                        .changed()
                        {
                            self.settings_dirty = true;
                            if self.settings_dirty_since.is_none() {
                                self.settings_dirty_since = Some(Instant::now());
                            }
                        }
                    },
                );
                ui.add_space(2.0);
                if btn(
                    ui,
                    "Обзор…",
                    BtnKind::Secondary,
                    exporting.is_none(),
                    Some(btn_w),
                    34.0,
                    &p,
                )
                .clicked()
                {
                    browse_clicked = true;
                }
            });

            spacer(ui, 8.0);
            field_label(ui, "Сила сжатия", &p);
            let comp_options = [
                (CompressionLevel::Low, "Низкая"),
                (CompressionLevel::Medium, "Средняя"),
                (CompressionLevel::High, "Высокая"),
                (CompressionLevel::Maximum, "Максимум"),
            ];
            if let Some(level) = segmented(
                ui,
                "compression",
                &comp_options,
                self.settings.compression,
                true,
                exporting.is_none(),
                &p,
            ) {
                self.settings.compression = level;
                self.mark_dirty();
            }
            spacer(ui, 4.0);
            ui.label(rich(
                format!(
                    "{}: {}",
                    self.settings.compression.label(),
                    self.settings.compression.description()
                ),
                11.5,
                p.text_muted,
            ));

            spacer(ui, 8.0);
            field_label(ui, "Формат", &p);
            if let Some(fmt) = format_selector(ui, self.format, exporting.is_none(), &p) {
                self.format = fmt;
            }
            spacer(ui, 8.0);

            // Куда будет сохранено.
            if !items_empty {
                let out = PathBuf::from(self.settings.output_dir.trim());
                let title = if self.settings.title.trim().is_empty() {
                    crate::model::DEFAULT_TITLE.to_string()
                } else {
                    self.settings.title.trim().to_string()
                };
                let target = crate::formats::target_path(self.format, &out, &title);
                soft_frame(&p, p.panel_alt).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(rich("Будет сохранено", 10.5, p.text_faint));
                    ui.add_space(2.0);
                    ui.add(
                        Label::new(
                            RichText::new(target.to_string_lossy().into_owned())
                                .font(mono(11.0))
                                .color(p.text_muted),
                        )
                        .wrap(),
                    );
                });
                spacer(ui, 10.0);
            }

            if let Some((format, percent, message, cancelling)) = &exporting {
                progress_bar(ui, *percent as f32 / 100.0, 8.0, &p, p.accent);
                spacer(ui, 6.0);
                ui.horizontal(|ui| {
                    ui.label(rich_bold(format!("{} · {percent}%", format.label()), 12.5, p.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if btn(
                            ui,
                            if *cancelling { "Отмена…" } else { "Отменить" },
                            BtnKind::Secondary,
                            !*cancelling,
                            None,
                            30.0,
                            &p,
                        )
                        .clicked()
                        {
                            cancel_clicked = true;
                        }
                    });
                });
                ui.label(rich(message, 11.5, p.text_muted));
            } else {
                let label = match self.format {
                    ExportFormat::Folder => "Сохранить папку с файлами",
                    ExportFormat::Zip => "Сохранить ZIP-архив",
                    ExportFormat::Pdf => "Собрать и сохранить PDF",
                };
                let w = ui.available_width();
                let enable = !items_empty && exporting.is_none();
                if btn(ui, label, BtnKind::Primary, enable, Some(w), 42.0, &p).clicked() {
                    save_clicked = true;
                }
                if items_empty {
                    spacer(ui, 4.0);
                    ui.label(rich(
                        "Добавьте файлы или отсканируйте документ, чтобы сохранить результат.",
                        11.5,
                        p.text_faint,
                    ));
                }
            }
        });

        if browse_clicked {
            self.pick_output_dir(&ctx);
        }
        if cancel_clicked {
            self.cancel_export();
        }
        if save_clicked {
            self.request_export(&ctx);
        }
    }

    fn draw_preview_panel(&mut self, ui: &mut Ui) {
        let p = self.pal.clone();
        let ctx = ui.ctx().clone();
        let snap = self.preview_snapshot();
        let mut add_clicked = false;
        let mut retry_clicked = false;
        let mut edit_cmd: Option<ImageEditKind> = None;

        CentralPanel::default()
            .frame(Frame::new().fill(p.canvas).inner_margin(Margin::same(0)))
            .show(ui, |ui| {
                // Заголовок.
                Frame::new()
                    .fill(p.panel)
                    .inner_margin(Margin::symmetric(18, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if let Some(s) = &snap {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    let avail = (ui.available_width() - 130.0).max(120.0);
                                    let name = truncate_to_width(ui, &s.name, semibold(15.5), avail);
                                    ui.add(Label::new(rich_bold(name, 15.5, p.text)).truncate());
                                    ui.add_space(2.0);
                                    ui.add(Label::new(rich(&s.meta, 12.0, p.text_muted)).truncate());
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    badge(ui, &s.badge, s.badge_bg, s.badge_fg);
                                });
                            });
                        } else {
                            ui.label(rich_bold("Предпросмотр", 15.5, p.text));
                            ui.add_space(2.0);
                            ui.label(rich("Файл не выбран", 12.0, p.text_muted));
                        }
                    });

                // Панель инструментов.
                Frame::new()
                    .fill(p.panel)
                    .inner_margin(Margin::symmetric(18, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.draw_preview_toolbar(ui, &p, snap.as_ref(), &mut edit_cmd);
                    });
                let sep = Rect::from_min_size(
                    Pos2::new(ui.max_rect().left(), ui.cursor().top()),
                    Vec2::new(ui.max_rect().width(), 1.0),
                );
                ui.painter().rect_filled(sep, 0, p.border);

                let view_size = ui.available_size();
                self.draw_preview_content(
                    ui,
                    &p,
                    view_size,
                    snap.as_ref(),
                    &mut add_clicked,
                    &mut retry_clicked,
                );
            });

        if let Some(kind) = edit_cmd {
            self.request_image_edit(kind, &ctx);
        }
        if retry_clicked {
            self.preview_key = None;
            self.preview.error = None;
            self.preview.texture = None;
        }
        if add_clicked {
            self.pick_files(&ctx);
        }
    }

    fn draw_preview_toolbar(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        snap: Option<&PreviewSnapshot>,
        edit_cmd: &mut Option<ImageEditKind>,
    ) {
        let has_item = snap.is_some();
        let pages = snap.and_then(|s| s.pages);
        let page = self.preview_page;
        let page_count = pages.unwrap_or(0);
        let has_selected = has_item && !self.items.is_empty();
        let image_like = snap.is_some_and(|s| s.kind.is_image_like());
        let can_edit_image =
            has_selected && image_like && self.edit_active.is_none() && self.export_active.is_none();

        // horizontal_wrapped: на узком окне команды переносятся на вторую строку, а не обрезаются.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.spacing_mut().item_spacing.y = 5.0;
            if icon_btn(ui, "‹", BtnKind::Secondary, has_item && page > 0, 30.0, p)
                .on_hover_text("Предыдущая страница")
                .clicked()
            {
                self.preview_page = page.saturating_sub(1);
                self.preview_key = None;
            }
            let page_text = match (has_item, pages) {
                (true, Some(n)) => format!("Стр. {} из {}", page + 1, n),
                (true, None) => format!("Стр. {}", page + 1),
                _ => "Стр. —".to_string(),
            };
            ui.allocate_ui_with_layout(
                Vec2::new(92.0, 30.0),
                Layout::centered_and_justified(egui::Direction::LeftToRight),
                |ui| {
                    ui.add(Label::new(rich_bold(page_text, 12.5, p.text)).truncate());
                },
            );
            if icon_btn(
                ui,
                "›",
                BtnKind::Secondary,
                has_item && page + 1 < page_count,
                30.0,
                p,
            )
            .on_hover_text("Следующая страница")
            .clicked()
            {
                self.preview_page = page + 1;
                self.preview_key = None;
            }

            ui.add_space(4.0);
            let (sep_rect, _) = ui.allocate_exact_size(Vec2::new(1.0, 22.0), Sense::hover());
            ui.painter().rect_filled(sep_rect, 0, p.border);
            ui.add_space(4.0);

            let can_zoom_out = has_selected
                && (self.zoom_mode == ZoomMode::Fit || self.zoom > ZOOM_MIN + 0.0001);
            if icon_btn(ui, "−", BtnKind::Secondary, can_zoom_out, 30.0, p)
                .on_hover_text("Уменьшить")
                .clicked()
            {
                self.zoom_out();
            }
            let zoom_text = match self.zoom_mode {
                ZoomMode::Fit => "По окну".to_string(),
                ZoomMode::Custom => format!("{}%", (self.zoom * 100.0).round() as i32),
            };
            ui.allocate_ui_with_layout(
                Vec2::new(60.0, 30.0),
                Layout::centered_and_justified(egui::Direction::LeftToRight),
                |ui| {
                    ui.add(Label::new(rich_bold(zoom_text, 12.0, p.text)).truncate());
                },
            );
            let can_zoom_in = has_selected
                && (self.zoom_mode == ZoomMode::Fit || self.zoom < ZOOM_MAX - 0.001);
            if icon_btn(ui, "+", BtnKind::Secondary, can_zoom_in, 30.0, p)
                .on_hover_text("Увеличить")
                .clicked()
            {
                self.zoom_in();
            }
            let fit_selected = self.zoom_mode == ZoomMode::Fit;
            if btn(
                ui,
                "По окну",
                if fit_selected { BtnKind::Soft } else { BtnKind::Ghost },
                has_selected,
                None,
                30.0,
                p,
            )
            .on_hover_text("Вписать страницу в окно")
            .clicked()
            {
                self.set_fit();
            }
            let actual_selected = self.zoom_mode == ZoomMode::Custom && (self.zoom - 1.0).abs() < 0.001;
            if btn(
                ui,
                "1:1",
                if actual_selected { BtnKind::Soft } else { BtnKind::Ghost },
                has_selected,
                None,
                30.0,
                p,
            )
            .on_hover_text("Показать в натуральную величину (100%)")
            .clicked()
            {
                self.set_actual();
            }

            // Команды обработки изображения: доступны для сканов и картинок.
            ui.add_space(4.0);
            let (sep_rect, _) = ui.allocate_exact_size(Vec2::new(1.0, 22.0), Sense::hover());
            ui.painter().rect_filled(sep_rect, 0, p.border);
            ui.add_space(4.0);
            if btn(ui, "Выровнять", BtnKind::Secondary, can_edit_image, None, 30.0, p)
                .on_hover_text(
                    "Автоматически выровнять наклон документа по вертикали (размер листа и поля сохраняются)",
                )
                .clicked()
            {
                *edit_cmd = Some(ImageEditKind::Deskew);
            }
            if btn(ui, "Сдвиг влево", BtnKind::Secondary, can_edit_image, None, 30.0, p)
                .on_hover_text(
                    "Сдвинуть изображение влево (до 2 % ширины) только за счёт пустого белого поля слева",
                )
                .clicked()
            {
                *edit_cmd = Some(ImageEditKind::ShiftLeft);
            }
            if btn(ui, "Сдвиг вправо", BtnKind::Secondary, can_edit_image, None, 30.0, p)
                .on_hover_text(
                    "Сдвинуть изображение вправо (до 2 % ширины) только за счёт пустого белого поля справа",
                )
                .clicked()
            {
                *edit_cmd = Some(ImageEditKind::ShiftRight);
            }
            ui.add_space(4.0);
            let (sep2_rect, _) = ui.allocate_exact_size(Vec2::new(1.0, 22.0), Sense::hover());
            ui.painter().rect_filled(sep2_rect, 0, p.border);
            ui.add_space(4.0);
            if btn(ui, "Убрать фон", BtnKind::Secondary, can_edit_image, None, 30.0, p)
                .on_hover_text("Автоматически убрать серый фон бумаги, сделав его белым")
                .clicked()
            {
                *edit_cmd = Some(ImageEditKind::Whiten);
            }
        });
    }

    fn draw_preview_content(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        view_size: Vec2,
        snap: Option<&PreviewSnapshot>,
        add_clicked: &mut bool,
        retry_clicked: &mut bool,
    ) {
        let Some(s) = snap else {
            self.draw_empty_preview(ui, p, view_size, add_clicked);
            return;
        };
        let _ = s;
        if self.preview.error.is_none() && self.preview.texture.is_none() {
            // Загрузка.
            ScrollArea::both()
                .id_salt("preview_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let (rect, _) = ui.allocate_exact_size(view_size, Sense::hover());
                    let c = rect.center();
                    let spinner_rect = Rect::from_center_size(c - Vec2::new(0.0, 16.0), Vec2::splat(30.0));
                    ui.put(spinner_rect, egui::Spinner::new().size(26.0).color(p.accent));
                    ui.painter().text(
                        Pos2::new(c.x, c.y + 22.0),
                        Align2::CENTER_CENTER,
                        "Загрузка предпросмотра…",
                        font(12.5),
                        p.text_muted,
                    );
                    if let Some(item) = self.selected_item() {
                        if item.kind == ItemKind::Word {
                            ui.painter().text(
                                Pos2::new(c.x, c.y + 42.0),
                                Align2::CENTER_CENTER,
                                "Документ Word преобразуется в PDF, это может занять несколько секунд",
                                font(11.0),
                                p.text_faint,
                            );
                        }
                    }
                });
            return;
        }
        if let Some(err) = self.preview.error.clone() {
            ScrollArea::both()
                .id_salt("preview_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let (rect, _) = ui.allocate_exact_size(view_size, Sense::hover());
                    let painter = ui.painter();
                    let card_w = 420.0_f32.min(rect.width() - 32.0).max(200.0);
                    let card_h = 150.0;
                    let card = Rect::from_center_size(rect.center(), Vec2::new(card_w, card_h));
                    painter.rect(
                        card,
                        CornerRadius::same(12),
                        p.panel,
                        Stroke::new(1.0, p.border_strong),
                        StrokeKind::Inside,
                    );
                    painter.text(
                        Pos2::new(card.center().x, card.top() + 32.0),
                        Align2::CENTER_CENTER,
                        "Не удалось построить предпросмотр",
                        semibold(14.5),
                        p.text,
                    );
                    painter.text(
                        Pos2::new(card.center().x, card.top() + 62.0),
                        Align2::CENTER_CENTER,
                        truncate_to_width(ui, &err, font(11.5), card_w - 40.0),
                        font(11.5),
                        p.text_muted,
                    );
                    let btn_rect = Rect::from_center_size(
                        Pos2::new(card.center().x, card.bottom() - 34.0),
                        Vec2::new(120.0, 32.0),
                    );
                    let resp = ui.interact(btn_rect, Id::unique("preview_retry"), Sense::click());
                    let hovered = resp.hovered();
                    painter.rect_filled(
                        btn_rect,
                        CornerRadius::same(8),
                        if hovered { p.accent_hover } else { p.accent },
                    );
                    painter.text(
                        btn_rect.center(),
                        Align2::CENTER_CENTER,
                        "Повторить",
                        semibold(13.0),
                        p.on_accent,
                    );
                    if hovered {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        *retry_clicked = true;
                    }
                });
            return;
        }
        let Some(tex) = self.preview.texture.as_ref() else {
            return;
        };
        let (bw, bh) = self.preview.size;
        if bw == 0 || bh == 0 {
            return;
        }
        let ppp = ui.ctx().pixels_per_point().max(0.1);
        let pad = 56.0;
        // Масштаб «по окну» храним в физических пикселях экрана на пиксель текстуры,
        // чтобы «+»/«−» и переход к 1:1 были согласованы при любом масштабе DPI.
        let fit_scale_px = (((view_size.x - pad).max(80.0)) / bw as f32)
            .min(((view_size.y - pad).max(80.0)) / bh as f32)
            .clamp(0.02, 2.5)
            * ppp;
        // Ctrl + колесо мыши над областью просмотра плавно меняет масштаб изображения/документа.
        if ui.rect_contains_pointer(ui.max_rect()) {
            let zoom_delta = ui.input(|i| i.zoom_delta());
            if (zoom_delta - 1.0).abs() > 1e-4 {
                let base = match self.zoom_mode {
                    ZoomMode::Fit => fit_scale_px.max(0.05),
                    ZoomMode::Custom => self.zoom,
                };
                self.zoom = (base * zoom_delta).clamp(ZOOM_MIN, ZOOM_MAX);
                self.zoom_mode = ZoomMode::Custom;
                ui.ctx().request_repaint();
            }
        }
        let (disp_w, disp_h) = match self.zoom_mode {
            ZoomMode::Fit => (
                bw as f32 * fit_scale_px / ppp,
                bh as f32 * fit_scale_px / ppp,
            ),
            ZoomMode::Custom => (
                bw as f32 / ppp * self.zoom,
                bh as f32 / ppp * self.zoom,
            ),
        };
        let content_w = view_size.x.max(disp_w + 64.0);
        let content_h = view_size.y.max(disp_h + 64.0);
        let tex_id = tex.id();
        ScrollArea::both()
            .id_salt("preview_scroll")
            .auto_shrink([false, false])
            // Зажать левую кнопку мыши и тянуть — документ перемещается (панорамирование).
            .scroll_source(egui::scroll_area::ScrollSource {
                drag: egui::scroll_area::DragScroll::Always,
                ..Default::default()
            })
            .on_hover_cursor(CursorIcon::Grab)
            .on_drag_cursor(CursorIcon::Grabbing)
            .show(ui, |ui| {
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(content_w, content_h), Sense::hover());
                let img_rect = Rect::from_center_size(rect.center(), Vec2::new(disp_w, disp_h));
                let painter = ui.painter();
                painter.rect_filled(
                    img_rect.translate(Vec2::new(0.0, 6.0)).expand(4.0),
                    CornerRadius::same(4),
                    if p.dark {
                        Color32::from_rgba_premultiplied(0, 0, 0, 130)
                    } else {
                        Color32::from_rgba_premultiplied(30, 45, 70, 28)
                    },
                );
                painter.image(
                    tex_id,
                    img_rect,
                    Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
                painter.rect_stroke(
                    img_rect.expand(0.5),
                    CornerRadius::same(1),
                    Stroke::new(1.0, alpha(p.border_strong, 140)),
                    StrokeKind::Outside,
                );
            });
        if self.zoom_mode == ZoomMode::Fit {
            self.last_fit_scale = fit_scale_px;
        }
    }

    fn draw_empty_preview(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        view_size: Vec2,
        add_clicked: &mut bool,
    ) {
        ScrollArea::both()
            .id_salt("preview_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let (rect, _) = ui.allocate_exact_size(view_size, Sense::hover());
                let c = rect.center();
                let painter = ui.painter();
                paint_empty_page(painter, Pos2::new(c.x, c.y - 94.0), p);
                if self.items.is_empty() {
                    painter.text(
                        Pos2::new(c.x, c.y - 14.0),
                        Align2::CENTER_CENTER,
                        "Здесь появится предпросмотр документа",
                        semibold(17.0),
                        p.text,
                    );
                    painter.text(
                        Pos2::new(c.x, c.y + 12.0),
                        Align2::CENTER_CENTER,
                        "Отсканируйте документ или добавьте изображения, PDF и файлы Word",
                        font(12.5),
                        p.text_muted,
                    );
                    painter.text(
                        Pos2::new(c.x, c.y + 34.0),
                        Align2::CENTER_CENTER,
                        "Файлы можно просто перетащить в окно приложения",
                        font(11.5),
                        p.text_faint,
                    );
                    let btn_rect = Rect::from_center_size(Pos2::new(c.x, c.y + 78.0), Vec2::new(176.0, 38.0));
                    let resp = ui.interact(btn_rect, Id::unique("empty_add_files"), Sense::click());
                    let hovered = resp.hovered();
                    painter.rect_filled(
                        btn_rect,
                        CornerRadius::same(8),
                        if hovered { p.accent_hover } else { p.accent },
                    );
                    painter.text(
                        btn_rect.center(),
                        Align2::CENTER_CENTER,
                        "+  Добавить файлы",
                        semibold(13.5),
                        p.on_accent,
                    );
                    if hovered {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        *add_clicked = true;
                    }
                } else {
                    painter.text(
                        Pos2::new(c.x, c.y - 18.0),
                        Align2::CENTER_CENTER,
                        "Выберите файл в списке слева",
                        semibold(16.0),
                        p.text,
                    );
                    painter.text(
                        Pos2::new(c.x, c.y + 8.0),
                        Align2::CENTER_CENTER,
                        "или отсканируйте новую страницу",
                        font(12.5),
                        p.text_muted,
                    );
                }
            });
    }

    fn draw_dnd_overlay(&self, ctx: &egui::Context) {
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if !hovering {
            return;
        }
        let p = &self.pal;
        egui::Area::new(Id::unique("dnd_overlay"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .interactable(false)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(alpha(p.overlay, 225))
                    .stroke(Stroke::new(1.5, p.accent))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::symmetric(34, 24))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(rich_bold(
                                "Отпустите файлы, чтобы добавить их в документ",
                                17.0,
                                Color32::WHITE,
                            ));
                            ui.add_space(4.0);
                            ui.label(rich(
                                "Изображения, PDF и документы Word · можно несколько файлов сразу",
                                12.0,
                                p.badge_scan_fg,
                            ));
                        });
                    });
            });
    }

    fn draw_toasts(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        let p = self.pal.clone();
        egui::Area::new(Id::unique("toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-18.0, -42.0))
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_max_width(430.0);
                ui.vertical(|ui| {
                    for toast in &self.toasts {
                        let (dot, fill, stroke) = match toast.kind {
                            ToastKind::Info => (p.accent, p.card, p.border_strong),
                            ToastKind::Success => (p.success, p.success_soft, alpha(p.success, 90)),
                            ToastKind::Warning => (p.warning, p.warning_soft, alpha(p.warning, 90)),
                            ToastKind::Error => (p.danger, p.danger_soft, alpha(p.danger, 110)),
                        };
                        Frame::new()
                            .fill(fill)
                            .stroke(Stroke::new(1.0, stroke))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(12, 9))
                            .shadow(egui::Shadow {
                                offset: [0, 4],
                                blur: 16,
                                spread: 0,
                                color: p.shadow,
                            })
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let (r, _) =
                                        ui.allocate_exact_size(Vec2::new(8.0, 8.0), Sense::hover());
                                    ui.painter().circle_filled(r.center(), 3.5, dot);
                                    ui.add(
                                        Label::new(rich(&toast.text, 12.5, p.text))
                                            .wrap()
                                            .halign(Align::Min),
                                    );
                                });
                            });
                    }
                });
            });
    }

    fn draw_modal(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        let p = self.pal.clone();
        let mut close = false;
        let mut start_request: Option<ExportRequest> = None;
        let mut reveal: Option<(PathBuf, bool)> = None;
        let mut clear_requested = false;
        let mut start_update: Option<UpdateInfo> = None;
        let mut dismiss_update: Option<String> = None;
        let mut check_update = false;

        egui::Modal::new(Id::unique("app_modal"))
            .frame(modal_frame(&p))
            .show(ctx, |ui| {
                ui.set_width(440.0);
                match &modal {
                    ModalKind::ConfirmOverwrite(request) => {
                        modal_icon(ui, "?", p.warning, p.warning_soft);
                        spacer(ui, 10.0);
                        ui.label(rich_bold("Файл уже существует", 18.0, p.text));
                        spacer(ui, 6.0);
                        let target = request.target_path();
                        let name = file_name_lossy(&target);
                        ui.label(rich(
                            format!("«{name}» уже есть в выбранной папке."),
                            13.0,
                            p.text,
                        ));
                        spacer(ui, 4.0);
                        let note = if request.format == ExportFormat::Folder {
                            "Папка будет полностью заменена новым содержимым."
                        } else {
                            "Существующий файл будет перезаписан новым результатом."
                        };
                        ui.label(rich(note, 12.0, p.text_muted));
                        spacer(ui, 10.0);
                        path_box(ui, &target.to_string_lossy(), &p);
                        spacer(ui, 16.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if btn(ui, "Заменить", BtnKind::Primary, true, Some(126.0), 36.0, &p)
                                .clicked()
                            {
                                start_request = Some((**request).clone());
                                close = true;
                            }
                            if btn(ui, "Отмена", BtnKind::Secondary, true, Some(104.0), 36.0, &p)
                                .clicked()
                            {
                                close = true;
                            }
                        });
                    }
                    ModalKind::ConfirmClear => {
                        modal_icon(ui, "!", p.warning, p.warning_soft);
                        spacer(ui, 10.0);
                        ui.label(rich_bold("Очистить список файлов?", 18.0, p.text));
                        spacer(ui, 6.0);
                        ui.label(rich(
                            "Все добавленные и отсканированные страницы будут убраны из списка. Исходные файлы на диске останутся нетронутыми.",
                            12.5,
                            p.text_muted,
                        ));
                        spacer(ui, 16.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if btn(ui, "Очистить", BtnKind::Danger, true, Some(116.0), 36.0, &p)
                                .clicked()
                            {
                                clear_requested = true;
                                close = true;
                            }
                            if btn(ui, "Отмена", BtnKind::Secondary, true, Some(104.0), 36.0, &p)
                                .clicked()
                            {
                                close = true;
                            }
                        });
                    }
                    ModalKind::ExportDone(outcome) => {
                        modal_icon(ui, "✓", p.success, p.success_soft);
                        spacer(ui, 10.0);
                        ui.label(rich_bold("Сохранение завершено", 18.0, p.text));
                        spacer(ui, 6.0);
                        ui.label(rich(&outcome.summary, 13.0, p.text_muted));
                        spacer(ui, 10.0);
                        path_box(ui, &outcome.target.to_string_lossy(), &p);
                        spacer(ui, 16.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if btn(ui, "Открыть папку", BtnKind::Primary, true, Some(146.0), 36.0, &p)
                                .clicked()
                            {
                                reveal = Some((outcome.target.clone(), outcome.format == ExportFormat::Folder));
                                close = true;
                            }
                            if btn(ui, "Закрыть", BtnKind::Secondary, true, Some(100.0), 36.0, &p)
                                .clicked()
                            {
                                close = true;
                            }
                        });
                    }
                    ModalKind::ExportError(err) => {
                        modal_icon(ui, "!", p.danger, p.danger_soft);
                        spacer(ui, 10.0);
                        ui.label(rich_bold("Не удалось сохранить", 18.0, p.text));
                        spacer(ui, 6.0);
                        ui.add(Label::new(rich(err, 12.5, p.text_muted)).wrap());
                        spacer(ui, 16.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if btn(ui, "Понятно", BtnKind::Primary, true, Some(110.0), 36.0, &p)
                                .clicked()
                            {
                                close = true;
                            }
                        });
                    }
                    ModalKind::ScanError(err) => {
                        modal_icon(ui, "!", p.danger, p.danger_soft);
                        spacer(ui, 10.0);
                        ui.label(rich_bold("Ошибка сканирования", 18.0, p.text));
                        spacer(ui, 6.0);
                        ui.add(Label::new(rich(err, 12.5, p.text_muted)).wrap());
                        spacer(ui, 8.0);
                        ui.label(rich(
                            "Проверьте подключение сканера, наличие бумаги и выбранный источник (планшет или автоподатчик).",
                            11.5,
                            p.text_faint,
                        ));
                        spacer(ui, 14.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if btn(ui, "Понятно", BtnKind::Primary, true, Some(110.0), 36.0, &p)
                                .clicked()
                            {
                                close = true;
                            }
                        });
                    }
                    ModalKind::UpdateAvailable(info) => {
                        modal_icon(ui, "↑", p.accent, p.accent_soft);
                        spacer(ui, 10.0);
                        ui.label(rich_bold(
                            format!("Доступно обновление {}", info.version),
                            18.0,
                            p.text,
                        ));
                        spacer(ui, 6.0);
                        ui.label(rich(
                            format!(
                                "Установлена версия {}. Размер загрузки: {}.",
                                updater::CURRENT_VERSION,
                                info.human_size()
                            ),
                            12.5,
                            p.text_muted,
                        ));
                        if !info.notes.is_empty() {
                            spacer(ui, 8.0);
                            ScrollArea::vertical()
                                .id_salt("update_notes")
                                .max_height(150.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.add(Label::new(rich(&info.notes, 12.0, p.text_muted)).wrap());
                                });
                        }
                        if let Some((downloaded, total)) = self.update_download {
                            spacer(ui, 10.0);
                            let frac = if total > 0 {
                                (downloaded as f32 / total as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            progress_bar(ui, frac, 8.0, &p, p.accent);
                            spacer(ui, 4.0);
                            ui.label(rich(
                                format!(
                                    "Загрузка: {} % ({} из {})",
                                    (frac * 100.0).round() as i32,
                                    format_bytes(downloaded),
                                    format_bytes(total)
                                ),
                                11.5,
                                p.text_muted,
                            ));
                        }
                        if let Some(err) = &self.update_error {
                            spacer(ui, 8.0);
                            ui.add(Label::new(rich(format!("Ошибка: {err}"), 11.5, p.danger)).wrap());
                        }
                        spacer(ui, 14.0);
                        let downloading = self.update_download.is_some();
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if downloading {
                                let _ =
                                    btn(ui, "Загрузка…", BtnKind::Primary, false, Some(150.0), 36.0, &p);
                            } else if btn(ui, "Обновить", BtnKind::Primary, true, Some(150.0), 36.0, &p)
                                .clicked()
                            {
                                start_update = Some(info.clone());
                            }
                            if btn(ui, "Позже", BtnKind::Secondary, !downloading, Some(104.0), 36.0, &p)
                                .clicked()
                            {
                                dismiss_update = Some(info.version.clone());
                                close = true;
                            }
                        });
                    }
                    ModalKind::Help => {
                        ui.set_width(560.0);
                        modal_icon(ui, "?", p.accent, p.accent_soft);
                        spacer(ui, 10.0);
                        ui.label(rich_bold("Как пользоваться ScanToPdf", 18.0, p.text));
                        spacer(ui, 8.0);
                        ScrollArea::vertical()
                            .id_salt("help_scroll")
                            .max_height(430.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                let sections: [(&str, &str); 8] = [
                                    (
                                        "1. Сканирование",
                                        "Выберите сканер в карточке «Сканер», при необходимости задайте разрешение, цветность и режим (один лист или пакет ADF) и нажмите «Сканировать». Полученные страницы появятся в списке файлов.",
                                    ),
                                    (
                                        "2. Добавление файлов",
                                        "Нажмите «+ Добавить», перетащите файлы в окно или нажмите Ctrl+O. Поддерживаются изображения (JPG, PNG, TIFF, BMP, GIF, WEBP), PDF и документы Word (DOCX, DOC, RTF, ODT).",
                                    ),
                                    (
                                        "3. Порядок и состав списка",
                                        "Перетаскивайте строки за маркер слева или используйте кнопки ↑ и ↓, чтобы изменить порядок; ✕ удаляет файл, «Очистить» — весь список. Сканы нумеруются по порядку: Документ_1.jpg, Документ_2.jpg, …",
                                    ),
                                    (
                                        "4. Просмотр",
                                        "Кнопки ‹ и › листают страницы. «−» и «+», а также Ctrl + колесо мыши меняют масштаб, «По окну» вписывает страницу в окно, «1:1» показывает 100 %. Увеличенный документ можно перемещать, зажав левую кнопку мыши и потянув в нужную сторону.",
                                    ),
                                    (
                                        "5. Обработка сканов и картинок",
                                        "«Выровнять» — автоматически убрать наклон документа; «Сдвиг влево» / «Сдвиг вправо» — выровнять границы страницы только за счёт пустых белых полей; «Убрать фон» — осветлить серый фон бумаги и повысить контраст, сохранив текст, таблицы, подписи и печати.",
                                    ),
                                    (
                                        "6. Сохранение",
                                        "В карточке «Сохранение» укажите имя, папку, формат (папка с файлами, ZIP-архив или один PDF) и силу сжатия, затем нажмите кнопку сохранения. В папку сохраняются все файлы: изображения и сканы — в JPEG, PDF и документы Word — как есть. Если такое имя уже есть, приложение предложит заменить. В итоговом окне можно открыть папку с результатом.",
                                    ),
                                    (
                                        "7. Обновления",
                                        "Приложение само проверяет новые версии на GitHub при запуске и раз в 6 часов; при наличии обновления вверху окна появляется кнопка «Доступно обновление».",
                                    ),
                                    (
                                        "8. Горячие клавиши",
                                        "Ctrl+O — добавить файлы; Ctrl + колесо мыши — масштаб просмотра; F1 — эта справка; Esc — закрыть окно или диалог.",
                                    ),
                                ];
                                for (title, text) in sections {
                                    ui.label(rich_bold(title, 13.0, p.text));
                                    ui.add(Label::new(rich(text, 12.0, p.text_muted)).wrap());
                                    spacer(ui, 8.0);
                                }
                            });
                        spacer(ui, 12.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if btn(ui, "Понятно", BtnKind::Primary, true, Some(110.0), 36.0, &p)
                                .clicked()
                            {
                                close = true;
                            }
                            let can_check =
                                !self.update_checking && self.update_download.is_none();
                            let label = if self.update_checking {
                                "Проверка…"
                            } else {
                                "Проверить обновления"
                            };
                            if btn(ui, label, BtnKind::Secondary, can_check, Some(200.0), 36.0, &p)
                                .on_hover_text("Проверить наличие новой версии на GitHub")
                                .clicked()
                            {
                                check_update = true;
                            }
                            ui.label(rich(
                                format!("Версия {}", updater::CURRENT_VERSION),
                                11.5,
                                p.text_faint,
                            ));
                        });
                    }
                }
            });

        self.modal = if close { None } else { Some(modal) };
        if let Some(version) = dismiss_update {
            self.update_dismissed = Some(version);
        }
        if let Some(info) = start_update {
            self.start_update_download(info, ctx);
        }
        if check_update {
            self.request_update_check(true, ctx);
        }
        if clear_requested {
            self.clear_all();
            self.toast(ToastKind::Info, "Список файлов очищен.");
        }
        if let Some((path, is_dir)) = reveal {
            reveal_in_explorer(&path, is_dir);
        }
        if let Some(request) = start_request {
            self.start_export(request, ctx);
        }
    }

    fn after_frame(&mut self, ctx: &egui::Context, busy_workers: bool) {
        let now = Instant::now();
        // Периодическая автоматическая проверка обновлений (раз в 6 часов),
        // если окно не занято другим модальным диалогом.
        if self.update_available.is_none()
            && !self.update_checking
            && self.update_download.is_none()
            && self.modal.is_none()
            && now >= self.update_next_check
        {
            self.update_next_check = now + Duration::from_secs(6 * 60 * 60);
            self.request_update_check(false, ctx);
        }
        if let Some((format, at)) = self.smoke_export {
            if now >= at
                && !self.items.is_empty()
                && self.modal.is_none()
                && self.export_active.is_none()
                && self.last_export.is_none()
            {
                self.smoke_export = None;
                self.format = format;
                log::info!("смоук-режим: автоматический запуск сохранения ({format:?})");
                self.request_export(ctx);
            }
        }
        if let Some(deadline) = self.smoke_deadline {
            // В смоук-режиме не закрываем окно, пока идёт автосохранение.
            let export_pending = self.smoke_export.is_some() || self.export_active.is_some();
            if now >= deadline && !export_pending {
                self.smoke_deadline = None;
                log::info!("смоук-режим: закрытие окна по таймеру");
                ctx.send_viewport_cmd(ViewportCommand::Close);
            } else if !export_pending {
                ctx.request_repaint_after(deadline.duration_since(now));
            }
        }
        self.toasts.retain(|t| now.duration_since(t.born) < Duration::from_secs(5));
        // Настройки сохраняем через небольшую задержку после последнего изменения.
        if self.settings_dirty {
            if let Some(since) = self.settings_dirty_since {
                if now.duration_since(since) > Duration::from_millis(700) {
                    self.flush_settings();
                }
            }
        }
        let has_toasts = !self.toasts.is_empty();
        if self.scan_active.is_some()
            || self.scanners_loading
            || self.export_active.is_some()
            || self.edit_active.is_some()
            || self.update_checking
            || self.update_download.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(60));
        } else if has_toasts || busy_workers {
            ctx.request_repaint_after(Duration::from_millis(120));
        } else if self.settings_dirty {
            ctx.request_repaint_after(Duration::from_millis(750));
        }
    }
}

fn format_selector(
    ui: &mut Ui,
    current: ExportFormat,
    enabled: bool,
    p: &Palette,
) -> Option<ExportFormat> {
    let options = [
        (ExportFormat::Folder, "Папка", "Все файлы"),
        (ExportFormat::Zip, "ZIP", "Один архив"),
        (ExportFormat::Pdf, "PDF", "Один документ"),
    ];
    let gap = 8.0;
    let total_w = ui.available_width();
    let item_w = ((total_w - gap * 2.0) / 3.0).max(80.0);
    let h = 56.0;
    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, h), Sense::hover());
    let mut clicked = None;
    for (i, (value, title, subtitle)) in options.iter().enumerate() {
        let rect = Rect::from_min_size(
            Pos2::new(row_rect.left() + i as f32 * (item_w + gap), row_rect.top()),
            Vec2::new(item_w, h),
        );
        let resp = ui.interact(
            rect,
            Id::unique(("format_card", i)),
            if enabled { Sense::click() } else { Sense::hover() },
        );
        let selected = *value == current;
        let hovered = enabled && resp.hovered();
        let fill = if selected {
            p.accent_soft
        } else if hovered {
            p.card_hover
        } else {
            p.panel_alt
        };
        let stroke_color = if selected {
            alpha(p.accent, 190)
        } else if hovered {
            p.border_strong
        } else {
            p.border
        };
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(10),
            fill,
            Stroke::new(if selected { 1.5 } else { 1.0 }, stroke_color),
            StrokeKind::Inside,
        );
        painter.text(
            Pos2::new(rect.left() + 12.0, rect.top() + 18.0),
            Align2::LEFT_CENTER,
            *title,
            semibold(13.5),
            if !enabled {
                p.text_faint
            } else if selected {
                if p.dark { p.badge_scan_fg } else { p.accent }
            } else {
                p.text
            },
        );
        painter.text(
            Pos2::new(rect.left() + 12.0, rect.top() + 38.0),
            Align2::LEFT_CENTER,
            *subtitle,
            font(11.0),
            p.text_muted,
        );
        if selected {
            let dot = Pos2::new(rect.right() - 14.0, rect.top() + 14.0);
            painter.circle_filled(dot, 4.0, p.accent);
        }
        if enabled && hovered {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            if resp.clicked() {
                clicked = Some(*value);
            }
        }
    }
    clicked
}

impl eframe::App for ScanToPdfApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let busy = self.poll_all(&ctx);
        self.handle_input(&ctx);
        self.handle_dropped_files(&ctx);
        self.request_preview_if_needed(&ctx);
        self.update_window_size(&ctx);

        self.draw_top_bar(ui);
        self.draw_status_bar(ui);
        self.draw_left_panel(ui);
        self.draw_preview_panel(ui);
        self.draw_dnd_overlay(&ctx);
        self.draw_toasts(&ctx);
        self.draw_modal(&ctx);
        self.after_frame(&ctx, busy);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_settings();
        if let Some(active) = &self.export_active {
            active.cancel.store(true, Ordering::SeqCst);
        }
        if let Ok(guard) = self.scan_handle_slot.lock() {
            if let Some(handle) = guard.as_ref() {
                handle.cancel();
            }
        }
        log::info!("приложение завершено");
    }
}
