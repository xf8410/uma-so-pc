//! `hachimi_ura_pc` — Standalone Windows x86_64 Hachimi Edge plugin for Umamusume Festa (Matsuri) AI.
//!
//! Exports BOTH:
//! - `hachimi_init_v3(get_api, version)` — Hachimi Edge Plugin API v3 (used by current Windows Hachimi Edge)
//! - `hachimi_init(vtable, version)`     — Hachimi Edge Plugin API v2 (official docs fallback)

mod frame_builder;
mod hachimi_api;
mod hooks;
mod http_server;
mod il2cpp;
mod matsuri_bridge;
mod offsets;
mod platform;

use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;
use std::time::Duration;

use hachimi_api::{InitResult, Vtable};

static BOOT_ONCE: Once = Once::new();
static GAME_INIT_FIRED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_menu_item_click(_userdata: *mut c_void) {
    let en = matsuri_bridge::is_enabled();
    let obs = matsuri_bridge::is_observe_only();
    let (ready, search_n, decided, failed, turn, desc) = matsuri_bridge::summary_for_gui();
    let msg = format!(
        "URA Matsuri PC v{} | AI={} obs={} | ready={} n={} | T{} ok={}/err={} {}",
        env!("CARGO_PKG_VERSION"),
        if en { "ON" } else { "OFF" },
        obs,
        ready,
        search_n,
        turn,
        decided,
        failed,
        desc
    );
    hachimi_api::notify(&msg);
}

extern "C" fn on_menu_section(ui: *mut c_void, _userdata: *mut c_void) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hachimi_api::ui_heading(
            ui,
            &format!("URA Matsuri AI (PC v{})", env!("CARGO_PKG_VERSION")),
        );
        hachimi_api::ui_separator(ui);

        let mut enabled = matsuri_bridge::is_enabled();
        if hachimi_api::ui_checkbox(ui, "Enable Festa AI Auto-Play", &mut enabled) {
            matsuri_bridge::set_enabled_live(enabled);
            hachimi_api::ura_log(3, &format!("GUI toggled AI enabled={enabled}"));
        }

        let mut observe = matsuri_bridge::is_observe_only();
        if hachimi_api::ui_checkbox(ui, "Observe Only (Stage 1/2 Safe Mode)", &mut observe) {
            matsuri_bridge::set_observe_only_live(observe);
            hachimi_api::ura_log(3, &format!("GUI toggled observe_only={observe}"));
        }

        let (ready, search_n, decided, failed, turn, desc) = matsuri_bridge::summary_for_gui();
        if ready {
            hachimi_api::ui_colored_label(
                ui,
                110,
                235,
                140,
                255,
                &format!("Engine Ready | MCTS n={search_n} | T{turn} | ok={decided} err={failed}"),
            );
            if !desc.is_empty() {
                hachimi_api::ui_label(ui, &format!("Last Choice: {desc}"));
            }
        } else {
            hachimi_api::ui_label(
                ui,
                &format!("Engine Standby (starts on Festa auto-play) | n={search_n}"),
            );
        }

        if let Some(a) = hachimi_api::api() {
            hachimi_api::ui_small(
                ui,
                &format!(
                    "Hachimi API: {} (v{}) | HTTP: http://127.0.0.1:18765/health",
                    a.abi_mode, a.api_version
                ),
            );
        }

        if hachimi_api::ui_button(ui, "Reload ai_search.txt") {
            matsuri_bridge::reload_config_from_disk();
            hachimi_api::notify("URA PC: reloaded ai_search.txt");
        }
        if hachimi_api::ui_button(ui, "Install / Retry Hooks") {
            let ok = unsafe { hooks::install_core_hooks() };
            hachimi_api::notify(if ok {
                "URA PC: core hooks active"
            } else {
                "URA PC: hook install pending (game not ready)"
            });
        }
    }));
}

