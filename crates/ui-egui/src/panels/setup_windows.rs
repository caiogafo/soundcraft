//! Setup menu windows matching Pro Tools' Setup workflow:
//! - `Hardware Setup` (`Setup › Hardware...`): two-pane Peripherals/Clock + 5-tab Interface view
//!   (`Main`, `Analog In`, `Analog Out`, `Monitor`, `Mixer`).
//! - `Playback Engine` (`Setup › Playback Engine...`): interface picker, `Settings` (`H/W Buffer Size`,
//!   `Host Engine`, `Video Engine`, `Max Voices`), `Disk Playback` (`Cache Size` Normal..28 GB with
//!   physical RAM warning), and live device status.
//! - `Disk Allocation`, `Peripherals`, `Video Sync Offset`, `Click/Countoff`, and Timecode/Feet+Frames
//!   position/offset windows wired directly to `setup.*` engine commands.

use crate::SoundApp;
use crate::theme::{Tokens, bold, mono};
use egui::{CornerRadius, RichText, Stroke, Ui, vec2};
use serde_json::json;
use soundcraft_playback::devices::{AudioConfig, AudioSystem, DeviceInfo};
use std::sync::Arc;

const HW_CLOCK_SOURCES: &[&str] = &["Internal", "AES/EBU", "ADAT 1-8", "Word Clock (48kHz)"];
const HW_EXT_CLOCKS: &[&str] = &["Word Clock (48 kHz)", "Word Clock (44.1 kHz)", "Word Clock (96 kHz)", "Off"];
const HW_INPUT_SOURCES: &[&str] = &["Analog 1-2", "Analog 3-4", "Analog 5-6", "Analog 7-8", "AES/EBU 1-2", "AES/EBU 3-4", "ADAT 1-2", "ADAT 3-4"];
const HW_OUTPUT_TARGETS: &[&str] = &["Analog 1-2", "Analog 3-4", "Analog 5-6", "Analog 7-8", "AES/EBU 1-2", "AES/EBU 3-4", "ADAT 1-2", "ADAT 3-4"];
const HW_LIMITERS: &[&str] = &["None", "Soft Clip", "Limiter"];
const DISK_CACHE_OPTIONS: &[(&str, u64)] = &[
    ("Normal", 0),
    ("256 MB", 256),
    ("512 MB", 512),
    ("1 GB", 1024),
    ("2 GB", 2048),
    ("3 GB", 3072),
    ("4 GB", 4096),
    ("5 GB", 5120),
    ("6 GB", 6144),
    ("7 GB", 7168),
    ("8 GB", 8192),
    ("9 GB", 9216),
    ("10 GB", 10240),
    ("12 GB", 12288),
    ("14 GB", 14336),
    ("16 GB", 16384),
    ("20 GB", 20480),
    ("24 GB", 24576),
    ("28 GB", 28672),
];

/// Show all Setup windows that are currently open.
pub fn show(app: &mut SoundApp, ctx: &egui::Context) {
    hardware_setup(app, ctx);
    playback_engine(app, ctx);
    disk_allocation(app, ctx);
    peripherals_window(app, ctx);
    video_sync_offset_window(app, ctx);
    click_countoff_window(app, ctx);
    position_offset_window(app, ctx);
    ram_warning_modal(app, ctx);
    buffer_error_modal(app, ctx);
}

/// Enumerated audio systems cached in egui memory (refreshed on demand).
pub(crate) fn audio_systems(ctx: &egui::Context, refresh: bool) -> Arc<Vec<AudioSystem>> {
    let id = egui::Id::unique("audio_systems");
    if !refresh && let Some(s) = ctx.data(|d| d.get_temp::<Arc<Vec<AudioSystem>>>(id)) {
        return s;
    }
    let s = Arc::new(soundcraft_playback::devices::audio_systems());
    ctx.data_mut(|d| d.insert_temp(id, Arc::clone(&s)));
    s
}

fn chosen_system<'a>(systems: &'a [AudioSystem], cfg: &AudioConfig) -> Option<&'a AudioSystem> {
    cfg.system
        .as_deref()
        .and_then(|n| systems.iter().find(|s| s.name.eq_ignore_ascii_case(n)))
        .or_else(|| systems.iter().find(|s| s.is_default))
        .or(systems.first())
}

fn chosen_device<'a>(devices: &'a [DeviceInfo], name: Option<&str>) -> Option<&'a DeviceInfo> {
    name.and_then(|n| devices.iter().find(|d| d.name == n)).or_else(|| devices.iter().find(|d| d.is_default))
}

// ─── 1. Hardware Setup ────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum HardwareTab {
    #[default]
    Main,
    AnalogIn,
    AnalogOut,
    Monitor,
    Mixer,
}

impl HardwareTab {
    const ALL: [Self; 5] = [Self::Main, Self::AnalogIn, Self::AnalogOut, Self::Monitor, Self::Mixer];

    const fn label(self) -> &'static str {
        match self {
            Self::Main => "Main",
            Self::AnalogIn => "Analog In",
            Self::AnalogOut => "Analog Out",
            Self::Monitor => "Monitor",
            Self::Mixer => "Mixer",
        }
    }
}

#[derive(Debug, Clone, Default)]
struct HardwareDraft {
    tab: HardwareTab,
    audio: AudioConfig,
    clock_source: String,
    ext_clock_out: String,
    identify: bool,
    digital_in_fmt: usize, // 0=AES/EBU, 1=S/PDIF, 2=Optical (S/PDIF)
    sample_rate_conv: bool,
    optical_out_fmt: usize, // 0=ADAT, 1=Optical S/PDIF
    spdif_tascam: bool,
    input_pairs: [String; 4],
    output_pairs: [String; 4],
    analog_in_ref_plus4: [bool; 4],
    analog_in_limiter: [String; 4],
    analog_out_ref_plus4: [bool; 4],
    analog_out_trim_db: [f32; 4],
    monitor_dim_db: f32,
    monitor_mono: bool,
    mixer_levels: [f32; 4],
}

