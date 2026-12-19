//! The Lab tab: edit a recorded model call, run it again, compare.
//! The work itself (requests, streaming, saving) is in `lab.rs`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Instant;

use eframe::egui::{self, RichText};

use crate::app::{diff_view, fmt_count, fmt_ms, BAD, GOOD, RUNNING, WARN};
use crate::event::StepEvent;
use crate::lab::{self, Attempt, LabEvent, LabRequest, ModelInfo, Origin, Outcome};
use crate::store::Run;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Reply,
    Compare,
}

struct InFlight {
    events: Receiver<LabEvent>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    /// The request as it was sent, kept for saving: the editor may change meanwhile.
    sent: LabRequest,
}

pub struct LabView {
    ctx: egui::Context,
    base_url: String,
    request: LabRequest,
    origin: Option<Origin>,

    // The settings as edited: a checkbox for "send this at all", and the value.
    set_temperature: bool,
    temperature: f64,
    limit_tokens: bool,
    max_tokens: u64,
    skip_thinking: bool,

    models: Vec<ModelInfo>,
    models_error: Option<String>,
    models_from: Option<String>,
    models_loading: Option<Receiver<(String, Result<Vec<ModelInfo>, String>)>>,

    in_flight: Option<InFlight>,
    reply: String,
    thinking: String,
    result: Option<Result<Outcome, String>>,
    saved: Option<Result<String, String>>,
    pane: Pane,
}

impl LabView {
    pub fn new(ctx: egui::Context) -> Self {
        LabView {
            ctx,
            base_url: lab::base_url_from_env(),
            request: LabRequest { messages: vec![("user".into(), String::new())], ..Default::default() },
            origin: None,
            set_temperature: false,
            temperature: 0.0,
            limit_tokens: false,
            max_tokens: 4096,
            skip_thinking: false,
            models: Vec::new(),
            models_error: None,
            models_from: None,
            models_loading: None,
            in_flight: None,
            reply: String::new(),
            thinking: String::new(),
            result: None,
            saved: None,
            pane: Pane::Reply,
        }
    }

    /// Loads a recorded step into the editor, replacing what was there.
    pub fn open(&mut self, run: &Run, step: &StepEvent) {
        self.stop();
        let (request, origin) = lab::from_step(run, step);
        self.set_temperature = request.temperature.is_some();
        self.temperature = request.temperature.unwrap_or(0.0);
        self.limit_tokens = request.max_tokens.is_some();
        self.max_tokens = request.max_tokens.unwrap_or(4096);
        self.skip_thinking = request.think == Some(false);
        self.request = request;
        self.origin = Some(origin);
        self.reply.clear();
        self.thinking.clear();
        self.result = None;
        self.saved = None;
        self.pane = Pane::Reply;
    }

    pub fn is_running(&self) -> bool {
        self.in_flight.is_some()
    }

