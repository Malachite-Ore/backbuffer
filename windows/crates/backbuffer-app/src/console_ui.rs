use backbuffer_core::model::{
    BufferDuration, CaptureFps, CaptureSettings, CaptureTargetKind, EngineState, QualityPreset,
    ResolutionCap, VideoCodec,
};
use backbuffer_core::settings::AppPaths;
use egui::{Color32, Context, RichText, Stroke, Ui, Vec2};

use crate::hotkeys::parse_hotkey_string;

const GRAPHITE_BG: Color32 = Color32::from_rgb(0x18, 0x18, 0x1A);
const PANEL_BG: Color32 = Color32::from_rgb(0x22, 0x22, 0x26);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x34, 0x34, 0x3A);
const AMBER: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xF4, 0xF4, 0xF5);
const TEXT_MUTED: Color32 = Color32::from_rgb(0xA1, 0xA1, 0xAA);
const GREEN_OK: Color32 = Color32::from_rgb(0x22, 0xC5, 0x5E);
const RED_ERR: Color32 = Color32::from_rgb(0xEF, 0x44, 0x44);

#[derive(Debug, Clone)]
pub struct ConsoleTelemetry {
    pub state: EngineState,
    pub active_fps: f32,
    pub gpu_name: String,
    pub capture_strategy: String,
    pub hdr_tonemap_active: bool,
}

#[derive(Debug, Clone)]
pub enum ConsoleAction {
    SaveClipNow,
    TogglePause,
    OpenMastersFolder,
    RefreshWindows,
    SelectTarget(CaptureTargetKind),
    ApplySettings(CaptureSettings),
    Quit,
}

pub struct ConsoleUiState {
    pub settings: CaptureSettings,
    pub telemetry: ConsoleTelemetry,
    pub windows_list: Vec<(isize, String)>,
    pub selected_target: CaptureTargetKind,
    pub hotkey_input: String,
    pub hotkey_error: Option<String>,
    pub masters_dir_input: String,
    pub actions: Vec<ConsoleAction>,
    style_applied: bool,
}

impl ConsoleUiState {
    pub fn new(
        settings: CaptureSettings,
        telemetry: ConsoleTelemetry,
        windows_list: Vec<(isize, String)>,
        selected_target: CaptureTargetKind,
    ) -> Self {
        let hotkey_input = settings.hotkey.clone();
        let masters_dir_input = AppPaths::masters_dir().to_string_lossy().into_owned();
        Self {
            settings,
            telemetry,
            windows_list,
            selected_target,
            hotkey_input,
            hotkey_error: None,
            masters_dir_input,
            actions: Vec::new(),
            style_applied: false,
        }
    }

    pub fn take_actions(&mut self) -> Vec<ConsoleAction> {
        std::mem::take(&mut self.actions)
    }
}

fn apply_studio_theme(ctx: &Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = GRAPHITE_BG;
    visuals.panel_fill = GRAPHITE_BG;
    visuals.faint_bg_color = PANEL_BG;
    visuals.extreme_bg_color = Color32::from_rgb(0x11, 0x11, 0x13);
    visuals.widgets.noninteractive.bg_fill = PANEL_BG;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(0x2A, 0x2A, 0x30);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x36, 0x36, 0x3E);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, AMBER);
    visuals.widgets.active.bg_fill = AMBER;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, GRAPHITE_BG);
    visuals.selection.bg_fill = AMBER.gamma_multiply(0.35);
    visuals.selection.stroke = Stroke::new(1.0, AMBER);
    ctx.set_visuals(visuals);
}

