use crate::app::state::SharedAppState;
use crate::infra::localization::tr;
use crate::project::export::{
    EncoderBackend, ExportCodec, ExportJob, ExportPreset, validate_range,
};
use crate::ui::ui_ext::{col_style, row_end_style, row_style};
use egui::{Context, Ui};
use egui_taffy::{TuiBuilderLogic, tui};
use elegance::{Button, ProgressBar, SegmentedControl, Slider, TextInput};
use std::sync::{Arc, Mutex, mpsc};

fn show_status(ui: &mut Ui, message: &str, is_error: bool) {
    let color = if is_error {
        egui::Color32::from_rgb(0xd9, 0x4f, 0x4f)
    } else {
        egui::Color32::from_rgb(0x4f, 0xd9, 0x7a)
    };
    ui.add(egui::Label::new(egui::RichText::new(message).color(color)).truncate());
}

pub struct ExportDialog {
    pub open: bool,
    presets: Vec<ExportPreset>,
    selected_preset: i32,
    preset_name: String,

    output_path: String,
    codec: i32,
    backend: i32,
    mkv_container: bool,
    average_bitrate_kbps: i32,
    max_bitrate_kbps: i32,
    start_frame: i32,
    end_frame: i32,
    total_frames: i32,

    progress: Arc<Mutex<(i32, i32)>>,
    status_text: String,
    status_is_error: bool,
    active_queue: Option<crate::project::export::RenderQueue>,
    result: Option<mpsc::Receiver<Result<(), String>>>,
}

impl ExportDialog {
    pub fn new() -> Self {
        Self {
            open: false,
            presets: crate::project::export::load_export_presets(),
            selected_preset: -1,
            preset_name: String::new(),
            output_path: String::new(),
            codec: 0,
            backend: 0,
            mkv_container: false,
            average_bitrate_kbps: 8000,
            max_bitrate_kbps: 12000,
            start_frame: 0,
            end_frame: 0,
            total_frames: 0,
            progress: Arc::new(Mutex::new((0, 0))),
            status_text: String::new(),
            status_is_error: false,
            active_queue: None,
            result: None,
        }
    }

    pub fn open(&mut self, state: &SharedAppState) {
        let total_frames = {
            let world_holder = crate::app::state::active_world(state);
            let world = world_holder.lock().unwrap();
            world.total_frames()
        };
        self.total_frames = total_frames;
        self.start_frame = 0;
        self.end_frame = total_frames;
        self.status_text.clear();
        self.presets = crate::project::export::load_export_presets();
        if let Some(first) = self.presets.first() {
            self.selected_preset = 0;
            self.preset_name = first.name.clone();
            self.apply_preset(0);
        } else {
            self.selected_preset = -1;
            self.preset_name.clear();
        }
        self.open = true;
    }

    fn apply_preset(&mut self, index: usize) {
        let Some(preset) = self.presets.get(index) else {
            return;
        };
        self.preset_name = preset.name.clone();
        self.codec = if preset.codec == ExportCodec::H264 {
            0
        } else {
            1
        };
        self.backend = match preset.backend {
            EncoderBackend::GpuVideo => 1,
            EncoderBackend::Gstreamer => 2,
            EncoderBackend::Auto => 0,
        };
        self.average_bitrate_kbps = (preset.average_bitrate / 1000) as i32;
        self.max_bitrate_kbps = (preset.max_bitrate / 1000) as i32;
        self.mkv_container = preset.container_ext.eq_ignore_ascii_case("mkv");
    }

    fn save_preset(&mut self) {
        let name = self.preset_name.trim().to_owned();
        if name.is_empty() {
            return;
        }
        let preset = ExportPreset {
            name: name.clone(),
            codec: if self.codec == 0 {
                ExportCodec::H264
            } else {
                ExportCodec::H265
            },
            backend: match self.backend {
                1 => EncoderBackend::GpuVideo,
                2 => EncoderBackend::Gstreamer,
                _ => EncoderBackend::Auto,
            },
            average_bitrate: self.average_bitrate_kbps.max(0) as u32 * 1000,
            max_bitrate: self.max_bitrate_kbps.max(0) as u32 * 1000,
            container_ext: if self.mkv_container {
                "mkv".into()
            } else {
                "mp4".into()
            },
        };
        if let Some(old) = self.presets.iter_mut().find(|p| p.name == name) {
            *old = preset;
        } else {
            self.presets.push(preset);
        }
        let _ = crate::project::export::save_export_presets(&self.presets);
        self.status_text = t!("プリセットを保存しました");
    }

    fn delete_preset(&mut self) {
        if self.selected_preset < 0 {
            return;
        }
        let index = self.selected_preset as usize;
        if index < self.presets.len() {
            self.presets.remove(index);
        }
        let _ = crate::project::export::save_export_presets(&self.presets);
        self.selected_preset = -1;
        self.preset_name.clear();
        self.status_text = t!("プリセットを削除しました");
    }