extern "C" fn on_game_initialized(_userdata: *mut c_void) {
    GAME_INIT_FIRED.store(true, Ordering::Release);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        hachimi_api::ura_log(3, "on_game_initialized callback fired");
        if matsuri_bridge::hooks_enabled_at_boot() {
            let ok = hooks::install_core_hooks();
            hachimi_api::ura_log(3, &format!("on_game_initialized install_core_hooks={ok}"));
        } else {
            hachimi_api::ura_log(3, "hooks_enabled=false (Stage 0 read-only probe mode)");
        }
        hachimi_api::notify(&format!(
            "URA Matsuri PC v{} Ready",
            env!("CARGO_PKG_VERSION")
        ));
    }));
}

fn boot_plugin() {
    BOOT_ONCE.call_once(|| {
        let paths = platform::paths();
        hachimi_api::ura_log(
            3,
            &format!(
                "hachimi_ura_pc v{} initializing (base_dir={})",
                env!("CARGO_PKG_VERSION"),
                paths.base_dir.display()
            ),
        );

        if let Some(a) = hachimi_api::api() {
            if let Some(f) = a.gui_register_menu_item_fn {
                let title = hachimi_api::to_cstr("URA Matsuri AI (PC)");
                unsafe {
                    let _ = f(title.as_ptr(), Some(on_menu_item_click), ptr::null_mut());
                }
            }
            if let Some(f) = a.gui_register_menu_section_fn {
                unsafe {
                    let _ = f(Some(on_menu_section), ptr::null_mut());
                }
            }
            if let Some(f) = a.hachimi_register_on_game_initialized_fn {
                unsafe {
                    let _ = f(Some(on_game_initialized), ptr::null_mut());
                }
            }
        }

        // Start local HTTP diagnostic/control server immediately (Stage 0 works even before game init).
        http_server::start();

        // Fallback boot watcher: ensures hooks install cleanly on Hachimi API v2 (which lacks
        // `hachimi_register_on_game_initialized`) or if `on_game_initialized` already fired.
        let _ = std::thread::Builder::new()
            .name("ura-pc-boot".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                for _ in 0..90 {
                    std::thread::sleep(Duration::from_secs(1));
                    if il2cpp::is_shutting_down() {
                        break;
                    }
                    let has_img = unsafe { !il2cpp::get_image().is_null() };
                    if !has_img {
                        continue;
                    }
                    if !matsuri_bridge::hooks_enabled_at_boot() {
                        hachimi_api::ura_log(
                            3,
                            "boot watcher: umamusume.dll ready; Stage 0 mode (hooks_enabled=false)",
                        );
                        break;
                    }
                    let ok = unsafe { hooks::install_core_hooks() };
                    if ok {
                        hachimi_api::ura_log(3, "boot watcher: core hooks installed");
                        break;
                    }
                }
            });

        hachimi_api::notify(&format!(
            "URA Matsuri PC v{} Loaded!",
            env!("CARGO_PKG_VERSION")
        ));
    });
}

/// Hachimi Edge Plugin API v3 entry point (tried first by Hachimi Edge v3+).
#[no_mangle]
pub unsafe extern "C" fn hachimi_init_v3(
    get_api: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
    version: i32,
) -> InitResult {
    let Some(get_api_fn) = get_api else {
        return InitResult::Error;
    };
    if version < 1 {
        return InitResult::Error;
    }
    let _ = hachimi_api::init_from_v3(get_api_fn, version);
    boot_plugin();
    InitResult::Ok
}

/// Official Hachimi Edge Plugin API v2 entry point (fallback for v2 hosts).
#[no_mangle]
pub unsafe extern "C" fn hachimi_init(vtable: *const Vtable, version: i32) -> InitResult {
    if vtable.is_null() || version < 2 {
        return InitResult::Error;
    }
    let _ = hachimi_api::init_from_v2(&*vtable, version);
    boot_plugin();
    InitResult::Ok
}