impl HardwareDraft {
    fn from_app(app: &SoundApp) -> Self {
        let p = &app.ui.pref_values;
        let s = |k: &str, def: &str| p.strings.get(k).cloned().unwrap_or_else(|| def.to_string());
        let b = |k: &str, def: bool| p.bools.get(k).copied().unwrap_or(def);
        Self {
            tab: HardwareTab::Main,
            audio: app.ui.audio.clone(),
            clock_source: s("hw.clock_source", "Internal"),
            ext_clock_out: s("hw.ext_clock_out", "Word Clock (48 kHz)"),
            identify: false,
            digital_in_fmt: s("hw.digital_in_fmt", "0").parse().unwrap_or(0),
            sample_rate_conv: b("hw.sample_rate_conv", false),
            optical_out_fmt: s("hw.optical_out_fmt", "0").parse().unwrap_or(0),
            spdif_tascam: b("hw.spdif_tascam", false),
            input_pairs: [
                s("hw.in_pair.0", "Analog 1-2"),
                s("hw.in_pair.1", "Analog 3-4"),
                s("hw.in_pair.2", "AES/EBU 1-2"),
                s("hw.in_pair.3", "ADAT 1-2"),
            ],
            output_pairs: [
                s("hw.out_pair.0", "Analog 1-2"),
                s("hw.out_pair.1", "AES/EBU 1-2"),
                s("hw.out_pair.2", "AES/EBU 3-4"),
                s("hw.out_pair.3", "Analog 7-8"),
            ],
            analog_in_ref_plus4: [b("hw.ain_ref.0", true), b("hw.ain_ref.1", true), b("hw.ain_ref.2", true), b("hw.ain_ref.3", true)],
            analog_in_limiter: [s("hw.ain_lim.0", "None"), s("hw.ain_lim.1", "None"), s("hw.ain_lim.2", "None"), s("hw.ain_lim.3", "None")],
            analog_out_ref_plus4: [b("hw.aout_ref.0", true), b("hw.aout_ref.1", true), b("hw.aout_ref.2", true), b("hw.aout_ref.3", true)],
            analog_out_trim_db: [0.0; 4],
            monitor_dim_db: -20.0,
            monitor_mono: b("hw.monitor_mono", false),
            mixer_levels: [0.0; 4],
        }
    }

    fn save_to_app(&self, app: &mut SoundApp) {
        let mut set_s = |k: &str, v: &str| {
            let _ = app.run("ui.preference", json!({"key": k, "string": v}));
        };
        set_s("hw.clock_source", &self.clock_source);
        set_s("hw.ext_clock_out", &self.ext_clock_out);
        set_s("hw.digital_in_fmt", &self.digital_in_fmt.to_string());
        set_s("hw.optical_out_fmt", &self.optical_out_fmt.to_string());
        for (i, v) in self.input_pairs.iter().enumerate() {
            set_s(&format!("hw.in_pair.{i}"), v);
        }
        for (i, v) in self.output_pairs.iter().enumerate() {
            set_s(&format!("hw.out_pair.{i}"), v);
        }
        for (i, v) in self.analog_in_limiter.iter().enumerate() {
            set_s(&format!("hw.ain_lim.{i}"), v);
        }
        let mut set_b = |k: &str, v: bool| {
            let _ = app.run("ui.preference", json!({"key": k, "bool": v}));
        };
        set_b("hw.sample_rate_conv", self.sample_rate_conv);
        set_b("hw.spdif_tascam", self.spdif_tascam);
        set_b("hw.monitor_mono", self.monitor_mono);
        for (i, &v) in self.analog_in_ref_plus4.iter().enumerate() {
            set_b(&format!("hw.ain_ref.{i}"), v);
        }
        for (i, &v) in self.analog_out_ref_plus4.iter().enumerate() {
            set_b(&format!("hw.aout_ref.{i}"), v);
        }
    }
}

/// Setup › Hardware...: two-pane Peripherals/Clock + 5-tab Interface configuration window.
pub fn hardware_setup(app: &mut SoundApp, ctx: &egui::Context) {
    let mut open = app.ui.show_hardware_setup;
    if !open {
        return;
    }
    let draft_id = egui::Id::unique("hardware_setup_draft");
    let mut draft = ctx.data(|d| d.get_temp::<HardwareDraft>(draft_id)).unwrap_or_else(|| HardwareDraft::from_app(app));
    let systems = audio_systems(ctx, false);
    let mut refresh = false;
    let mut apply = false;
    let mut cancel = false;

    egui::Window::new(crate::localization::text("Hardware Setup"))
        .id(egui::Id::unique("hardware_setup_window"))
        .open(&mut open)
        .default_size(vec2(760.0, 460.0))
        .min_size(vec2(660.0, 400.0))
        .resizable(true)
        .collapsible(false)
        .show(ctx, |ui| {
            let sys = chosen_system(&systems, &draft.audio);
            let out_dev = sys.and_then(|s| chosen_device(&s.outputs, draft.audio.output.as_deref()));
            let iface_name = out_dev.map(|d| d.name.clone()).unwrap_or_else(|| crate::localization::text("System Default").to_string());
            let host_name = sys.map(|s| s.name.as_str()).unwrap_or("Native Audio");
            let sr_khz = (app.player.as_ref().map_or(app.engine.session().sample_rate.hz(), |p| p.device_rate) as f64) / 1000.0;

            ui.horizontal_top(|ui| {
                // Left Pane: Peripherals list + Clock Source + Loop Master + Sample Rate + Identify.
                ui.vertical(|ui| {
                    ui.set_width(225.0);
                    hardware_left_pane(ui, &mut draft, &systems, host_name, &iface_name, sr_khz, &mut refresh);
                });
                ui.add_space(8.0);
                // Right Pane: Interface title + 5 tabs.
                ui.vertical(|ui| {
                    ui.set_min_width(470.0);
                    ui.label(RichText::new(crate::localized_format!("Interface: {name}", name = iface_name)).strong().size(12.5));
                    ui.add_space(4.0);
                    hardware_tabs(ui, &mut draft.tab);
                    let t = Tokens::current();
                    egui::Frame::new()
                        .fill(t.panel_bg2)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(3.0)
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_min_size(vec2(465.0, 305.0));
                            match draft.tab {
                                HardwareTab::Main => hardware_main_tab(ui, &mut draft, sys),
                                HardwareTab::AnalogIn => hardware_analog_in_tab(ui, &mut draft),
                                HardwareTab::AnalogOut => hardware_analog_out_tab(ui, &mut draft),
                                HardwareTab::Monitor => hardware_monitor_tab(ui, &mut draft),
                                HardwareTab::Mixer => hardware_mixer_tab(ui, &mut draft),
                            }
                        });
                });
            });

            ui.add_space(6.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("OK")).fill(Tokens::current().accent_dark)).clicked() {
                        apply = true;
                    }
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("Cancel"))).clicked() {
                        cancel = true;
                    }
                });
            });
        });

    if refresh {
        audio_systems(ctx, true);
    }
    if apply {
        draft.save_to_app(app);
        if draft.audio != app.ui.audio
            && let Err(e) = app.apply_audio_config(draft.audio.clone())
        {
            app.ui.status = e;
        }
        open = false;
    } else if cancel {
        open = false;
    }

    if open {
        ctx.data_mut(|d| d.insert_temp(draft_id, draft));
    } else {
        ctx.data_mut(|d| d.remove_temp::<HardwareDraft>(draft_id));
    }
    app.ui.show_hardware_setup = open;
}

