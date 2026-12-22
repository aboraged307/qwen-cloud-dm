//! Native UI isolated behind a renderer trait so the backend can be swapped
//! (the brief's fallback clause for pre-alpha renderers). The default backend
//! is egui (no webview); Arabic text uses the cosmic-text pipeline.

use qdm_core::{DownloadTask, ProviderAccount, RemoteFile};

use crate::i18n::{I18n, Locale};

/// Headless view-model the renderer draws from.
pub struct AppState {
    pub i18n: I18n,
    pub accounts: Vec<ProviderAccount>,
    pub files: Vec<RemoteFile>,
    pub downloads: Vec<DownloadTask>,
}

impl AppState {
    pub fn new(locale: Locale) -> Self {
        Self {
            i18n: I18n::new(locale),
            accounts: Vec::new(),
            files: Vec::new(),
            downloads: Vec::new(),
        }
    }
}

/// A UI renderer backend. `run` blocks until the window closes.
pub trait UiRenderer {
    fn run(self: Box<Self>, state: AppState) -> anyhow::Result<()>;
}

/// egui + eframe backend (native widgets, no webview).
pub struct EguiRenderer;

impl UiRenderer for EguiRenderer {
    fn run(self: Box<Self>, state: AppState) -> anyhow::Result<()> {
        let options = eframe::NativeOptions::default();
        eframe::run_native(
            "qwen-cloud-dm",
            options,
            Box::new(|_cc| Ok(Box::new(QdmApp { state }) as Box<dyn eframe::App>)),
        )
        .map_err(|e| anyhow::anyhow!("UI error: {e}"))
    }
}

struct QdmApp {
    state: AppState,
}

impl eframe::App for QdmApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let rtl = self.state.i18n.is_rtl();
        let layout = if rtl {
            egui::Layout::right_to_left(egui::Align::Center)
        } else {
            egui::Layout::left_to_right(egui::Align::Center)
        };

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.with_layout(layout, |ui| {
                ui.heading(self.state.i18n.t("app_title"));
                ui.separator();
                ui.label(self.state.i18n.t("language"));
                if ui.selectable_label(self.state.i18n.locale() == Locale::En, self.state.i18n.t("english")).clicked() {
                    self.state.i18n.set_locale(Locale::En);
                }
                if ui.selectable_label(self.state.i18n.locale() == Locale::Ar, self.state.i18n.t("arabic")).clicked() {
                    self.state.i18n.set_locale(Locale::Ar);
                }
            });
        });

        egui::SidePanel::left("accounts").show(ctx, |ui| {
            ui.with_layout(layout, |ui| {
                ui.heading(self.state.i18n.t("accounts"));
                for account in &self.state.accounts {
                    ui.label(&account.display_name);
                }
                ui.separator();
                ui.label(self.state.i18n.t("icloud_app_password_hint"));
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.with_layout(layout, |ui| {
                ui.heading(self.state.i18n.t("files"));
                for file in &self.state.files {
                    ui.label(&file.name);
                }
                ui.separator();
                ui.heading(self.state.i18n.t("downloads"));
                for task in &self.state.downloads {
                    ui.label(format!("{} — {:?}", task.remote.name, task.state));
                }
            });
        });
    }
}
