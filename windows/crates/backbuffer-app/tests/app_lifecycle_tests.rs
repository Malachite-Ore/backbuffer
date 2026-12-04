#![deny(warnings)]

use backbuffer_app::console_ui::{draw_console_ui, ConsoleTelemetry, ConsoleUiState};
use backbuffer_app::d3d11_egui::D3D11EguiHost;
use backbuffer_app::hotkeys::parse_hotkey_string;
use backbuffer_core::model::{CaptureSettings, CaptureTargetKind, EngineState};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, VK_F10, VK_F8, VK_F9, VK_S,
};

#[test]
fn test_parse_hotkey_string_valid_and_invalid() {
    assert_eq!(
        parse_hotkey_string("Ctrl+Shift+S").unwrap(),
        (MOD_CONTROL.0 | MOD_SHIFT.0, VK_S.0 as u32)
    );
    assert_eq!(parse_hotkey_string("F8").unwrap(), (0, VK_F8.0 as u32));
    assert_eq!(parse_hotkey_string("F9").unwrap(), (0, VK_F9.0 as u32));
    assert_eq!(
        parse_hotkey_string("Alt+F10").unwrap(),
        (MOD_ALT.0, VK_F10.0 as u32)
    );

    // Invalid combos should be rejected cleanly
    assert!(parse_hotkey_string("").is_err());
    assert!(parse_hotkey_string("Ctrl+Shift+").is_err());
    assert!(parse_hotkey_string("Ctrl+InvalidKey").is_err());
    assert!(parse_hotkey_string("UnknownMod+S").is_err());
}

#[test]
fn test_d3d11_egui_5x_create_render_teardown_lifecycle() {
    let mut ui_state = ConsoleUiState::new(
        CaptureSettings::default(),
        ConsoleTelemetry {
            state: EngineState::Buffering {
                seconds: 12.5,
                ram_bytes: 18 * 1024 * 1024,
            },
            active_fps: 60.0,
            gpu_name: "NVIDIA GeForce RTX 3060".to_string(),
            capture_strategy: "DXGI".to_string(),
            hdr_tonemap_active: true,
        },
        vec![],
        CaptureTargetKind::FullDisplay,
    );

    for _cycle in 0..5 {
        let mut host = D3D11EguiHost::create("Backbuffer Test", 960, 640, false)
            .expect("D3D11EguiHost::create should succeed");

        for _frame in 0..3 {
            let keep_open = host
                .render_frame(|ctx| {
                    draw_console_ui(ctx, &mut ui_state);
                })
                .expect("render_frame should succeed");
            assert!(keep_open);
        }

        host.teardown();
    }
}

#[test]
fn test_egui_default_fonts_load_ascii_glyphs() {
    let defs = egui::FontDefinitions::default();
    assert!(
        !defs.font_data.is_empty(),
        "egui default_fonts feature must embed built-in font data"
    );

    let ctx = egui::Context::default();
    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::Vec2::new(640.0, 400.0),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw_input, |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.label("BACKBUFFER WINDOWS CORE ENGINE");
        });
    });
    assert!(
        !output.textures_delta.set.is_empty(),
        "font atlas texture delta should be uploaded on first frame"
    );
    output.textures_delta.clear();
    let (w_a, w_i) = ctx.fonts_mut(|f| {
        let fid = egui::FontId::proportional(14.0);
        (f.glyph_width(&fid, 'A'), f.glyph_width(&fid, 'i'))
    });
    assert!(w_a > 0.0 && w_i > 0.0, "ASCII glyphs must have positive width");
    assert!(
        (w_a - w_i).abs() > 0.5,
        "proportional Latin font should distinguish 'A' ({w_a}) from 'i' ({w_i}), not fallback tofu boxes"
    );
}