fn hardware_left_pane(
    ui: &mut Ui,
    draft: &mut HardwareDraft,
    systems: &[AudioSystem],
    host_name: &str,
    iface_name: &str,
    sr_khz: f64,
    refresh: &mut bool,
) {
    let t = Tokens::current();
    ui.horizontal(|ui| {
        ui.label(RichText::new(crate::localization::text("Peripherals")).strong());
        if ui.small_button(crate::localization::text("Refresh")).clicked() {
            *refresh = true;
        }
    });
    egui::Frame::new().fill(t.panel_bg).stroke(Stroke::new(1.0, t.border)).corner_radius(2.0).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt("hw_peripherals_list").max_height(155.0).auto_shrink([false, false]).show(ui, |ui| {
            let mut listed = 0usize;
            for sys in systems {
                for dev in &sys.outputs {
                    listed += 1;
                    let selected = draft.audio.output.as_deref() == Some(dev.name.as_str())
                        || (draft.audio.output.is_none() && dev.is_default && sys.is_default);
                    let label = format!("{} #{}", dev.name, listed);
                    if ui.selectable_label(selected, label).clicked() {
                        draft.audio.system = Some(sys.name.clone());
                        draft.audio.output = Some(dev.name.clone());
                    }
                }
            }
            if listed == 0 {
                let _ = ui.selectable_label(true, crate::localization::text("System Default #1"));
            }
        });
    });

    ui.add_space(6.0);
    ui.label(RichText::new(format!("{host_name}, Port 1")).small().color(t.text_dim));
    ui.add_space(6.0);

    ui.label(crate::localization::text("Clock Source:"));
    let clock_combo = craft_ui::ComboBox::from_id_salt("hw_clock_source")
        .width(210.0)
        .selected_text(crate::localization::text(&draft.clock_source))
        .show_ui(ui, |ui| {
            for &src in HW_CLOCK_SOURCES {
                ui.selectable_value(&mut draft.clock_source, src.to_string(), crate::localization::text(src));
            }
        });
    clock_combo.response.accessible_name(crate::localization::text("Clock Source:"));

    ui.add_space(10.0);
    ui.label(RichText::new(format!("{} {iface_name}", crate::localization::text("Loop Master:"))).small().color(t.text_dim));
    ui.label(RichText::new(format!("{} {sr_khz:.1} kHz", crate::localization::text("Sample Rate:"))).small().color(t.text_dim));

    ui.add_space(14.0);
    ui.checkbox(&mut draft.identify, crate::localization::text("Identify"));
}

fn hardware_tabs(ui: &mut Ui, active: &mut HardwareTab) {
    let t = Tokens::current();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for tab in HardwareTab::ALL {
            let selected = *active == tab;
            let btn = egui::Button::new(RichText::new(crate::localization::text(tab.label())).strong().size(11.0))
                .fill(if selected { t.panel_bg2 } else { t.toolbar_group })
                .stroke(Stroke::new(1.0, if selected { t.accent } else { t.border }))
                .min_size(vec2(0.0, 22.0))
                .corner_radius(CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 });
            if ui.add(btn).clicked() {
                *active = tab;
            }
        }
    });
}

fn hardware_main_tab(ui: &mut Ui, draft: &mut HardwareDraft, sys: Option<&AudioSystem>) {
    let pairs = ["1-2", "3-4", "5-6", "7-8"];
    ui.columns(2, |cols| {
        cols[0].label(RichText::new(crate::localization::text("Input")).strong());
        egui::Grid::new("hw_main_in_grid").num_columns(2).spacing([8.0, 4.0]).show(&mut cols[0], |ui| {
            for (i, p) in pairs.iter().enumerate() {
                ui.label(RichText::new(*p).font(mono(11.0)));
                let cb = craft_ui::ComboBox::from_id_salt(("hw_in_p", i)).width(135.0).selected_text(&draft.input_pairs[i]).show_ui(ui, |ui| {
                    for &opt in HW_INPUT_SOURCES {
                        ui.selectable_value(&mut draft.input_pairs[i], opt.to_string(), opt);
                    }
                });
                cb.response.accessible_name(format!("Input {p}"));
                ui.end_row();
            }
        });

        cols[1].label(RichText::new(crate::localization::text("Output")).strong());
        egui::Grid::new("hw_main_out_grid").num_columns(2).spacing([8.0, 4.0]).show(&mut cols[1], |ui| {
            for (i, p) in pairs.iter().enumerate() {
                ui.label(RichText::new(*p).font(mono(11.0)));
                let cb = craft_ui::ComboBox::from_id_salt(("hw_out_p", i)).width(135.0).selected_text(&draft.output_pairs[i]).show_ui(ui, |ui| {
                    for &opt in HW_OUTPUT_TARGETS {
                        ui.selectable_value(&mut draft.output_pairs[i], opt.to_string(), opt);
                    }
                });
                cb.response.accessible_name(format!("Output {p}"));
                ui.end_row();
            }
        });
    });

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(6.0);

    ui.columns(2, |cols| {
        cols[0].label(RichText::new(crate::localization::text("Digital 1-2 Input Format:")).strong());
        cols[0].radio_value(&mut draft.digital_in_fmt, 0, "AES/EBU");
        cols[0].radio_value(&mut draft.digital_in_fmt, 1, "S/PDIF");
        cols[0].radio_value(&mut draft.digital_in_fmt, 2, "Optical (S/PDIF)");
        cols[0].add_space(4.0);
        cols[0].checkbox(&mut draft.sample_rate_conv, crate::localization::text("Sample Rate Conversion"));

        cols[1].label(RichText::new(crate::localization::text("Optical Output Format:")).strong());
        cols[1].radio_value(&mut draft.optical_out_fmt, 0, "ADAT");
        cols[1].radio_value(&mut draft.optical_out_fmt, 1, "Optical S/PDIF");
        cols[1].add_space(4.0);
        cols[1].add_enabled_ui(draft.optical_out_fmt == 1, |ui| {
            ui.label(RichText::new(crate::localization::text("S/PDIF Output Format:")).small());
            ui.checkbox(&mut draft.spdif_tascam, "Tascam");
        });
    });

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label(crate::localization::text("Ext. Clock Output:"));
        let ext = craft_ui::ComboBox::from_id_salt("hw_ext_clock")
            .width(180.0)
            .selected_text(crate::localization::text(&draft.ext_clock_out))
            .show_ui(ui, |ui| {
                for &opt in HW_EXT_CLOCKS {
                    ui.selectable_value(&mut draft.ext_clock_out, opt.to_string(), crate::localization::text(opt));
                }
            });
        ext.response.accessible_name(crate::localization::text("Ext. Clock Output:"));
    });

    if let Some(sys) = sys
        && !sys.inputs.is_empty()
    {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(crate::localization::text("Input device"));
            let def = sys.inputs.iter().find(|d| d.is_default).map_or("System Default", |d| d.name.as_str());
            let shown = draft.audio.input.as_deref().unwrap_or(def);
            let cb = craft_ui::ComboBox::from_id_salt("hw_real_input_dev").width(240.0).selected_text(shown).show_ui(ui, |ui| {
                ui.selectable_value(&mut draft.audio.input, None, crate::localized_format!("Default ({default})", default = def));
                for d in &sys.inputs {
                    ui.selectable_value(&mut draft.audio.input, Some(d.name.clone()), format!("{} ({} ch)", d.name, d.max_channels));
                }
            });
            cb.response.accessible_name(crate::localization::text("Input device"));
        });
    }
}