    fn pick_output_path(&mut self) {
        let mut picker = rfd::FileDialog::new();
        picker = if self.mkv_container {
            picker.add_filter("Matroska", &["mkv"])
        } else {
            picker.add_filter("MP4", &["mp4"])
        };
        #[cfg(target_os = "macos")]
        {
            picker = picker.set_file_name(if self.mkv_container {
                "export.mkv"
            } else {
                "export.mp4"
            });
        }
        if let Some(path) = picker.save_file() {
            self.output_path = path.to_string_lossy().into_owned();
        }
    }

    fn start_export(&mut self, state: &SharedAppState) {
        if self.output_path.trim().is_empty() || self.result.is_some() {
            return;
        }
        if let Err(message) = validate_range(self.start_frame, self.end_frame, self.total_frames) {
            self.status_is_error = true;
            self.status_text = message;
            return;
        }

        *self.progress.lock().unwrap() = (0, self.end_frame - self.start_frame + 1);
        let progress = self.progress.clone();
        let job = ExportJob {
            output_path: self.output_path.clone().into(),
            codec: if self.codec == 0 {
                ExportCodec::H264
            } else {
                ExportCodec::H265
            },
            backend: match self.backend {
                1 => EncoderBackend::GpuVideo,
                2 => EncoderBackend::Gstreamer,
                _ => EncoderBackend::Auto,
            },
            average_bitrate: self.average_bitrate_kbps as u32 * 1000,
            max_bitrate: self.max_bitrate_kbps as u32 * 1000,
            start_frame: self.start_frame,
            end_frame: self.end_frame,
            progress: Some(Box::new(move |current, total| {
                *progress.lock().unwrap() = (current, total);
            })),
            cancel: None,
        };

        self.status_is_error = false;
        self.status_text.clear();

        let project_dir = {
            let s = state.lock().unwrap();
            s.sessions[s.active].meta.dir.clone()
        };
        let queue = {
            let s = state.lock().unwrap();
            s.render_queue.clone()
        };
        self.result = Some(queue.enqueue(job, project_dir));
        queue.start(state.clone());
        let pending = queue.pending_count();
        self.active_queue = Some(queue);
        self.status_text = format!("{}({pending}件待機中)", t!("レンダーキューに追加しました"));
    }

