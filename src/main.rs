#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod convert;
mod docx;
mod export;
mod formats;
mod image_edit;
mod logging;
mod model;
mod paths;
mod pdf_split;
mod preview;
mod scan;
mod ui;
mod updater;
mod util;

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;
use eframe::egui_wgpu;
use eframe::wgpu;

use crate::app::ScanToPdfApp;
use crate::model::Settings;
use crate::paths::AppPaths;

// ---------------------------------------------------------------------------
// Режимы рендеринга
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderMode {
    Dx12,
    OpenGl,
    Software,
}

impl RenderMode {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "dx12" | "wgpu" | "directx12" | "directx" => Some(Self::Dx12),
            "opengl" | "gl" | "glow" | "opengl2" => Some(Self::OpenGl),
            "software" | "warp" | "dx12-warp" => Some(Self::Software),
            _ => None,
        }
    }

    fn as_arg(self) -> &'static str {
        match self {
            Self::Dx12 => "dx12",
            Self::OpenGl => "opengl",
            Self::Software => "software",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Dx12 => "DX12 (аппаратный)",
            Self::OpenGl => "OpenGL",
            Self::Software => "DX12 WARP (программный)",
        }
    }
}

/// Аргументы командной строки: `--renderer <режим>` и повторяемый `--fallback <режим>`.
/// Без аргументов используется цепочка OpenGL → DX12 → программный WARP:
/// DX12 выбирается, только если OpenGL 2.0+ недоступен.
fn parse_chain(args: &[String]) -> Vec<RenderMode> {
    let mut requested: Option<RenderMode> = None;
    let mut fallbacks: Vec<RenderMode> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if let Some(value) = arg.strip_prefix("--renderer=") {
            if let Some(mode) = RenderMode::parse(value) {
                requested = Some(mode);
            } else {
                log::warn!("неизвестный режим рендеринга: {value}");
            }
            i += 1;
        } else if arg == "--renderer" {
            if let Some(value) = args.get(i + 1) {
                if let Some(mode) = RenderMode::parse(value) {
                    requested = Some(mode);
                } else {
                    log::warn!("неизвестный режим рендеринга: {value}");
                }
                i += 1;
            }
            i += 1;
        } else if let Some(value) = arg.strip_prefix("--fallback=") {
            if let Some(mode) = RenderMode::parse(value) {
                fallbacks.push(mode);
            } else {
                log::warn!("неизвестный резервный режим рендеринга: {value}");
            }
            i += 1;
        } else if arg == "--fallback" {
            if let Some(value) = args.get(i + 1) {
                if let Some(mode) = RenderMode::parse(value) {
                    fallbacks.push(mode);
                } else {
                    log::warn!("неизвестный резервный режим рендеринга: {value}");
                }
                i += 1;
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    let mut chain: Vec<RenderMode> = Vec::new();
    match requested {
        Some(mode) => {
            chain.push(mode);
            for fallback in fallbacks {
                if !chain.contains(&fallback) {
                    chain.push(fallback);
                }
            }
        }
        None => {
            chain.extend([RenderMode::OpenGl, RenderMode::Dx12, RenderMode::Software]);
        }
    }
    chain
}

// ---------------------------------------------------------------------------
/// Выбор DX12-адаптера: аппаратный (Discrete → Integrated → Virtual → Other,
/// без Cpu) либо программный WARP (Cpu).
fn select_dx12_adapter(
    adapters: &[wgpu::Adapter],
    surface: Option<&wgpu::Surface<'_>>,
    software: bool,
) -> Result<wgpu::Adapter, String> {
    for adapter in adapters {
        let info = adapter.get_info();
        log::info!(
            "DX12 адаптер: {} ({:?}, {:?}, backend {:?})",
            info.name,
            info.device_type,
            info.driver,
            info.backend
        );
    }
    let mut candidates: Vec<(u8, &wgpu::Adapter)> = adapters
        .iter()
        .filter(|adapter| {
            let info = adapter.get_info();
            info.backend == wgpu::Backend::Dx12
                && surface.is_none_or(|s| adapter.is_surface_supported(s))
                && if software {
                    info.device_type == wgpu::DeviceType::Cpu
                } else {
                    info.device_type != wgpu::DeviceType::Cpu
                }
        })
        .map(|adapter| {
            let info = adapter.get_info();
            let rank = if software {
                0
            } else {
                match info.device_type {
                    wgpu::DeviceType::DiscreteGpu => 0,
                    wgpu::DeviceType::IntegratedGpu => 1,
                    wgpu::DeviceType::VirtualGpu => 2,
                    wgpu::DeviceType::Other => 3,
                    wgpu::DeviceType::Cpu => 4,
                }
            };
            (rank, adapter)
        })
        .collect();
    candidates.sort_by_key(|(rank, _)| *rank);
    candidates
        .first()
        .map(|(_, adapter)| (*adapter).clone())
        .ok_or_else(|| {
            if software {
                "программный адаптер WARP (DX12, DeviceType::Cpu) не найден".to_string()
            } else {
                "подходящий аппаратный DX12-адаптер не найден".to_string()
            }
        })
}

fn wgpu_config(software: bool) -> egui_wgpu::WgpuConfiguration {
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = wgpu::Backends::DX12;
    setup.power_preference = wgpu::PowerPreference::HighPerformance;
    setup.native_adapter_selector = Some(Arc::new(move |adapters, surface| {
        select_dx12_adapter(adapters, surface, software)
    }));
    egui_wgpu::WgpuConfiguration {
        wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(setup),
        ..Default::default()
    }
}

fn parse_gl_major(version: &str) -> Option<u32> {
    let token: String = version
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    token.split('.').next()?.parse::<u32>().ok()
}

/// Проверяет, что фактически созданный рендерер соответствует запрошенному режиму,
/// и возвращает короткое описание для интерфейса и журнала.
fn describe_renderer(
    mode: RenderMode,
    cc: &eframe::CreationContext<'_>,
) -> Result<String, String> {
    match mode {
        RenderMode::Dx12 | RenderMode::Software => {
            let state = cc
                .wgpu_render_state
                .as_ref()
                .ok_or_else(|| "wgpu не был инициализирован (нет RenderState)".to_string())?;
            let info = state.adapter.get_info();
            log::info!(
                "рендерер wgpu: name={:?} backend={:?} device_type={:?} driver={:?} {:?}",
                info.name,
                info.backend,
                info.device_type,
                info.driver,
                info.driver_info
            );
            if info.backend != wgpu::Backend::Dx12 {
                return Err(format!("ожидался DX12, получен backend {:?}", info.backend));
            }
            match mode {
                RenderMode::Software => {
                    if info.device_type != wgpu::DeviceType::Cpu {
                        return Err(format!(
                            "ожидался программный адаптер, выбран {:?} «{}»",
                            info.device_type, info.name
                        ));
                    }
                    Ok(format!("DX12 WARP · {}", info.name))
                }
                RenderMode::Dx12 => {
                    if info.device_type == wgpu::DeviceType::Cpu {
                        return Err(format!(
                            "выбран программный адаптер «{}» вместо аппаратного",
                            info.name
                        ));
                    }
                    Ok(format!("DX12 · {}", info.name))
                }
                RenderMode::OpenGl => unreachable!(),
            }
        }
        RenderMode::OpenGl => {
            use eframe::glow::HasContext;
            let gl = cc
                .gl
                .as_ref()
                .ok_or_else(|| "OpenGL-контекст не создан".to_string())?;
            let (version, renderer) = unsafe {
                (
                    gl.get_parameter_string(eframe::glow::VERSION),
                    gl.get_parameter_string(eframe::glow::RENDERER),
                )
            };
            log::info!("рендерер OpenGL: version={version:?} renderer={renderer:?}");
            let major = parse_gl_major(&version)
                .ok_or_else(|| format!("не удалось определить версию OpenGL: {version:?}"))?;
            if major < 2 {
                return Err(format!("OpenGL {version} ниже требуемой версии 2.0"));
            }
            Ok(format!("OpenGL {version} · {renderer}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Запуск одного режима и цепочка дочерних процессов
// ---------------------------------------------------------------------------

fn load_icon() -> egui::IconData {
    const ICON_BYTES: &[u8] = include_bytes!("../assets/icon.png");
    match image::load_from_memory(ICON_BYTES) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            let (width, height) = rgba.dimensions();
            egui::IconData {
                rgba: rgba.into_raw(),
                width,
                height,
            }
        }
        Err(err) => {
            log::warn!("не удалось загрузить иконку окна: {err}");
            egui::IconData::default()
        }
    }
}

fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "неизвестная паника".into()
    }
}

fn run_mode(mode: RenderMode, paths: &AppPaths, settings: Settings) -> Result<(), String> {
    let initial_size = settings
        .window_size
        .map(|[w, h]| egui::vec2(w, h))
        .unwrap_or_else(|| egui::vec2(1440.0, 900.0));
    let viewport = egui::ViewportBuilder::default()
        .with_title("ScanToPdf")
        .with_app_id("ScanToPdf")
        .with_inner_size(initial_size)
        .with_min_inner_size(egui::vec2(1024.0, 680.0))
        .with_icon(load_icon());

    let mut options = eframe::NativeOptions {
        viewport,
        centered: true,
        persist_window: false,
        ..Default::default()
    };
    match mode {
        RenderMode::Dx12 => {
            options.renderer = eframe::Renderer::Wgpu;
            options.wgpu_options = wgpu_config(false);
        }
        RenderMode::Software => {
            options.renderer = eframe::Renderer::Wgpu;
            options.wgpu_options = wgpu_config(true);
        }
        RenderMode::OpenGl => {
            options.renderer = eframe::Renderer::Glow;
        }
    }

    let paths = paths.clone();
    let creator: eframe::AppCreator<'_> = Box::new(move |cc| {
        let info = describe_renderer(mode, cc)?;
        log::info!("рендерер активен: {info}");
        let app = ScanToPdfApp::new(cc, paths.clone(), settings.clone(), info);
        Ok(Box::new(app))
    });

    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
        eframe::run_native("ScanToPdf", options, creator)
    }));
    match outcome {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(format!("{err}")),
        Err(payload) => Err(format!("паника при инициализации: {}", panic_text(payload))),
    }
}

