#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(not(windows))]
compile_error!("This player currently targets Windows x64.");

mod app;
mod catalog;
mod mpv;
mod native_windows;
mod preload;

use anyhow::{Context, Result};
use app::PlayerApp;
use eframe::egui;
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const APP_TITLE: &str = "小米摄像机录像回放（Rust）";

#[derive(Deserialize)]
struct LocalConfig {
    #[serde(rename = "mediaRoot")]
    media_root: PathBuf,
}

fn media_root(project_root: &Path) -> Result<PathBuf> {
    let config_path = project_root.join("config.json");
    if !config_path.exists() {
        std::fs::copy(project_root.join("config.example.json"), &config_path)
            .context("创建本机 config.json 失败")?;
    }
    let config: LocalConfig =
        serde_json::from_slice(&std::fs::read(&config_path).context("读取 config.json 失败")?)
            .context("解析 config.json 失败")?;
    let root = if config.media_root.is_absolute() {
        config.media_root
    } else {
        project_root.join(config.media_root)
    };
    Ok(root)
}

fn project_root() -> PathBuf {
    let executable_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();

    // Source builds live below target/<triple>/<profile>; portable bundles put
    // config.example.json beside the executable. Resolve either layout at run
    // time instead of baking the developer's checkout path into the binary.
    executable_dir
        .ancestors()
        .find(|candidate| {
            candidate.join("config.example.json").is_file()
                || (candidate.join("config.json").is_file()
                    && candidate.join("tools/mpv/zoom_pan.lua").is_file())
        })
        .map(Path::to_path_buf)
        .unwrap_or(executable_dir)
}

fn main() -> Result<()> {
    let project_root = project_root();
    let root = media_root(&project_root)?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_TITLE)
            .with_inner_size([1440.0, 920.0])
            .with_min_inner_size([1024.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        APP_TITLE,
        options,
        Box::new(move |creation| {
            install_cjk_font(&creation.egui_ctx);
            Ok(Box::new(PlayerApp::new(project_root, root)))
        }),
    )
    .map_err(|error| anyhow::anyhow!(error.to_string()))
}

fn install_cjk_font(context: &egui::Context) {
    let Some(windows_dir) = std::env::var_os("WINDIR") else {
        return;
    };
    let font_path = PathBuf::from(windows_dir).join("Fonts").join("simhei.ttf");
    let Ok(bytes) = std::fs::read(font_path) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "simhei".to_string(),
        egui::FontData::from_owned(bytes).into(),
    );
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "simhei".to_string());
    context.set_fonts(fonts);
}