fn hardware_analog_in_tab(ui: &mut Ui, draft: &mut HardwareDraft) {
    let t = Tokens::current();
    egui::Grid::new("hw_analog_in_grid").num_columns(3).spacing([24.0, 10.0]).striped(true).show(ui, |ui| {
        ui.label(RichText::new(crate::localization::text("Channel")).strong());
        ui.label(RichText::new(crate::localization::text("Reference Level")).strong());
        ui.label(RichText::new(crate::localization::text("Limiter")).strong());
        ui.end_row();
        for ch in 0..4usize {
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(vec2(12.0, 12.0), egui::Sense::hover());
                ui.painter().circle_stroke(dot.center(), 4.5, Stroke::new(1.4, t.text_dim));
                ui.label(RichText::new(format!("Ch {}", ch + 1)).strong());
            });
            ui.horizontal(|ui| {
                ui.radio_value(&mut draft.analog_in_ref_plus4[ch], true, "+4 dBu");
                ui.radio_value(&mut draft.analog_in_ref_plus4[ch], false, "-10 dBV");
            });
            let lim = craft_ui::ComboBox::from_id_salt(("hw_ain_lim", ch))
                .width(120.0)
                .selected_text(crate::localization::text(&draft.analog_in_limiter[ch]))
                .show_ui(ui, |ui| {
                    for &opt in HW_LIMITERS {
                        ui.selectable_value(&mut draft.analog_in_limiter[ch], opt.to_string(), crate::localization::text(opt));
                    }
                });
            lim.response.accessible_name(format!("Ch {} Limiter", ch + 1));
            ui.end_row();
        }
    });
}

fn hardware_analog_out_tab(ui: &mut Ui, draft: &mut HardwareDraft) {
    egui::Grid::new("hw_analog_out_grid").num_columns(3).spacing([24.0, 10.0]).striped(true).show(ui, |ui| {
        ui.label(RichText::new(crate::localization::text("Channel")).strong());
        ui.label(RichText::new(crate::localization::text("Reference Level")).strong());
        ui.label(RichText::new(crate::localization::text("Trim")).strong());
        ui.end_row();
        for ch in 0..4usize {
            ui.label(RichText::new(format!("Out {}", ch + 1)).strong());
            ui.horizontal(|ui| {
                ui.radio_value(&mut draft.analog_out_ref_plus4[ch], true, "+4 dBu");
                ui.radio_value(&mut draft.analog_out_ref_plus4[ch], false, "-10 dBV");
            });
            ui.add(egui::DragValue::new(&mut draft.analog_out_trim_db[ch]).range(-24.0..=6.0).speed(0.1).suffix(" dB"))
                .accessible_name(format!("Out {} Trim", ch + 1));
            ui.end_row();
        }
    });
}

fn hardware_monitor_tab(ui: &mut Ui, draft: &mut HardwareDraft) {
    egui::Grid::new("hw_monitor_grid").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
        ui.label(crate::localization::text("Dim Level"));
        ui.add(egui::DragValue::new(&mut draft.monitor_dim_db).range(-40.0..=0.0).speed(0.5).suffix(" dB"))
            .accessible_name(crate::localization::text("Dim Level"));
        ui.end_row();
        ui.label(crate::localization::text("Mono Folddown"));
        ui.checkbox(&mut draft.monitor_mono, crate::localization::text("Sum Monitor Output to Mono"));
        ui.end_row();
    });
}

fn hardware_mixer_tab(ui: &mut Ui, draft: &mut HardwareDraft) {
    ui.label(RichText::new(crate::localization::text("Direct Low-Latency Monitor Foldback")).strong());
    ui.add_space(6.0);
    egui::Grid::new("hw_mixer_grid").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
        for (i, label) in ["Ch 1-2", "Ch 3-4", "Ch 5-6", "Ch 7-8"].iter().enumerate() {
            ui.label(*label);
            ui.add(egui::Slider::new(&mut draft.mixer_levels[i], -60.0..=12.0).suffix(" dB")).accessible_name(format!("Foldback {label}"));
            ui.end_row();
        }
    });
}