pub fn draw_console_ui(ui: &mut Ui, state: &mut ConsoleUiState) {
    if !state.style_applied {
        apply_studio_theme(ui.ctx());
        state.style_applied = true;
    }

    egui::CentralPanel::default().show(ui, |ui| {
        ui.spacing_mut().item_spacing = Vec2::new(10.0, 8.0);

        // Top Bar: Brand + Quit
        ui.horizontal(|ui| {
            ui.label(RichText::new("BACKBUFFER").size(18.0).strong().color(AMBER));
            ui.label(RichText::new("WINDOWS CORE ENGINE · v0.1.0-beta.2").size(12.0).color(TEXT_MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Quit").clicked() {
                    state.actions.push(ConsoleAction::Quit);
                }
            });
        });

        ui.separator();

        // Status Header
        egui::Frame::new()
            .fill(PANEL_BG)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let (status_label, status_color) = match &state.telemetry.state {
                        EngineState::Buffering { .. } => ("BUFFERING", GREEN_OK),
                        EngineState::Paused => ("PAUSED", AMBER),
                        EngineState::Idle => ("IDLE", TEXT_MUTED),
                        EngineState::Error(_) => ("ERROR", RED_ERR),
                    };
                    ui.label(RichText::new(status_label).strong().color(status_color));
                    ui.separator();

                    if let EngineState::Buffering { seconds, ram_bytes } = &state.telemetry.state {
                        let mb = *ram_bytes as f64 / (1024.0 * 1024.0);
                        ui.label(format!("{seconds:.1}s · {mb:.1} MB"));
                        ui.separator();
                    } else if let EngineState::Error(msg) = &state.telemetry.state {
                        ui.label(RichText::new(msg).color(RED_ERR));
                        ui.separator();
                    }

                    ui.label(format!("{:.1} FPS", state.telemetry.active_fps));
                    ui.separator();
                    ui.label(format!(
                        "{} ({})",
                        state.telemetry.gpu_name, state.telemetry.capture_strategy
                    ));

                    if state.telemetry.hdr_tonemap_active {
                        ui.separator();
                        ui.label(RichText::new("HDR -> SDR").strong().color(AMBER));
                    }
                });
            });

        // Primary Actions
        ui.horizontal(|ui| {
            let save_btn = egui::Button::new(RichText::new("Save Clip Now").strong().color(GRAPHITE_BG))
                .fill(AMBER);
            if ui.add(save_btn).clicked() {
                state.actions.push(ConsoleAction::SaveClipNow);
            }

            let pause_label = match state.telemetry.state {
                EngineState::Paused => "Resume",
                _ => "Pause",
            };
            if ui.button(pause_label).clicked() {
                state.actions.push(ConsoleAction::TogglePause);
            }

            if ui.button("Open Masters Folder").clicked() {
                state.actions.push(ConsoleAction::OpenMastersFolder);
            }
        });

        ui.separator();

        // Core Engine Settings
        let mut settings_changed = false;

        egui::Grid::new("core_settings_grid")
            .num_columns(2)
            .spacing([16.0, 10.0])
            .show(ui, |ui| {
                ui.label("FPS");
                ui.horizontal(|ui| {
                    for fps in [CaptureFps::Fps24, CaptureFps::Fps30, CaptureFps::Fps60] {
                        let label = match fps {
                            CaptureFps::Fps24 => "24",
                            CaptureFps::Fps30 => "30",
                            CaptureFps::Fps60 => "60",
                        };
                        if ui.selectable_value(&mut state.settings.fps, fps, label).changed() {
                            settings_changed = true;
                        }
                    }
                });
                ui.end_row();

                ui.label("Resolution Cap");
                ui.horizontal(|ui| {
                    for cap in [ResolutionCap::P720, ResolutionCap::P1080, ResolutionCap::Native] {
                        let label = match cap {
                            ResolutionCap::P720 => "720p",
                            ResolutionCap::P1080 => "1080p",
                            ResolutionCap::Native => "Native",
                        };
                        if ui.selectable_value(&mut state.settings.cap, cap, label).changed() {
                            settings_changed = true;
                        }
                    }
                });
                ui.end_row();

                ui.label("Quality Preset");
                ui.horizontal(|ui| {
                    for q in [
                        QualityPreset::Compact,
                        QualityPreset::Balanced,
                        QualityPreset::High,
                        QualityPreset::PostMaster,
                    ] {
                        let label = match q {
                            QualityPreset::Compact => "Compact",
                            QualityPreset::Balanced => "Balanced",
                            QualityPreset::High => "High",
                            QualityPreset::PostMaster => "Post Master",
                        };
                        if ui.selectable_value(&mut state.settings.quality, q, label).changed() {
                            settings_changed = true;
                        }
                    }
                });
                ui.end_row();

                ui.label("Codec");
                ui.horizontal(|ui| {
                    if ui
                        .selectable_value(&mut state.settings.codec, VideoCodec::H264, "H.264")
                        .changed()
                    {
                        settings_changed = true;
                    }
                    if ui
                        .selectable_value(&mut state.settings.codec, VideoCodec::Hevc, "HEVC")
                        .changed()
                    {
                        settings_changed = true;
                    }
                });
                ui.end_row();

                ui.label("Buffer Duration");
                ui.horizontal(|ui| {
                    for d in [
                        BufferDuration::S15,
                        BufferDuration::S30,
                        BufferDuration::S60,
                        BufferDuration::S120,
                    ] {
                        let label = match d {
                            BufferDuration::S15 => "15s",
                            BufferDuration::S30 => "30s",
                            BufferDuration::S60 => "60s",
                            BufferDuration::S120 => "120s",
                        };
                        if ui
                            .selectable_value(&mut state.settings.duration, d, label)
                            .changed()
                        {
                            settings_changed = true;
                        }
                    }
                });
                ui.end_row();

                ui.label("Capture Target (Ephemeral)");
                ui.horizontal(|ui| {
                    let is_full = matches!(state.selected_target, CaptureTargetKind::FullDisplay);
                    if ui.selectable_label(is_full, "Full Display").clicked() && !is_full {
                        state.selected_target = CaptureTargetKind::FullDisplay;
                        state
                            .actions
                            .push(ConsoleAction::SelectTarget(CaptureTargetKind::FullDisplay));
                    }

                    let current_label = match &state.selected_target {
                        CaptureTargetKind::FullDisplay => "Pick Window...".to_string(),
                        CaptureTargetKind::Window { title, .. } => title.clone(),
                    };
                    egui::ComboBox::from_id_salt("window_picker")
                        .selected_text(current_label)
                        .show_ui(ui, |ui| {
                            for (hwnd, title) in &state.windows_list {
                                let selected = matches!(
                                    &state.selected_target,
                                    CaptureTargetKind::Window { hwnd_raw, .. } if *hwnd_raw == *hwnd
                                );
                                if ui.selectable_label(selected, title).clicked() {
                                    let target = CaptureTargetKind::Window {
                                        hwnd_raw: *hwnd,
                                        title: title.clone(),
                                    };
                                    state.selected_target = target.clone();
                                    state.actions.push(ConsoleAction::SelectTarget(target));
                                }
                            }
                        });

                    if ui.button("Refresh").clicked() {
                        state.actions.push(ConsoleAction::RefreshWindows);
                    }
                });
                ui.end_row();

                ui.label("Save Hotkey");
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut state.hotkey_input);
                    if ui.button("Apply").clicked() {
                        match parse_hotkey_string(&state.hotkey_input) {
                            Ok(_) => {
                                state.hotkey_error = None;
                                state.settings.hotkey = state.hotkey_input.trim().to_string();
                                settings_changed = true;
                            }
                            Err(err) => {
                                state.hotkey_error = Some(err);
                            }
                        }
                    }
                    if let Some(err) = &state.hotkey_error {
                        ui.label(RichText::new(err).color(RED_ERR).small());
                    }
                });
                ui.end_row();

                ui.label("Masters Folder");
                ui.horizontal(|ui| {
                    ui.label(&state.masters_dir_input);
                    if ui.button("Open").clicked() {
                        state.actions.push(ConsoleAction::OpenMastersFolder);
                    }
                });
                ui.end_row();

                ui.label("Start with Windows");
                if ui
                    .checkbox(&mut state.settings.start_with_windows, "Launch minimized to tray")
                    .changed()
                {
                    settings_changed = true;
                }
                ui.end_row();
            });

        if settings_changed {
            state
                .actions
                .push(ConsoleAction::ApplySettings(state.settings.clone()));
        }
    });
}