    fn stop(&mut self) {
        if let Some(flight) = &self.in_flight {
            flight.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// The request as the editor now has it.
    fn current_request(&self) -> LabRequest {
        LabRequest {
            temperature: self.set_temperature.then_some(self.temperature),
            max_tokens: self.limit_tokens.then_some(self.max_tokens),
            think: self.skip_thinking.then_some(false),
            ..self.request.clone()
        }
    }

    fn refresh_models(&mut self) {
        let (tx, rx) = mpsc::channel();
        let (base_url, ctx) = (self.base_url.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send((base_url.clone(), lab::list_models(&base_url)));
            ctx.request_repaint();
        });
        self.models_loading = Some(rx);
    }

    fn start(&mut self) {
        let request = self.current_request();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (base_url, ctx, sent, flag) = (self.base_url.clone(), self.ctx.clone(), request.clone(), cancel.clone());
        std::thread::spawn(move || {
            lab::send(&base_url, &sent, &flag, |event| {
                let _ = tx.send(event);
                ctx.request_repaint();
            });
        });
        self.in_flight = Some(InFlight { events: rx, cancel, started: Instant::now(), sent: request });
        self.reply.clear();
        self.thinking.clear();
        self.result = None;
        self.saved = None;
    }

    /// Takes in what the background threads have produced since last frame.
    fn receive(&mut self, folder: &Path, hostname: Option<&str>) {
        if let Some(rx) = &self.models_loading {
            if let Ok((from, result)) = rx.try_recv() {
                self.models_loading = None;
                match result {
                    Ok(models) => {
                        // Nothing chosen yet: start with the first model on this machine.
                        if self.request.model.is_empty() {
                            if let Some(local) = models.iter().find(|m| !m.cloud) {
                                self.request.model = local.name.clone();
                            }
                        }
                        self.models = models;
                        self.models_error = None;
                    }
                    Err(error) => self.models_error = Some(error),
                }
                self.models_from = Some(from);
            }
        }

        let Some(flight) = &self.in_flight else { return };
        let mut finished = None;
        for event in flight.events.try_iter() {
            match event {
                LabEvent::Text(text) => self.reply.push_str(&text),
                LabEvent::Thinking(text) => self.thinking.push_str(&text),
                LabEvent::Done(outcome) => finished = Some(Ok(outcome)),
                LabEvent::Failed(message) => finished = Some(Err(message)),
            }
        }
        if let Some(result) = finished {
            let flight = self.in_flight.take().expect("checked above");
            let scratch = Origin { run_title: "from scratch".into(), step_name: "prompt".into(), ..Default::default() };
            let attempt = Attempt {
                request: &flight.sent,
                origin: self.origin.as_ref().unwrap_or(&scratch),
                output: &self.reply,
                result: result.as_ref().map_err(String::as_str),
                host: hostname,
            };
            // Every attempt is kept, so attempts can be compared with each other later.
            self.saved = Some(lab::save_attempt(folder, &attempt).map_err(|e| e.to_string()));
            if result.is_ok() && self.origin.as_ref().is_some_and(|o| o.output.is_some()) {
                self.pane = Pane::Compare;
            }
            self.result = Some(result);
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, folder: &Path, hostname: Option<&str>) {
        self.receive(folder, hostname);
        if self.models_from.as_deref() != Some(self.base_url.as_str()) && self.models_loading.is_none() {
            self.refresh_models();
        }

        // --- Where the request came from ---------------------------------
        match &self.origin {
            Some(origin) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Replaying").weak());
                    ui.label(RichText::new(&origin.step_name).strong());
                    ui.label(RichText::new(format!("from {}", origin.run_title)).weak());
                });
                for caveat in &origin.caveats {
                    ui.label(RichText::new(caveat).color(WARN));
                }
                if origin.exact {
                    ui.label(
                        RichText::new("The whole original request was recorded: run it unchanged to repeat the original call, or edit it first.")
                            .small()
                            .weak(),
                    );
                }
            }
            None => {
                ui.label(
                    RichText::new(
                        "Write a request here, or open a recorded one: in the Live tab, click a model step, then \"Open in Lab\".",
                    )
                    .weak(),
                );
            }
        }
        ui.add_space(4.0);

