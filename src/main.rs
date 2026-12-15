// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod character;
mod command;
mod config;
#[cfg(target_os = "linux")]
mod daemon;
#[cfg(test)]
mod docs;
mod hooks;
mod i18n;
mod instance;
mod sound;
mod state;
mod system;
mod theme;
mod timer;
mod tray;
mod ui;
mod updates;
mod uri;
mod webhook;

use std::cell::RefCell;
use std::net::TcpListener;
use std::rc::Rc;

use instance::Instance;

fn main() -> eframe::Result {
    // Handle CLI queries/meta-flags before starting the GUI, or forward action
    // verbs (`--toggle`, `--start`, `--pause`, …) to the running instance.
    let request = match instance::parse_args(std::env::args()) {
        instance::CliAction::Help => {
            instance::print_help();
            return Ok(());
        }
        instance::CliAction::Version => {
            println!("pomolotl {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        instance::CliAction::Status { json } => {
            if !instance::query_status(json) {
                std::process::exit(1);
            }
            return Ok(());
        }
        instance::CliAction::Watch { json } => {
            if !instance::watch_status(json) {
                std::process::exit(1);
            }
            return Ok(());
        }
        instance::CliAction::Send(verb) => verb,
    };
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut listener = match instance::acquire(&request) {
        Instance::Primary(listener) => Some(listener),
        Instance::AlreadyRunning => return Ok(()),
        Instance::Unknown => None,
    };
    // Not running yet: `--quit` and `--pause` have nothing to do; other requests run after startup.
    if matches!(request.as_str(), "quit" | "pause") {
        return Ok(());
    }
    let initial_command =
        instance::command_for(&request).filter(|c| *c != command::Command::ShowWindow);

    // Messages produced while loading follow the OS language until the
    // config says otherwise.
    i18n::set(i18n::Language::Auto);
    let (config, config_error) = config::Config::load();
    i18n::set(config.appearance.language);
    system::init();

    let daemon_flag = std::env::args().any(|a| a == "--daemon");
    let mini_only = std::env::args().any(|a| a == "--mini-only");
    let resume_running = std::env::args().any(|a| a == "--resume-running");
    let explicit_open = matches!(
        initial_command,
        Some(command::Command::SetContext {
            show_window: true,
            ..
        })
    ) || std::env::args().any(|a| {
        matches!(
            a.as_str(),
            "--show" | "--settings" | "--mini" | "--mini-only"
        )
    });
    // `--hidden` is what the autostart entry passes.
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut start_hidden = config.behavior.tray
        && !explicit_open
        && (daemon_flag
            || config.behavior.start_hidden
            || std::env::args().any(|a| a == "--hidden"));

    // On Wayland, winit cannot hide an open window (`set_visible(false)` is a
    // no-op). Run the headless tray daemon instead until the user opens a window.
    #[cfg(target_os = "linux")]
    if start_hidden && (daemon_flag || system::is_wayland()) {
        match daemon::run(
            config.clone(),
            &mut listener,
            initial_command.clone(),
            resume_running,
        ) {
            Ok(()) => return Ok(()),
            Err(e) => {
                eprintln!("pomolotl: tray unavailable ({e}), opening window");
                start_hidden = false;
            }
        }
    }

    let icon = std::sync::Arc::new(window_icon());
    let viewport = if mini_only {
        egui::ViewportBuilder::default()
            .with_title("Pomolotl · Mini")
            .with_app_id("pomolotl-mini")
            .with_icon(icon.clone())
            .with_decorations(false)
            .with_resizable(true)
            .with_taskbar(false)
            .with_window_level(egui::WindowLevel::AlwaysOnTop)
            .with_inner_size([
                config.mini.width.max(config::Mini::MIN_SIZE[0]),
                config.mini.height.max(config::Mini::MIN_SIZE[1]),
            ])
            .with_min_inner_size(config::Mini::MIN_SIZE)
    } else {
        egui::ViewportBuilder::default()
            .with_title("Pomolotl")
            .with_app_id("pomolotl")
            .with_icon(icon.clone())
            .with_visible(!start_hidden)
            .with_inner_size([
                config.window.width.max(config::Window::MIN_SIZE[0]),
                config.window.height.max(config::Window::MIN_SIZE[1]),
            ])
            .with_min_inner_size(config::Window::MIN_SIZE)
    };

    // Handed to the app by whichever renderer manages to start.
    let startup = Rc::new(RefCell::new(Some(Startup {
        config,
        listener,
        start_hidden,
        mini_only,
        resume_running,
        config_error,
        initial_command,
        icon,
    })));

    // OpenGL (glow) first: by far the lightest. `POMOLOTL_RENDERER=wgpu` skips it.
    let force_wgpu = cfg!(windows) && std::env::var("POMOLOTL_RENDERER").is_ok_and(|r| r == "wgpu");
    let result = if force_wgpu {
        Err(eframe::Error::AppCreation(
            "glow skipped (POMOLOTL_RENDERER=wgpu)".into(),
        ))
    } else {
        run(eframe::Renderer::Glow, viewport.clone(), &startup)
    };

    // No usable OpenGL (virtual machines, remote desktops, Windows on ARM
    // without the GL compatibility pack): Direct3D 12 through wgpu, which
    // also has a software fallback. Heavier, but it opens.
    #[cfg(windows)]
    if let Err(e) = &result
        && startup.borrow().is_some()
    {
        eprintln!("pomolotl: OpenGL unavailable ({e}), trying Direct3D 12");
        return run(eframe::Renderer::Wgpu, viewport, &startup);
    }
    result
}

/// What `PomolotlApp::new` needs besides the egui context.
struct Startup {
    config: config::Config,
    listener: Option<TcpListener>,
    start_hidden: bool,
    mini_only: bool,
    resume_running: bool,
    config_error: Option<String>,
    initial_command: Option<command::Command>,
    icon: std::sync::Arc<egui::IconData>,
}

fn run(
    renderer: eframe::Renderer,
    viewport: egui::ViewportBuilder,
    startup: &Rc<RefCell<Option<Startup>>>,
) -> eframe::Result {
    let startup = Rc::clone(startup);
    let options = eframe::NativeOptions {
        viewport,
        renderer,
        ..Default::default()
    };
    eframe::run_native(
        "pomolotl",
        options,
        Box::new(move |cc| {
            let s = startup
                .borrow_mut()
                .take()
                .expect("the app is created once");
            Ok(Box::new(app::PomolotlApp::new(
                cc,
                s.config,
                s.listener,
                s.start_hidden,
                s.mini_only,
                s.resume_running,
                s.config_error,
                s.initial_command,
                s.icon,
            )))
        }),
    )
}

/// The app icon (assets/icon.svg), rasterized once for the window/taskbar.
fn window_icon() -> egui::IconData {
    let size = egui::SizeHint::Size {
        width: 128,
        height: 128,
        maintain_aspect_ratio: true,
    };
    let image = egui_extras::image::load_svg_bytes_with_size(
        include_bytes!("../assets/icon.svg"),
        size,
        &Default::default(),
    )
    .expect("bundled icon is valid");
    egui::IconData {
        rgba: image
            .pixels
            .iter()
            .flat_map(|c| c.to_srgba_unmultiplied())
            .collect(),
        width: image.size[0] as u32,
        height: image.size[1] as u32,
    }
}