// ─── 2. Playback Engine ───────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
struct PlaybackEngineDraft {
    audio: AudioConfig,
    ignore_errors: bool,
    dynamic_plugin_processing: bool,
    delay_compensation: bool,
    video_engine_enabled: bool,
    disk_cache_mb: u64,
}

impl PlaybackEngineDraft {
    fn from_app(app: &SoundApp) -> Self {
        let p = &app.ui.pref_values;
        Self {
            audio: app.ui.audio.clone(),
            ignore_errors: p.bools.get("pe.ignore_errors").copied().unwrap_or(false),
            dynamic_plugin_processing: p.bools.get("pe.dynamic_plugins").copied().unwrap_or(true),
            delay_compensation: app.engine.session().edit.delay_compensation,
            video_engine_enabled: p.bools.get("pe.video_engine").copied().unwrap_or(true),
            disk_cache_mb: p.strings.get("pe.disk_cache_mb").and_then(|s| s.parse().ok()).unwrap_or(256),
        }
    }
}

fn cache_label(mb: u64) -> &'static str {
    DISK_CACHE_OPTIONS.iter().find(|(_, v)| *v == mb).map_or("Normal", |(lbl, _)| *lbl)
}

/// Detect available physical RAM in MiB (falls back to 16 GiB on platforms without `/proc/meminfo`).
fn total_ram_mb() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:")
                    && let Some(kb_str) = rest.split_whitespace().next()
                    && let Ok(kb) = kb_str.parse::<u64>()
                {
                    return kb / 1024;
                }
            }
        }
    }
    16 * 1024
}

/// Setup › Playback Engine...: Pro Tools-style Playback Engine modal window.
pub fn playback_engine(app: &mut SoundApp, ctx: &egui::Context) {
    let mut open = app.ui.show_playback_engine;
    if !open {
        return;
    }
    let draft_id = egui::Id::unique("pe_protools_draft");
    let mut draft = ctx.data(|d| d.get_temp::<PlaybackEngineDraft>(draft_id)).unwrap_or_else(|| PlaybackEngineDraft::from_app(app));
    let systems = audio_systems(ctx, false);
    let mut refresh = false;
    let mut apply = false;
    let mut cancel = false;

    egui::Window::new(crate::localization::text("Playback Engine"))
        .id(egui::Id::unique("playback_engine_window"))
        .open(&mut open)
        .default_size(vec2(520.0, 515.0))
        .min_size(vec2(480.0, 440.0))
        .resizable(true)
        .collapsible(false)
        .show(ctx, |ui| {
            let t = Tokens::current();
            let sys = chosen_system(&systems, &draft.audio);
            let out_dev = sys.and_then(|s| chosen_device(&s.outputs, draft.audio.output.as_deref()));

            // Top: Playback Engine selector (lists all real cpal devices across hosts).
            ui.horizontal(|ui| {
                ui.label(RichText::new(crate::localization::text("Playback Engine:")).strong());
                let cur_name = draft
                    .audio
                    .output
                    .clone()
                    .or_else(|| out_dev.map(|d| d.name.clone()))
                    .unwrap_or_else(|| crate::localization::text("System Default").to_string());
                let pe_combo = craft_ui::ComboBox::from_id_salt("pe_engine_select").width(290.0).selected_text(cur_name).show_ui(ui, |ui| {
                    if ui.selectable_label(draft.audio.output.is_none(), crate::localization::text("System Default")).clicked() {
                        draft.audio.system = None;
                        draft.audio.output = None;
                        draft.audio.input = None;
                    }
                    for s in systems.iter() {
                        for d in &s.outputs {
                            let is_sel = draft.audio.output.as_deref() == Some(d.name.as_str())
                                && draft.audio.system.as_deref().is_none_or(|n| n.eq_ignore_ascii_case(&s.name));
                            let entry = format!("{} ({} · {} ch)", d.name, s.name, d.max_channels);
                            if ui.selectable_label(is_sel, entry).clicked() {
                                draft.audio.system = Some(s.name.clone());
                                draft.audio.output = Some(d.name.clone());
                            }
                        }
                    }
                });
                pe_combo.response.accessible_name(crate::localization::text("Playback Engine:"));
                if ui.small_button(crate::localization::text("Refresh")).clicked() {
                    refresh = true;
                }
            });

            ui.add_space(6.0);

            // Section 1: Settings
            section_box(ui, "Settings", |ui| {
                egui::Grid::new("pe_settings_grid").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
                    ui.label(crate::localization::text("H/W Buffer Size:"));
                    let buffers = out_dev.map(DeviceInfo::buffer_sizes).unwrap_or_else(|| vec![32, 64, 128, 256, 512, 1024, 2048]);
                    let buf_text = draft
                        .audio
                        .buffer_size
                        .map_or_else(|| crate::localization::text("Device default").to_string(), |b| crate::localized_format!("{b} Samples", b = b));
                    let buf_cb = craft_ui::ComboBox::from_id_salt("pe_hw_buffer").width(220.0).selected_text(buf_text).show_ui(ui, |ui| {
                        ui.selectable_value(&mut draft.audio.buffer_size, None, crate::localization::text("Device default"));
                        for b in buffers {
                            ui.selectable_value(&mut draft.audio.buffer_size, Some(b), crate::localized_format!("{b} Samples", b = b));
                        }
                    });
                    buf_cb.response.accessible_name(crate::localization::text("H/W Buffer Size:"));
                    ui.end_row();

                    ui.label(crate::localization::text("Sample Rate:"));
                    let rates = out_dev.map_or_else(|| vec![44_100, 48_000, 88_200, 96_000], |d| d.sample_rates.clone());
                    let rate_text =
                        draft.audio.sample_rate.map_or_else(|| crate::localization::text("Device default").to_string(), |r| format!("{r} Hz"));
                    let rate_cb = craft_ui::ComboBox::from_id_salt("pe_sample_rate").width(220.0).selected_text(rate_text).show_ui(ui, |ui| {
                        ui.selectable_value(&mut draft.audio.sample_rate, None, crate::localization::text("Device default"));
                        for r in rates {
                            ui.selectable_value(&mut draft.audio.sample_rate, Some(r), format!("{r} Hz"));
                        }
                    });
                    rate_cb.response.accessible_name(crate::localization::text("Sample Rate:"));
                    ui.end_row();

                    ui.label(crate::localization::text("Host Engine:"));
                    ui.vertical(|ui| {
                        ui.checkbox(&mut draft.ignore_errors, crate::localization::text("Ignore Errors During Playback/Record"));
                        ui.label(RichText::new(crate::localization::text("(may cause clicks and pops)")).small().color(t.text_dim));
                        ui.checkbox(&mut draft.dynamic_plugin_processing, crate::localization::text("Dynamic Plug-In Processing"));
                        ui.checkbox(&mut draft.delay_compensation, crate::localization::text("Delay compensation"));
                    });
                    ui.end_row();

                    ui.label(crate::localization::text("Video Engine:"));
                    ui.checkbox(&mut draft.video_engine_enabled, crate::localization::text("Enable"));
                    ui.end_row();

                    ui.label(crate::localization::text("Max Voices:"));
                    ui.label(RichText::new(crate::localization::text("384 (Voice Packs Enabled: 0)")).color(t.text_dim));
                    ui.end_row();
                });

                if draft.audio.buffer_size == Some(32) && !draft.ignore_errors {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(crate::localization::text(
                            "32 Samples provides minimal latency for recording; increase to 256–1024 Samples for mixing if CPU overloads occur.",
                        ))
                        .small()
                        .color(t.meter_yellow),
                    );
                }
            });

            ui.add_space(6.0);

            // Section 2: Disk Playback
            section_box(ui, "Disk Playback", |ui| {
                ui.horizontal(|ui| {
                    ui.label(crate::localization::text("Cache Size:"));
                    let cb = craft_ui::ComboBox::from_id_salt("pe_disk_cache")
                        .width(180.0)
                        .height(300.0)
                        .selected_text(crate::localization::text(cache_label(draft.disk_cache_mb)))
                        .show_ui(ui, |ui| {
                            for (i, &(lbl, mb)) in DISK_CACHE_OPTIONS.iter().enumerate() {
                                if i == 1 {
                                    ui.separator();
                                }
                                ui.selectable_value(&mut draft.disk_cache_mb, mb, crate::localization::text(lbl));
                            }
                        });
                    cb.response.accessible_name(crate::localization::text("Cache Size:"));
                });
                ui.add_space(3.0);
                ui.label(
                    RichText::new(crate::localization::text(
                        "Lower values for the disk buffer reduce memory usage. Higher values improve disk performance.",
                    ))
                    .small()
                    .color(t.text_dim),
                );
            });

            ui.add_space(6.0);
            // Compact live audio engine status bar + reconnect
            ui.horizontal_wrapped(|ui| {
                let status = app.player.as_ref().map_or_else(
                    || crate::localization::text("no device (silent clock)").to_string(),
                    |p| {
                        if p.silent {
                            crate::localization::text("no device (silent clock)").to_string()
                        } else {
                            let buf = p.device_buffer.map_or_else(|| "default".to_string(), |b| format!("{b} smp"));
                            format!("{} · {} Hz · {} ch · {buf}", p.device_name, p.device_rate, p.device_channels)
                        }
                    },
                );
                ui.label(RichText::new(status).small().color(t.text_dim));
                if ui.small_button(crate::localization::text("Reconnect audio device")).clicked() {
                    app.reconnect_audio();
                }
            });

            ui.add_space(6.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("OK")).fill(t.accent_dark)).clicked() {
                        apply = true;
                    }
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("Cancel"))).clicked() {
                        cancel = true;
                    }
                });
            });
        });

    if refresh {
        audio_systems(ctx, true);
    }
    if apply {
        apply_playback_engine(app, ctx, &draft);
        open = false;
    } else if cancel {
        open = false;
    }

    if open {
        ctx.data_mut(|d| d.insert_temp(draft_id, draft));
    } else {
        ctx.data_mut(|d| {
            d.remove_temp::<PlaybackEngineDraft>(draft_id);
            d.remove_temp::<Arc<Vec<AudioSystem>>>(egui::Id::unique("audio_systems"));
        });
    }
    app.ui.show_playback_engine = open;
}