    pub fn show(&mut self, ctx: &Context, ui: &mut Ui, state: &SharedAppState) {
        if !self.open {
            return;
        }

        if let Some(receiver) = &self.result {
            let outcome = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("書き出し処理が中断されました。".into()))
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    None
                }
            };
            if let Some(result) = outcome {
                self.status_is_error = result.is_err();
                self.status_text = match result {
                    Ok(()) => "書き出しが完了しました。".into(),
                    Err(error) => format!("書き出しを完了できませんでした。{error}"),
                };
                self.result = None;
                self.active_queue = None;
            }
        }
        let (progress_current, progress_total) = *self.progress.lock().unwrap();
        let queue_running = self.result.is_some();

        let mut close_requested = false;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.label(t!("書き出しプリセット"));
            tui(ui, ui.id().with("preset_row"))
                .style(row_style(8.0))
                .show(|tui| {
                    tui.ui(|ui| {
                        let current = self
                            .presets
                            .get(self.selected_preset.max(0) as usize)
                            .map(|p| p.name.clone())
                            .unwrap_or_else(|| t!("(未選択)"));
                        if ui.add(Button::new(&current)).clicked() && !self.presets.is_empty() {
                            let next =
                                (self.selected_preset + 1).rem_euclid(self.presets.len() as i32);
                            self.selected_preset = next;
                            self.apply_preset(next as usize);
                        }
                    });
                    tui.ui(|ui| {
                        if ui.add(Button::new(t!("保存"))).clicked() {
                            self.save_preset();
                        }
                    });
                    tui.ui(|ui| {
                        ui.add_enabled(self.selected_preset >= 0, Button::new(tr("削除")))
                            .clicked()
                            .then(|| self.delete_preset());
                    });
                });
            ui.add(TextInput::new(&mut self.preset_name));

            ui.label(t!("出力ファイル"));
            ui.horizontal(|ui| {
                #[cfg(target_os = "macos")]
                {
                    let hint = t!("出力ファイルパス");
                    ui.add(
                        TextInput::new(&mut self.output_path)
                            .hint(hint.as_str())
                            .desired_width(ui.available_width() - 80.0),
                    );
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let display = if self.output_path.is_empty() {
                        t!("未選択")
                    } else {
                        self.output_path.clone()
                    };
                    ui.label(display);
                }
                ui.add_enabled(!queue_running, Button::new(tr("選択...")))
                    .clicked()
                    .then(|| self.pick_output_path());
            });

            ui.label(t!("映像コーデック"));
            {
                let mut codec_idx = self.codec.max(0) as usize;
                if ui
                    .add(SegmentedControl::new(&mut codec_idx, ["H.264", "H.265"]))
                    .changed()
                {
                    self.codec = codec_idx as i32;
                }
            }

            ui.label(t!("エンコーダー"));
            {
                let mut backend_idx = self.backend.max(0) as usize;
                if ui
                    .add(SegmentedControl::new(
                        &mut backend_idx,
                        [t!("自動(HW優先)"), t!("GPU HW固定"), t!("ソフトウェア")],
                    ))
                    .changed()
                {
                    self.backend = backend_idx as i32;
                }
            }

            ui.label(t!("コンテナ"));
            {
                let mut container_idx: usize = if self.mkv_container { 1 } else { 0 };
                if ui
                    .add(SegmentedControl::new(
                        &mut container_idx,
                        ["MP4 + AAC", "MKV + Opus"],
                    ))
                    .changed()
                {
                    self.mkv_container = container_idx == 1;
                }
            }

            tui(ui, ui.id().with("bitrate_row"))
                .style(row_style(16.0))
                .show(|tui| {
                    tui.style(col_style(2.0)).add(|tui| {
                        tui.ui(|ui| {
                            ui.label(t!("平均ビットレート(kbps)"));
                        });
                        tui.ui(|ui| {
                            ui.add(Slider::new(&mut self.average_bitrate_kbps, 500..=200_000));
                        });
                    });
                    tui.style(col_style(2.0)).add(|tui| {
                        tui.ui(|ui| {
                            ui.label(t!("最大ビットレート(kbps)"));
                        });
                        tui.ui(|ui| {
                            ui.add(Slider::new(&mut self.max_bitrate_kbps, 500..=200_000));
                        });
                    });
                });

            let end_max = self.total_frames.max(0);
            tui(ui, ui.id().with("frame_range_row"))
                .style(row_style(16.0))
                .show(|tui| {
                    tui.style(col_style(2.0)).add(|tui| {
                        tui.ui(|ui| {
                            ui.label(t!("開始フレーム"));
                        });
                        tui.ui(|ui| {
                            ui.add(Slider::new(&mut self.start_frame, 0..=end_max));
                        });
                    });
                    tui.style(col_style(2.0)).add(|tui| {
                        tui.ui(|ui| {
                            ui.label(t!("終了フレーム"));
                        });
                        tui.ui(|ui| {
                            ui.add(Slider::new(&mut self.end_frame, 0..=end_max));
                        });
                    });
                });

            let range = validate_range(self.start_frame, self.end_frame, self.total_frames);
            if queue_running && progress_current > 0 {
                ui.label(
                    t!("書き出し中: {progress_current} / {progress_total}")
                        .replace("{progress_current}", &progress_current.to_string())
                        .replace("{progress_total}", &progress_total.to_string()),
                );
                let fraction = if progress_total > 0 {
                    progress_current as f32 / progress_total as f32
                } else {
                    0.0
                };
                ui.add(ProgressBar::new(fraction));
            } else if !queue_running && let Err(message) = &range {
                show_status(ui, message, true);
            } else if !self.status_text.is_empty() {
                show_status(ui, &self.status_text, self.status_is_error);
            }

            ui.separator();
            let actions_row_width = ui.available_width();
            tui(ui, ui.id().with("export_actions_row"))
                .style(row_end_style(8.0, actions_row_width))
                .show(|tui| {
                    tui.ui(|ui| {
                        let close_label = if queue_running {
                            t!("中止")
                        } else {
                            t!("閉じる")
                        };
                        if ui.add(Button::new(close_label).outline()).clicked() {
                            if queue_running {
                                if let Some(queue) = &self.active_queue {
                                    queue.cancel_current();
                                }
                            } else {
                                close_requested = true;
                            }
                        }
                    });
                    tui.ui(|ui| {
                        let start_enabled =
                            !queue_running && range.is_ok() && !self.output_path.trim().is_empty();
                        if ui
                            .add_enabled(start_enabled, Button::new(tr("書き出し")))
                            .clicked()
                        {
                            self.start_export(state);
                        }
                    });
                });
        });
        self.open = !close_requested;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_encoder_error_keeps_export_actions_in_view() {
        let message = format!(
            "書き出しを完了できませんでした。avio_open 失敗: {}",
            "a".repeat(1024)
        );
        let _ = Context::default().run_ui(egui::RawInput::default(), |ui| {
            ui.set_max_width(400.0);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            let before = ui.available_width();
            show_status(ui, &message, true);
            assert!(ui.min_rect().width() <= before);
            assert_eq!(ui.available_width(), before);
        });
    }
}
