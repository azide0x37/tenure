//! Tenure: reads IBM and OpenJ9 dump sets and says what is holding the heap.
//!
//! A single portable executable. It runs as the user who started it, draws its own interface
//! with the GPU, and never opens a network connection.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod fmt;
mod motion;
mod paths;
mod platform;
mod selftest;
mod session;
mod shot;
mod theme;
mod views;
mod widgets;

fn main() {
    platform::attach_console();
    let args = match app::Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("tenure: {message}");
            std::process::exit(2);
        }
    };
    if args.version {
        println!("Tenure {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.self_test {
        std::process::exit(selftest::run());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Tenure")
            .with_app_id("tenure")
            .with_icon(icon())
            .with_inner_size([1220.0, 780.0])
            .with_min_inner_size([900.0, 580.0])
            .with_drag_and_drop(true),
        centered: true,
        wgpu_options: renderer(),
        ..Default::default()
    };
    if let Err(err) = eframe::run_native("Tenure", options, Box::new(move |cc| Ok(Box::new(app::TenureApp::new(cc, args))))) {
        // A GUI-subsystem program has nowhere to print: without this, a machine whose graphics
        // driver cannot start wgpu would see the program simply not open.
        platform::fatal(&format!(
            "Tenure could not start its window.\n\n{err}\n\nTenure draws with the graphics card through Direct3D 12 or Vulkan. \
             Updating the graphics driver usually fixes this."
        ));
        std::process::exit(1);
    }
}

/// The application icon, the same artwork as the executable's icon resource.
fn icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/tenure-256.png")).unwrap_or_default()
}

/// Direct3D 12 first, Vulkan as the fallback, on Windows; the platform default elsewhere.
/// `WGPU_BACKEND` still overrides, for diagnosing a driver.
fn renderer() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
    use eframe::wgpu;

    let mut setup = WgpuSetupCreateNew::without_display_handle();
    if cfg!(windows) {
        setup.instance_descriptor.backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::DX12 | wgpu::Backends::VULKAN);
        setup.native_adapter_selector = Some(std::sync::Arc::new(choose_adapter));
    }
    WgpuConfiguration { wgpu_setup: WgpuSetup::CreateNew(setup), ..Default::default() }
}

/// Hardware before software, Direct3D 12 before Vulkan, the discrete GPU before the integrated
/// one; WARP (Direct3D's software rasteriser) last, so a remote desktop or a virtual machine
/// without a GPU still gets a window.
pub(crate) fn choose_adapter(adapters: &[eframe::wgpu::Adapter], surface: Option<&eframe::wgpu::Surface<'_>>) -> Result<eframe::wgpu::Adapter, String> {
    use eframe::wgpu::{Backend, DeviceType};
    let rank = |a: &eframe::wgpu::Adapter| {
        let info = a.get_info();
        let kind = match info.device_type {
            DeviceType::DiscreteGpu => 0,
            DeviceType::IntegratedGpu => 1,
            DeviceType::VirtualGpu | DeviceType::Other => 2,
            DeviceType::Cpu => 4,
        };
        let backend = if info.backend == Backend::Dx12 { 0 } else { 1 };
        (kind / 4, backend, kind)
    };
    adapters
        .iter()
        .filter(|a| surface.is_none_or(|s| a.is_surface_supported(s)))
        .min_by_key(|a| rank(a))
        .cloned()
        .ok_or_else(|| {
            let found: Vec<String> = adapters.iter().map(|a| a.get_info()).map(|i| format!("{} ({:?})", i.name, i.backend)).collect();
            if found.is_empty() {
                if cfg!(target_os = "macos") {
                    "No Metal graphics adapter was found.".to_owned()
                } else {
                    "No Direct3D 12 or Vulkan graphics adapter was found.".to_owned()
                }
            } else {
                format!("None of the graphics adapters can draw to this window: {}.", found.join(", "))
            }
        })
}