fn apply_playback_engine(app: &mut SoundApp, ctx: &egui::Context, draft: &PlaybackEngineDraft) {
    let _ = app.run("ui.preference", json!({"key": "pe.ignore_errors", "bool": draft.ignore_errors}));
    let _ = app.run("ui.preference", json!({"key": "pe.dynamic_plugins", "bool": draft.dynamic_plugin_processing}));
    let _ = app.run("ui.preference", json!({"key": "pe.video_engine", "bool": draft.video_engine_enabled}));
    let _ = app.run("ui.preference", json!({"key": "pe.disk_cache_mb", "string": draft.disk_cache_mb.to_string()}));
    if draft.delay_compensation != app.engine.session().edit.delay_compensation {
        let _ = app.run("options.delay_compensation", json!({"value": draft.delay_compensation}));
    }
    if draft.audio != app.ui.audio
        && let Err(e) = app.apply_audio_config(draft.audio.clone())
    {
        app.ui.status = e.clone();
        if draft.audio.buffer_size.is_some_and(|b| b <= 64) {
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("pe_buffer_error"), e));
        }
    }
    // Check physical RAM limit for Disk Cache (matches Pro Tools behavior in video).
    let hide_ram_warn = app.ui.pref_values.bools.get("pe.hide_ram_warning").copied().unwrap_or(false);
    let ram_mb = total_ram_mb();
    if !hide_ram_warn && draft.disk_cache_mb > 0 && draft.disk_cache_mb * 100 >= ram_mb * 75 {
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("pe_ram_warning_mb"), draft.disk_cache_mb));
    }
}

fn ram_warning_modal(app: &mut SoundApp, ctx: &egui::Context) {
    let id = egui::Id::unique("pe_ram_warning_mb");
    let Some(cache_mb) = ctx.data(|d| d.get_temp::<u64>(id)) else { return };
    let mut dont_show = app.ui.pref_values.bools.get("pe.hide_ram_warning").copied().unwrap_or(false);
    let mut dismiss = false;
    let gb = (cache_mb as f64 / 1024.0).round().max(1.0) as u64;

    egui::Window::new(crate::localization::text("Disk Cache Warning"))
        .id(egui::Id::unique("pe_ram_warning_window"))
        .collapsible(false)
        .resizable(false)
        .default_width(440.0)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(crate::localized_format!(
                    "Physical RAM is running low. For better performance, reduce the Disk Cache Size in the Playback Engine or install more RAM. ({gb} GB reserved for Disk Cache.)",
                    gb = gb
                ))
                .color(Tokens::current().meter_yellow),
            );
            ui.add_space(8.0);
            ui.checkbox(&mut dont_show, crate::localization::text("Don't show this again"));
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("OK")).fill(Tokens::current().accent_dark)).clicked() {
                        dismiss = true;
                    }
                });
            });
        });

    if dismiss {
        if dont_show {
            let _ = app.run("ui.preference", json!({"key": "pe.hide_ram_warning", "bool": true}));
        }
        ctx.data_mut(|d| d.remove_temp::<u64>(id));
    }
}

