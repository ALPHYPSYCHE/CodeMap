#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod analyze;
use eframe::egui;
use std::{path::PathBuf, sync::{atomic::{AtomicU32, Ordering::Relaxed}, mpsc, Arc}};

#[derive(Default)]
struct App {
    folder: Option<PathBuf>,
    source: bool,
    status: String,
    job: Option<mpsc::Receiver<String>>,
    progress: Arc<AtomicU32>,
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(rx) = &self.job {
            match rx.try_recv() {
                Ok(msg) => { self.status = msg; self.job = None; }
                Err(mpsc::TryRecvError::Disconnected) => { self.status = "Analysis crashed".into(); self.job = None; }
                Err(_) => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
            }
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("CodeMap: project context for AI");
            ui.add_space(10.0);
            let idle = self.job.is_none();
            if ui.add_enabled(idle, egui::Button::new("Select project folder...")).clicked() {
                if let Some(p) = rfd::FileDialog::new().pick_folder() { self.folder = Some(p); }
            }
            if let Some(f) = &self.folder { ui.monospace(f.display().to_string()); }
            ui.checkbox(&mut self.source, "Include function source code (bigger file)");
            if ui.add_enabled(idle && self.folder.is_some(), egui::Button::new("Analyze and export TXT")).clicked() {
                let out = rfd::FileDialog::new().set_file_name("project_context.txt").save_file();
                if let (Some(out), Some(root)) = (out, self.folder.clone()) {
                    let (tx, rx) = mpsc::channel();
                    let source = self.source;
                    self.progress = Arc::new(AtomicU32::new(0));
                    let progress = self.progress.clone();
                    std::thread::spawn(move || {
                        let text = analyze::run(&root, source, &out, &progress);
                        let msg = match std::fs::write(&out, &text) {
                            Ok(_) => {
                                progress.store(100, Relaxed);
                                format!("DONE! Saved {} ({} KB)", out.display(), text.len() / 1024)
                            }
                            Err(e) => format!("Write failed: {e}"),
                        };
                        let _ = tx.send(msg);
                    });
                    self.job = Some(rx);
                    self.status = "Analyzing...".into();
                }
            }
            ui.add_space(10.0);
            if self.job.is_some() || self.status.starts_with("DONE") {
                let p = self.progress.load(Relaxed);
                ui.add(egui::ProgressBar::new(p as f32 / 100.0).text(format!("{p}%")));
            }
            ui.label(&self.status);
        });
    }
}

fn main() -> eframe::Result {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([560.0, 300.0]),
        ..Default::default()
    };
    eframe::run_native("CodeMap", opts, Box::new(|_| Ok(Box::<App>::default())))
}
