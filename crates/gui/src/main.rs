#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;
mod icon;
mod icons_ui;
mod player_view;
mod share_card;
mod theme;

use std::sync::Arc;

use anyhow::{Context, Result};
use eframe::egui;
use moemusic_core::{AppConfig, LogCategory};

use crate::app::MoeMusicGuiApp;
use crate::backend::spawn_backend;
use crate::icon::generate_app_icon_data;
use crate::theme::{ThemePreset, apply_modular_theme, install_cjk_fallback_fonts};

fn main() -> Result<()> {
    moemusic_core::install_panic_hook();
    moemusic_core::log_info!(
        LogCategory::System,
        "GUI",
        "starting moeMusic v{}",
        env!("CARGO_PKG_VERSION")
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to initialize tokio runtime")?;
    let initial_config = runtime
        .block_on(AppConfig::load_or_create_default())
        .unwrap_or_default();
    let initial_preset = ThemePreset::from_id(&initial_config.theme);
    let rt_handle = runtime.handle().clone();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("moeMusic")
            .with_app_id("moemusic")
            .with_icon(Arc::new(generate_app_icon_data()))
            .with_inner_size([1220.0, 760.0])
            .with_min_inner_size([860.0, 540.0]),
        ..Default::default()
    };

    eframe::run_native(
        "moeMusic",
        native_options,
        Box::new(move |cc| {
            install_cjk_fallback_fonts(&cc.egui_ctx);
            apply_modular_theme(&cc.egui_ctx, &initial_preset.palette());
            let native_hwnd = extract_native_hwnd(cc);
            let (cmd_tx, evt_rx) = spawn_backend(&rt_handle, cc.egui_ctx.clone(), native_hwnd);
            Ok(Box::new(MoeMusicGuiApp::new(
                cmd_tx,
                evt_rx,
                initial_config,
                rt_handle.clone(),
            )))
        }),
    )
    .map_err(|err| anyhow::anyhow!("GUI launch failed (eframe): {err}"))?;

    Ok(())
}

#[cfg(target_os = "windows")]
fn extract_native_hwnd(cc: &eframe::CreationContext<'_>) -> Option<usize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as usize),
        _ => None,
    }
}

#[cfg(not(target_os = "windows"))]
fn extract_native_hwnd(_cc: &eframe::CreationContext<'_>) -> Option<usize> {
    None
}