fn buffer_error_modal(app: &mut SoundApp, ctx: &egui::Context) {
    let id = egui::Id::unique("pe_buffer_error");
    let Some(detail) = ctx.data(|d| d.get_temp::<String>(id)) else { return };
    let mut dismiss = false;
    egui::Window::new(crate::localization::text("Audio Processing Error"))
        .id(egui::Id::unique("pe_buffer_error_window"))
        .collapsible(false)
        .resizable(false)
        .default_width(460.0)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(crate::localization::text(
                    "Audio processing could not complete due to CPU load or hardware buffer constraints. Try choosing a larger H/W Buffer Size in the Playback Engine dialog.",
                ))
                .color(Tokens::current().meter_red),
            );
            ui.add_space(4.0);
            ui.label(RichText::new(&detail).small().color(Tokens::current().text_dim));
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("OK")).fill(Tokens::current().accent_dark)).clicked() {
                        dismiss = true;
                    }
                    if ui.button(crate::localization::text("Playback Engine...")).clicked() {
                        app.ui.show_playback_engine = true;
                        dismiss = true;
                    }
                });
            });
        });
    if dismiss {
        ctx.data_mut(|d| d.remove_temp::<String>(id));
    }
}

// ─── 3. Disk Allocation, Peripherals, Video Sync Offset, Click/Countoff, Timecode/Feet ────────

fn disk_allocation(app: &mut SoundApp, ctx: &egui::Context) {
    let mut open = app.ui.show_disk_allocation;
    if !open {
        return;
    }
    let cur = app.engine.execute("setup.disk_allocation", &json!({})).ok();
    let root = cur.as_ref().and_then(|v| v["root"].as_str()).unwrap_or("Audio Files").to_string();
    let tracks: Vec<(u64, String, String)> = cur
        .as_ref()
        .and_then(|v| v["tracks"].as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|row| Some((row["track"].as_u64()?, row["name"].as_str()?.to_string(), row["path"].as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();

    let mut close = false;
    egui::Window::new(crate::localization::text("Disk Allocation"))
        .id(egui::Id::unique("disk_allocation_window"))
        .open(&mut open)
        .default_size(vec2(560.0, 340.0))
        .resizable(true)
        .collapsible(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(crate::localization::text("Root Media Folder:")).strong());
                ui.label(&root);
                if let Some(pick) = &app.services.pick_folder
                    && ui.small_button(crate::localization::text("Browse…")).clicked()
                    && let Some(dir) = pick(std::path::Path::new(&root))
                {
                    let _ = app.run("setup.disk_allocation", json!({"path": dir.to_string_lossy()}));
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                egui::Grid::new("disk_alloc_grid").num_columns(3).spacing([12.0, 4.0]).striped(true).show(ui, |ui| {
                    ui.label(RichText::new(crate::localization::text("Track")).strong());
                    ui.label(RichText::new(crate::localization::text("Record Folder")).strong());
                    ui.label("");
                    ui.end_row();
                    for (tid, name, path) in tracks {
                        ui.label(&name);
                        ui.label(&path);
                        if let Some(pick) = &app.services.pick_folder
                            && ui.small_button(crate::localization::text("Change…")).clicked()
                            && let Some(dir) = pick(std::path::Path::new(&path))
                        {
                            let _ = app.run("setup.disk_allocation", json!({"track": tid, "path": dir.to_string_lossy()}));
                        }
                        ui.end_row();
                    }
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("OK")).fill(Tokens::current().accent_dark)).clicked() {
                        close = true;
                    }
                });
            });
        });
    app.ui.show_disk_allocation = open && !close;
}

fn peripherals_window(app: &mut SoundApp, ctx: &egui::Context) {
    let mut open = app.ui.show_peripherals;
    if !open {
        return;
    }
    let tab_id = egui::Id::unique("peripherals_tab");
    let mut tab: usize = ctx.data(|d| d.get_temp(tab_id)).unwrap_or(0);
    let mut mtc = app.engine.session().edit.flag("peripherals.mtc_enabled");
    let mut mmc = app.engine.session().edit.flag("peripherals.mmc_enabled");
    let mut eucon = app.engine.session().edit.flag("peripherals.eucon_enabled");

    let mut close = false;
    egui::Window::new(crate::localization::text("Peripherals"))
        .id(egui::Id::unique("peripherals_window"))
        .open(&mut open)
        .default_size(vec2(520.0, 320.0))
        .collapsible(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                for (i, lbl) in ["Synchronization", "Machine Control", "MIDI Controllers", "Ethernet Controllers"].iter().enumerate() {
                    if ui.selectable_label(tab == i, crate::localization::text(lbl)).clicked() {
                        tab = i;
                    }
                }
            });
            ui.separator();
            match tab {
                0 => {
                    if ui.checkbox(&mut mtc, crate::localization::text("Enable MIDI Timecode (MTC) Generator")).changed() {
                        let _ = app.run("setup.peripherals", json!({"settings": {"mtc_enabled": mtc}}));
                    }
                }
                1 => {
                    if ui.checkbox(&mut mmc, crate::localization::text("Enable MIDI Machine Control (MMC)")).changed() {
                        let _ = app.run("setup.peripherals", json!({"settings": {"mmc_enabled": mmc}}));
                    }
                }
                2 => {
                    ui.label(crate::localization::text("Configure external HUI / Mackie Control MIDI surfaces."));
                }
                _ => {
                    if ui.checkbox(&mut eucon, crate::localization::text("Enable EUCON / Network Control Surfaces")).changed() {
                        let _ = app.run("setup.peripherals", json!({"settings": {"eucon_enabled": eucon}}));
                    }
                }
            }
            ui.add_space(16.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("OK")).fill(Tokens::current().accent_dark)).clicked() {
                        close = true;
                    }
                });
            });
        });
    ctx.data_mut(|d| d.insert_temp(tab_id, tab));
    app.ui.show_peripherals = open && !close;
}