fn child_args(chain: &[RenderMode]) -> Vec<String> {
    let mut args = Vec::new();
    args.push("--renderer".to_string());
    args.push(chain[0].as_arg().to_string());
    for mode in &chain[1..] {
        args.push("--fallback".to_string());
        args.push(mode.as_arg().to_string());
    }
    args
}

fn spawn_fallback(chain: &[RenderMode]) -> Result<i32, String> {
    let exe: PathBuf = std::env::current_exe()
        .map_err(|e| format!("не удалось определить путь к исполняемому файлу: {e}"))?;
    let args = child_args(chain);
    log::info!("запуск дочернего процесса: {} {:?}", exe.display(), args);
    let status = std::process::Command::new(&exe)
        .args(&args)
        .status()
        .map_err(|e| format!("не удалось запустить дочерний процесс: {e}"))?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(windows)]
fn show_fatal_message(title: &str, text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::{HSTRING, PCWSTR};
    let text_h = HSTRING::from(text);
    let title_h = HSTRING::from(title);
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(text_h.as_ptr()),
            PCWSTR(title_h.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn show_fatal_message(title: &str, text: &str) {
    eprintln!("{title}: {text}");
}

fn run_chain(chain: &[RenderMode], paths: &AppPaths, settings: &Settings) -> i32 {
    let mode = chain[0];
    log::info!(
        "=== ScanToPdf: попытка запуска рендерера «{}» (цепочка: {}) ===",
        mode.title(),
        chain
            .iter()
            .map(|m| m.as_arg())
            .collect::<Vec<_>>()
            .join(" → ")
    );
    match run_mode(mode, paths, settings.clone()) {
        Ok(()) => {
            log::info!("приложение завершено штатно (режим {})", mode.as_arg());
            0
        }
        Err(err) => {
            log::error!("рендерер «{}» недоступен: {err}", mode.title());
            if chain.len() > 1 {
                match spawn_fallback(&chain[1..]) {
                    Ok(code) => code,
                    Err(spawn_err) => {
                        let text = format!(
                            "Не удалось запустить резервный режим рендеринга.\n\n{spawn_err}\n\nИсходная ошибка: {err}"
                        );
                        log::error!("{text}");
                        show_fatal_message("ScanToPdf — ошибка запуска", &text);
                        1
                    }
                }
            } else {
                let text = format!(
                    "Не удалось запустить приложение ни в одном режиме рендеринга.\n\nПоследняя ошибка: {err}\n\nПодробности записаны в журнал:\n{}",
                    paths.log_file.display()
                );
                log::error!("{text}");
                show_fatal_message("ScanToPdf — ошибка запуска", &text);
                1
            }
        }
    }
}

/// Завершает процесс, не запуская teardown CRT/DLL. Это важно: в момент выхода
/// могут ещё работать фоновые потоки предпросмотра, конвертации или рендеринга,
/// и обычный `std::process::exit` способен надолго зависнуть на их статических
/// деструкторах, оставляя процесс-зомби и блокируя exe-файл.
fn exit_now(code: i32) -> ! {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        unsafe {
            let _ = TerminateProcess(GetCurrentProcess(), code as u32);
        }
    }
    std::process::exit(code);
}

fn main() {
    let paths = AppPaths::discover();
    logging::init(&paths.log_file);
    std::panic::set_hook(Box::new(|info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "неизвестное место".into());
        log::error!("паника ({location}): {info}");
    }));
    paths.cleanup_old_sessions();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let chain = parse_chain(&args);
    let settings = Settings::load(&paths.settings_file);
    log::info!(
        "запуск ScanToPdf {}; журнал: {}; настройки: {}",
        env!("CARGO_PKG_VERSION"),
        paths.log_file.display(),
        paths.settings_file.display()
    );
    let code = run_chain(&chain, &paths, &settings);
    exit_now(code);
}