        ui.columns(2, |columns| {
            self.editor(&mut columns[0]);
            self.reply_side(&mut columns[1]);
        });
    }

    fn editor(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Request").strong());
        egui::ScrollArea::vertical().id_salt("lab_editor").auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("lab_settings").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("Server");
                ui.horizontal(|ui| {
                    let mut address = self.base_url.clone();
                    let edit = ui.add(egui::TextEdit::singleline(&mut address).desired_width(230.0));
                    if edit.changed() {
                        self.base_url = address;
                    }
                    if edit.lost_focus() {
                        self.base_url = lab::normalize_base_url(&self.base_url);
                    }
                    if self.models_loading.is_some() {
                        ui.spinner();
                    } else if ui.small_button("Reload models").clicked() {
                        self.base_url = lab::normalize_base_url(&self.base_url);
                        self.refresh_models();
                    }
                    ui.label(RichText::new("Ollama").weak());
                });
                ui.end_row();

                ui.label("Model");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.request.model).desired_width(230.0).hint_text("model name"));
                    egui::ComboBox::from_id_salt("lab_models").selected_text("Installed").show_ui(ui, |ui| {
                        if self.models.is_empty() {
                            ui.label(RichText::new("No models listed.").weak());
                        }
                        for model in &self.models {
                            let label = if model.cloud { format!("{}  (cloud)", model.name) } else { model.name.clone() };
                            if ui.selectable_label(self.request.model == model.name, label).clicked() {
                                self.request.model = model.name.clone();
                            }
                        }
                    });
                });
                ui.end_row();

                ui.label("Settings");
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.set_temperature, "Temperature");
                    ui.add_enabled(self.set_temperature, egui::DragValue::new(&mut self.temperature).speed(0.02).range(0.0..=2.0).fixed_decimals(2));
                    ui.add_space(8.0);
                    ui.checkbox(&mut self.limit_tokens, "Max reply tokens");
                    ui.add_enabled(self.limit_tokens, egui::DragValue::new(&mut self.max_tokens).speed(16.0).range(1..=200_000));
                    ui.add_space(8.0);
                    ui.checkbox(&mut self.skip_thinking, "Skip thinking")
                        .on_hover_text("Ask a thinking model to answer directly. Leave off for models without a thinking phase.");
                });
                ui.end_row();
            });
            if let Some(error) = &self.models_error {
                ui.label(RichText::new(error).color(BAD));
            }
            if self.models.iter().any(|m| m.cloud && m.name == self.request.model) {
                ui.label(
                    RichText::new("This is a cloud model: the request leaves this computer and may be charged to your Ollama account.")
                        .color(WARN),
                );
            }
            ui.add_space(6.0);

            ui.label(RichText::new("System prompt").small().weak());
            ui.add(
                egui::TextEdit::multiline(&mut self.request.system)
                    .font(egui::TextStyle::Monospace)
                    .desired_rows(6)
                    .desired_width(f32::INFINITY)
                    .hint_text("(none)"),
            );

            let mut remove = None;
            let count = self.request.messages.len();
            for (index, (role, text)) in self.request.messages.iter_mut().enumerate() {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt(("lab_role", index)).selected_text(role.as_str()).width(90.0).show_ui(ui, |ui| {
                        for option in ["user", "assistant"] {
                            ui.selectable_value(role, option.to_string(), option);
                        }
                    });
                    ui.label(RichText::new(format!("message {} of {count}", index + 1)).small().weak());
                    if count > 1 && ui.small_button("Remove").clicked() {
                        remove = Some(index);
                    }
                });
                ui.add(
                    egui::TextEdit::multiline(text)
                        .font(egui::TextStyle::Monospace)
                        .desired_rows(if index + 1 == count { 10 } else { 4 })
                        .desired_width(f32::INFINITY),
                );
            }
            if let Some(index) = remove {
                self.request.messages.remove(index);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.small_button("Add a message").clicked() {
                    // Roles alternate, starting from whatever came last.
                    let next = match self.request.messages.last() {
                        Some((role, _)) if role == "user" => "assistant",
                        _ => "user",
                    };
                    self.request.messages.push((next.to_string(), String::new()));
                }
            });
        });
    }

    fn reply_side(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Reply").strong());
        let request = self.current_request();
        ui.horizontal(|ui| {
            match &self.in_flight {
                Some(flight) => {
                    if ui.button("Stop").clicked() {
                        flight.cancel.store(true, Ordering::Relaxed);
                    }
                    ui.spinner();
                    let waited = flight.started.elapsed().as_secs_f64();
                    ui.label(
                        RichText::new(if self.reply.is_empty() && self.thinking.is_empty() {
                            format!("Waiting for the model… {waited:.0} s")
                        } else if self.reply.is_empty() {
                            format!("Thinking… {waited:.0} s")
                        } else {
                            format!("Writing… {waited:.0} s")
                        })
                        .color(RUNNING),
                    );
                    // Keep the seconds counting while nothing arrives.
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                }
                None => {
                    let problem = request.problem();
                    let run = ui.add_enabled(problem.is_none(), egui::Button::new(RichText::new("Run").strong()));
                    if run.clicked() {
                        self.start();
                    }
                    if let Some(problem) = problem {
                        ui.label(RichText::new(problem).weak());
                    }
                }
            }
            let has_original = self.origin.as_ref().is_some_and(|o| o.output.is_some());
            if has_original && (self.result.is_some() || !self.reply.is_empty()) {
                ui.separator();
                ui.selectable_value(&mut self.pane, Pane::Reply, "Reply");
                ui.selectable_value(&mut self.pane, Pane::Compare, "Compare with original");
            }
        });

        // --- How it went --------------------------------------------------
        match &self.result {
            Some(Ok(outcome)) => {
                ui.horizontal_wrapped(|ui| {
                    let mut facts = vec![fmt_ms(outcome.duration_ms)];
                    facts.extend(outcome.ttft_ms.map(|ms| format!("first token after {}", fmt_ms(ms))));
                    facts.extend(outcome.tokens_per_sec.map(|speed| format!("{speed:.1} tokens/s")));
                    if let (Some(input), Some(output)) = (outcome.input_tokens, outcome.output_tokens) {
                        facts.push(format!("{} tokens in, {} out", fmt_count(input), fmt_count(output)));
                    }
                    facts.extend(outcome.load_s.map(|s| format!("model load {s:.1} s")));
                    ui.label(
                        RichText::new(if outcome.cancelled { "Stopped" } else { "Done" })
                            .color(if outcome.cancelled { WARN } else { GOOD }),
                    );
                    ui.label(facts.join(" · "));
                });
                if outcome.stop_reason.as_deref() == Some("length") {
                    ui.label(RichText::new("The reply hit the token limit and is cut off.").color(WARN));
                }
            }
            Some(Err(message)) => {
                ui.label(RichText::new(message).color(BAD));
            }
            None => {}
        }
        match &self.saved {
            Some(Ok(_)) => {
                ui.label(RichText::new("Saved as a run under \"prompt-lab\" in the run list. Its Compare section pairs it with your previous attempt at this step.").small().weak());
            }
            Some(Err(error)) => {
                ui.label(RichText::new(format!("Could not save this attempt as a run: {error}")).color(WARN));
            }
            None => {}
        }
        ui.separator();

        // --- The reply itself ---------------------------------------------
        let original = self.origin.as_ref().and_then(|o| o.output.as_deref());
        if self.pane == Pane::Compare && original.is_some() && !self.is_running() {
            ui.label(RichText::new("\"Other run\" is the original recorded output; \"this run\" is the new reply.").small().weak());
            diff_view(ui, "lab_diff", original, Some(self.reply.as_str()));
            return;
        }
        if !self.thinking.is_empty() {
            egui::CollapsingHeader::new(format!("Thinking ({} characters)", self.thinking.chars().count()))
                .id_salt("lab_thinking")
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().id_salt("lab_thinking_text").max_height(140.0).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(&self.thinking).monospace().weak()).wrap());
                    });
                });
        }
        egui::ScrollArea::vertical()
            .id_salt("lab_reply")
            .auto_shrink([false, false])
            .stick_to_bottom(self.is_running())
            .show(ui, |ui| {
                if self.reply.is_empty() {
                    let hint = match (&self.in_flight, &self.result, original) {
                        (Some(_), _, _) => "",
                        (None, Some(_), _) => "(no reply text)",
                        (None, None, Some(_)) => "The original output is recorded. Run the request to get a new one to compare.",
                        (None, None, None) => "The reply appears here.",
                    };
                    ui.label(RichText::new(hint).weak());
                } else {
                    ui.add(egui::Label::new(RichText::new(&self.reply).monospace()).wrap());
                }
            });
    }
}