fn video_sync_offset_window(app: &mut SoundApp, ctx: &egui::Context) {
    let mut open = app.ui.show_video_sync_offset;
    if !open {
        return;
    }
    let sr = app.engine.session().sample_rate;
    let spf = app.engine.session().frame_rate.samples_per_frame(sr).max(1.0);
    let mut frames = app.engine.session().edit.value("video.sync_offset", 0.0) / spf;
    let mut close = false;
    egui::Window::new(crate::localization::text("Video Sync Offset"))
        .id(egui::Id::unique("video_sync_offset_window"))
        .open(&mut open)
        .default_size(vec2(340.0, 140.0))
        .collapsible(false)
        .resizable(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(crate::localization::text("Quarter Frames / Frames Offset:"));
                if ui.add(egui::DragValue::new(&mut frames).range(-1000.0..=1000.0).speed(0.25).suffix(" fr")).changed() {
                    let _ = app.run("setup.video_sync_offset", json!({"frames": frames}));
                }
            });
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("OK")).fill(Tokens::current().accent_dark)).clicked() {
                        close = true;
                    }
                });
            });
        });
    app.ui.show_video_sync_offset = open && !close;
}

fn click_countoff_window(app: &mut SoundApp, ctx: &egui::Context) {
    let mut open = app.ui.show_click_countoff;
    if !open {
        return;
    }
    let ed = &app.engine.session().edit;
    let mut countoff = ed.countoff;
    let mut bars = ed.value("click.countoff_bars", 2.0).clamp(1.0, 16.0) as i32;
    let mut vol_db = ed.value("click.volume_db", -6.0);
    let mut only_rec = ed.flag("click.only_during_record");

    let mut close = false;
    egui::Window::new(crate::localization::text("Click/Countoff Options"))
        .id(egui::Id::unique("click_countoff_window"))
        .open(&mut open)
        .default_size(vec2(360.0, 210.0))
        .collapsible(false)
        .resizable(false)
        .show(ctx, |ui| {
            egui::Grid::new("click_countoff_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label(crate::localization::text("Count Off"));
                if ui.checkbox(&mut countoff, crate::localization::text("Enable")).changed() {
                    let _ = app.run("setup.click_countoff", json!({"countoff": countoff}));
                }
                ui.end_row();
                ui.label(crate::localization::text("Countoff Bars"));
                if ui.add(egui::DragValue::new(&mut bars).range(1..=16)).changed() {
                    let _ = app.run("setup.click_countoff", json!({"countoff_bars": bars}));
                }
                ui.end_row();
                ui.label(crate::localization::text("Click Level"));
                if ui.add(egui::Slider::new(&mut vol_db, -60.0..=12.0).suffix(" dB")).changed() {
                    let _ = app.run("setup.click_countoff", json!({"volume_db": vol_db}));
                }
                ui.end_row();
                ui.label(crate::localization::text("During Record"));
                if ui.checkbox(&mut only_rec, crate::localization::text("Only During Record")).changed() {
                    let _ = app.run("setup.click_countoff", json!({"only_during_record": only_rec}));
                }
                ui.end_row();
            });
            ui.add_space(6.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("OK")).fill(Tokens::current().accent_dark)).clicked() {
                        close = true;
                    }
                });
            });
        });
    app.ui.show_click_countoff = open && !close;
}

fn position_offset_window(app: &mut SoundApp, ctx: &egui::Context) {
    let Some(mode) = app.ui.show_setup_position.clone() else { return };
    let val_id = egui::Id::unique(("setup_pos_val", mode.clone()));
    let mut text: String = ctx.data(|d| d.get_temp(val_id)).unwrap_or_else(|| match mode.as_str() {
        "setup.current_timecode" => {
            let s = app.engine.session();
            s.format_position(s.edit.selection.start.max(0), soundcraft_time::TimeFormat::Timecode)
        }
        "setup.current_feet_frames" => "0+00".into(),
        _ => "0".into(),
    });
    let title = match mode.as_str() {
        "setup.current_timecode" => "Current Timecode Position",
        "setup.current_feet_frames" => "Current Feet+Frames Position",
        _ => "External Timecode Offset",
    };
    let mut open = true;
    let mut apply = false;
    let mut cancel = false;
    egui::Window::new(crate::localization::text(title))
        .id(egui::Id::unique("setup_position_window"))
        .open(&mut open)
        .default_size(vec2(340.0, 130.0))
        .collapsible(false)
        .resizable(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(crate::localization::text(title));
                crate::widgets::named_text_field(
                    ui.add(egui::TextEdit::singleline(&mut text).desired_width(130.0)),
                    crate::localization::text(title),
                );
            });
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("OK")).fill(Tokens::current().accent_dark)).clicked() {
                        apply = true;
                    }
                    if ui.add_sized([80.0, 24.0], egui::Button::new(crate::localization::text("Cancel"))).clicked() {
                        cancel = true;
                    }
                });
            });
        });
    if apply {
        let params = match mode.as_str() {
            "setup.current_timecode" => json!({"timecode": text.trim()}),
            "setup.current_feet_frames" => json!({"feet_frames": text.trim()}),
            _ => json!({"frames": text.trim().parse::<f64>().unwrap_or(0.0)}),
        };
        let _ = app.run(&mode, params);
        open = false;
    } else if cancel {
        open = false;
    }
    if open {
        ctx.data_mut(|d| d.insert_temp(val_id, text));
    } else {
        ctx.data_mut(|d| d.remove_temp::<String>(val_id));
        app.ui.show_setup_position = None;
    }
}

fn section_box(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui)) {
    let t = Tokens::current();
    egui::Frame::new().fill(t.panel_bg2).stroke(Stroke::new(1.0, t.border)).corner_radius(3.0).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
        let avail = ui.available_width();
        if avail.is_finite() {
            ui.set_min_width(avail);
        }
        ui.label(RichText::new(crate::localization::text(title)).font(bold(11.5)));
        ui.add_space(4.0);
        body(ui);
    });
}
