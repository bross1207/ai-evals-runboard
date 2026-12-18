//! The egui user interface: run list on the left, and for the selected run
//! either the Live view (timeline, steps, charts, log) or the Evals view
//! (summary, comparison against a baseline run, case table).

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use egui_plot::{Line, Plot, PlotPoints, Points};

use crate::event::{RunType, StepType};
use crate::store::{self, CaseRow, Change, Run, Status, Store};
use crate::watcher::{Update, Watcher};

const GOOD: Color32 = Color32::from_rgb(110, 200, 120);
const BAD: Color32 = Color32::from_rgb(235, 90, 80);
const WARN: Color32 = Color32::from_rgb(240, 180, 60);
const RUNNING: Color32 = Color32::from_rgb(90, 170, 250);

fn step_color(step_type: StepType) -> Color32 {
    match step_type {
        StepType::Llm => Color32::from_rgb(90, 160, 245),
        StepType::Tool => Color32::from_rgb(110, 200, 130),
        StepType::Retrieval => Color32::from_rgb(190, 140, 235),
        StepType::Other => Color32::from_rgb(160, 160, 170),
    }
}

fn status_color(status: Status) -> Color32 {
    match status {
        Status::Running => RUNNING,
        Status::Ok => GOOD,
        Status::Error => BAD,
        Status::Cancelled => WARN,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Live,
    Evals,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveSection {
    Steps,
    Charts,
    Log,
}

struct LiveState {
    section: LiveSection,
    selected_step: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Show {
    All,
    Failures,
    Regressions,
    Improvements,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortBy {
    FileOrder,
    Case,
    Result,
    Score,
    Delta,
    Duration,
}

struct EvalState {
    baseline: Option<String>,
    filter: String,
    show: Show,
    sort: SortBy,
    ascending: bool,
    selected_case: Option<String>,
}

pub struct RunboardApp {
    folder: PathBuf,
    store: Store,
    updates: Receiver<Update>,
    _watcher: Watcher,
    folder_error: Option<String>,
    ctx: egui::Context,

    selected: Option<String>,
    follow_latest: bool,
    run_filter: String,
    tab: Tab,
    live: LiveState,
    evals: EvalState,
}

impl RunboardApp {
    pub fn new(cc: &eframe::CreationContext<'_>, folder: PathBuf) -> Self {
        let ctx = cc.egui_ctx.clone();
        let (updates, watcher) = start_watcher(&folder, &ctx);
        RunboardApp {
            folder,
            store: Store::default(),
            updates,
            _watcher: watcher,
            folder_error: None,
            ctx,
            selected: None,
            follow_latest: true,
            run_filter: String::new(),
            tab: Tab::Live,
            live: LiveState { section: LiveSection::Steps, selected_step: None },
            evals: EvalState {
                baseline: None,
                filter: String::new(),
                show: Show::All,
                sort: SortBy::FileOrder,
                ascending: true,
                selected_case: None,
            },
        }
    }

    /// Switches to another folder: new watcher, empty store.
    fn open_folder(&mut self, folder: PathBuf) {
        let (updates, watcher) = start_watcher(&folder, &self.ctx);
        self.folder = folder;
        self.updates = updates;
        self._watcher = watcher; // dropping the old one stops its thread
        self.store = Store::default();
        self.folder_error = None;
        self.selected = None;
    }

    /// Applies everything the watcher has sent since the last frame.
    fn receive(&mut self) {
        let runs_before = self.store.runs.len();
        let pending: Vec<Update> = self.updates.try_iter().collect();
        for update in pending {
            match update {
                Update::Events { events, bad_lines } => {
                    self.folder_error = None;
                    self.store.bad_lines += bad_lines;
                    for event in events {
                        self.store.apply(event);
                    }
                }
                Update::Reset { run } => {
                    self.store.runs.remove(&run);
                }
                Update::FolderError(message) => self.folder_error = Some(message),
            }
        }

        let new_run_arrived = self.store.runs.len() > runs_before;
        let selection_gone = self
            .selected
            .as_ref()
            .is_some_and(|id| !self.store.runs.contains_key(id));
        if selection_gone {
            self.selected = None;
        }
        if self.selected.is_none() || (self.follow_latest && new_run_arrived) {
            let newest = self.store.newest_first().first().map(|run| run.id.clone());
            if let Some(id) = newest {
                self.select(id);
            }
        }
    }

    fn select(&mut self, id: String) {
        if self.selected.as_ref() == Some(&id) {
            return;
        }
        let Some(run) = self.store.runs.get(&id) else { return };
        self.tab = match run.run_type() {
            RunType::Agent => Tab::Live,
            RunType::Eval => Tab::Evals,
        };
        self.live.selected_step = None;
        self.evals.selected_case = None;
        self.evals.baseline = default_baseline(&self.store, run);
        self.selected = Some(id);
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Runboard");
            ui.separator();
            if ui.button("Open folder…").clicked() {
                if let Some(folder) = rfd::FileDialog::new()
                    .set_title("Folder of run files")
                    .set_directory(&self.folder)
                    .pick_folder()
                {
                    self.open_folder(folder);
                }
            }
            ui.label(RichText::new(self.folder.display().to_string()).monospace().weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.store.bad_lines > 0 {
                    ui.label(
                        RichText::new(format!("{} unreadable lines skipped", self.store.bad_lines))
                            .color(WARN),
                    );
                }
                ui.label(RichText::new(format!("{} runs", self.store.runs.len())).weak());
            });
        });
        if let Some(error) = &self.folder_error {
            ui.label(RichText::new(error).color(BAD));
        }
    }

    fn run_list(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.run_filter)
                .hint_text("Filter runs")
                .desired_width(f32::INFINITY),
        );
        ui.checkbox(&mut self.follow_latest, "Jump to new runs");
        ui.separator();

        let needle = self.run_filter.trim().to_lowercase();
        let mut clicked: Option<String> = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let runs = self.store.newest_first();
            if runs.is_empty() {
                ui.label(RichText::new("No runs in this folder yet.").weak());
            }
            for run in runs {
                let haystack =
                    format!("{} {} {}", run.display_title(), run.solution, run.id).to_lowercase();
                if !needle.is_empty() && !haystack.contains(&needle) {
                    continue;
                }
                let status = run.status();
                let selected = self.selected.as_deref() == Some(run.id.as_str());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("●").color(status_color(status)));
                    if ui.selectable_label(selected, run.display_title()).clicked() {
                        clicked = Some(run.id.clone());
                    }
                });
                let kind = match run.run_type() {
                    RunType::Agent => "live",
                    RunType::Eval => "eval",
                };
                ui.label(
                    RichText::new(format!(
                        "      {} · {kind} · {} · {}",
                        run.solution,
                        status.label(),
                        local_time(run.started)
                    ))
                    .small()
                    .weak(),
                );
                ui.add_space(4.0);
            }
        });
        if let Some(id) = clicked {
            self.select(id);
        }
    }

    fn run_view(&mut self, ui: &mut egui::Ui) {
        let Some(run) = self.selected.as_ref().and_then(|id| self.store.runs.get(id)) else {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(
                        "Waiting for runs.\n\nPoint a program at this folder using the event \
                         format in SPEC.md, or open a folder that already has .jsonl run files.",
                    )
                    .weak(),
                );
            });
            return;
        };

        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Live, "Live");
            ui.selectable_value(&mut self.tab, Tab::Evals, "Evals");
            ui.separator();
            ui.label(RichText::new(run.display_title()).strong());
            let status = run.status();
            ui.label(RichText::new(status.label()).color(status_color(status)));
            ui.label(RichText::new(&run.solution).weak());
            for key in ["model", "dataset"] {
                if let Some(value) = run.attrs.get(key) {
                    ui.label(RichText::new(format!("{key}: {value}")).weak());
                }
            }
        });
        if let Some(error) = run.ended.as_ref().and_then(|end| end.error.as_ref()) {
            ui.label(RichText::new(error).color(BAD));
        }
        ui.separator();

        match self.tab {
            Tab::Live => live_view(ui, run, &mut self.live),
            Tab::Evals => eval_view(ui, run, &self.store, &mut self.evals),
        }
    }
}

impl eframe::App for RunboardApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.receive();

        // Keep the elapsed-time readout and timeline moving for live runs.
        let watching_live_run = self
            .selected
            .as_ref()
            .and_then(|id| self.store.runs.get(id))
            .is_some_and(|run| run.status() == Status::Running);
        if watching_live_run {
            self.ctx.request_repaint_after(Duration::from_millis(250));
        }

        egui::Panel::top("top_bar").show(ui, |ui| self.top_bar(ui));
        egui::Panel::left("runs")
            .resizable(true)
            .default_size(270.0)
            .show(ui, |ui| self.run_list(ui));
        egui::CentralPanel::default().show(ui, |ui| self.run_view(ui));
    }
}

fn start_watcher(folder: &std::path::Path, ctx: &egui::Context) -> (Receiver<Update>, Watcher) {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    let watcher = Watcher::spawn(folder.to_path_buf(), tx, move || ctx.request_repaint());
    (rx, watcher)
}

/// The most recent earlier eval run of the same solution, preferring one
/// with the same dataset.
fn default_baseline(store: &Store, run: &Run) -> Option<String> {
    if run.run_type() != RunType::Eval {
        return None;
    }
    let dataset = run.attrs.get("dataset");
    let earlier: Vec<&Run> = store
        .newest_first()
        .into_iter()
        .filter(|other| {
            other.id != run.id
                && other.run_type() == RunType::Eval
                && other.solution == run.solution
                && other.started <= run.started
        })
        .collect();
    earlier
        .iter()
        .find(|other| dataset.is_some() && other.attrs.get("dataset") == dataset)
        .or(earlier.first())
        .map(|other| other.id.clone())
}

// ---------------------------------------------------------------------------
// Live view
// ---------------------------------------------------------------------------

fn live_view(ui: &mut egui::Ui, run: &Run, state: &mut LiveState) {
    let now = Utc::now();
    let elapsed = run.elapsed_s(now);

    ui.horizontal_wrapped(|ui| {
        stat(ui, "Elapsed", &fmt_secs(elapsed), None);
        stat(ui, "Steps", &run.steps.len().to_string(), None);
        let errors = run.totals.errors;
        stat(ui, "Errors", &errors.to_string(), (errors > 0).then_some(BAD));
        stat(ui, "Tokens in", &fmt_count(run.totals.input_tokens), None);
        stat(ui, "Tokens out", &fmt_count(run.totals.output_tokens), None);
        stat(ui, "Cost", &fmt_cost(run.totals.cost_usd), None);
        stat(ui, "Started", &local_time(run.started), None);
    });
    ui.add_space(4.0);

    timeline(ui, run, state, elapsed);

    for open in &run.open_steps {
        ui.label(
            RichText::new(format!(
                "In progress: {} ({}) for {}",
                open.name,
                open.step_type.label(),
                fmt_secs((elapsed - open.start_s).max(0.0))
            ))
            .color(RUNNING),
        );
    }
    ui.add_space(4.0);

    ui.horizontal(|ui| {
        ui.selectable_value(&mut state.section, LiveSection::Steps, "Steps");
        ui.selectable_value(
            &mut state.section,
            LiveSection::Charts,
            format!("Charts ({})", run.metrics.len() + 2),
        );
        ui.selectable_value(
            &mut state.section,
            LiveSection::Log,
            format!("Log ({})", run.logs.len()),
        );
    });
    ui.separator();

    match state.section {
        LiveSection::Steps => steps_section(ui, run, state),
        LiveSection::Charts => charts_section(ui, run),
        LiveSection::Log => log_section(ui, run),
    }
}

/// A small "label over value" readout.
fn stat(ui: &mut egui::Ui, label: &str, value: &str, color: Option<Color32>) {
    ui.vertical(|ui| {
        ui.label(RichText::new(label).small().weak());
        let text = RichText::new(value).size(18.0);
        ui.label(match color {
            Some(color) => text.color(color),
            None => text,
        });
    });
    ui.add_space(18.0);
}

/// One lane per step type, a bar per step, drawn directly with the painter.
fn timeline(ui: &mut egui::Ui, run: &Run, state: &mut LiveState, elapsed: f64) {
    const LANE_HEIGHT: f32 = 20.0;
    const LABEL_WIDTH: f32 = 70.0;
    const AXIS_HEIGHT: f32 = 16.0;

    let height = LANE_HEIGHT * StepType::ALL.len() as f32 + AXIS_HEIGHT;
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::click());
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    painter.rect_filled(rect, 4.0, visuals.extreme_bg_color);

    let span = elapsed.max(1.0);
    let left = rect.left() + LABEL_WIDTH;
    let width = (rect.right() - 6.0 - left).max(1.0);
    let x_at = |seconds: f64| left + (seconds / span).clamp(0.0, 1.0) as f32 * width;
    let lane_top = |step_type: StepType| {
        let lane = StepType::ALL.iter().position(|t| *t == step_type).unwrap_or(0);
        rect.top() + lane as f32 * LANE_HEIGHT
    };
    let bar = |step_type: StepType, start: f64, end: f64| {
        let top = lane_top(step_type);
        let x0 = x_at(start);
        egui::Rect::from_min_max(
            egui::pos2(x0, top + 3.0),
            egui::pos2(x_at(end).max(x0 + 2.0), top + LANE_HEIGHT - 3.0),
        )
    };

    let font = egui::FontId::proportional(11.0);
    for step_type in StepType::ALL {
        painter.text(
            egui::pos2(rect.left() + 6.0, lane_top(step_type) + LANE_HEIGHT / 2.0),
            egui::Align2::LEFT_CENTER,
            step_type.label(),
            font.clone(),
            step_color(step_type),
        );
    }

    let pointer = response.hover_pos();
    let mut hovered: Option<usize> = None;
    for (index, step) in run.steps.iter().enumerate() {
        let shape = bar(step.event.step_type, step.start_s, step.end_s);
        let color = if step.event.ok { step_color(step.event.step_type) } else { BAD };
        painter.rect_filled(shape, 2.0, color);
        if state.selected_step == Some(index) {
            painter.rect_filled(shape.shrink(2.0), 1.0, Color32::WHITE.gamma_multiply(0.55));
        }
        if pointer.is_some_and(|p| shape.expand(1.0).contains(p)) {
            hovered = Some(index);
        }
    }
    for open in &run.open_steps {
        let shape = bar(open.step_type, open.start_s, elapsed);
        painter.rect_filled(shape, 2.0, step_color(open.step_type).gamma_multiply(0.4));
    }

    let axis_y = rect.bottom() - AXIS_HEIGHT / 2.0;
    let axis_color = visuals.weak_text_color();
    painter.text(egui::pos2(left, axis_y), egui::Align2::LEFT_CENTER, "0", font.clone(), axis_color);
    painter.text(
        egui::pos2(left + width, axis_y),
        egui::Align2::RIGHT_CENTER,
        fmt_secs(span),
        font,
        axis_color,
    );

    if let Some(index) = hovered {
        let step = &run.steps[index];
        if response.clicked() {
            state.selected_step = Some(index);
            state.section = LiveSection::Steps;
        }
        response.on_hover_text_at_pointer(format!(
            "{} ({})\n{} · started at {}{}",
            step.event.name,
            step.event.step_type.label(),
            fmt_ms(step.event.duration_ms),
            fmt_secs(step.start_s),
            if step.event.ok { "" } else { "\nfailed" },
        ));
    }
}

fn steps_section(ui: &mut egui::Ui, run: &Run, state: &mut LiveState) {
    if run.steps.is_empty() {
        ui.label(RichText::new("No finished steps yet.").weak());
        return;
    }

    if let Some(step) = state.selected_step.and_then(|i| run.steps.get(i)) {
        egui::Panel::bottom("step_detail")
            .resizable(true)
            .default_size(210.0)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&step.event.name).strong());
                    ui.label(
                        RichText::new(step.event.step_type.label())
                            .color(step_color(step.event.step_type)),
                    );
                    ui.label(fmt_ms(step.event.duration_ms));
                    for (name, value) in &step.event.metrics {
                        ui.label(RichText::new(format!("{name}: {}", fmt_number(*value))).weak());
                    }
                });
                if let Some(error) = &step.event.error {
                    ui.label(RichText::new(error).color(BAD));
                }
                text_columns(
                    ui,
                    "step_text",
                    &[("Input", step.event.input.as_deref()), ("Output", step.event.output.as_deref())],
                );
            });
    }

    let text_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
    TableBuilder::new(ui)
        .striped(true)
        .sense(egui::Sense::click())
        .column(Column::exact(64.0))
        .column(Column::exact(70.0))
        .column(Column::initial(220.0).at_least(100.0).clip(true).resizable(true))
        .column(Column::exact(80.0))
        .column(Column::exact(110.0))
        .column(Column::remainder().clip(true))
        .header(22.0, |mut header| {
            for title in ["Start", "Type", "Name", "Duration", "Tokens in/out", "Result"] {
                header.col(|ui| {
                    ui.strong(title);
                });
            }
        })
        .body(|body| {
            body.rows(text_height, run.steps.len(), |mut row| {
                let index = row.index();
                let step = &run.steps[index];
                row.set_selected(state.selected_step == Some(index));
                row.col(|ui| {
                    ui.label(fmt_secs(step.start_s));
                });
                row.col(|ui| {
                    ui.label(
                        RichText::new(step.event.step_type.label())
                            .color(step_color(step.event.step_type)),
                    );
                });
                row.col(|ui| {
                    ui.label(&step.event.name);
                });
                row.col(|ui| {
                    ui.label(fmt_ms(step.event.duration_ms));
                });
                row.col(|ui| {
                    let tokens_in = step.event.metrics.get("input_tokens");
                    let tokens_out = step.event.metrics.get("output_tokens");
                    if tokens_in.is_some() || tokens_out.is_some() {
                        ui.label(format!(
                            "{} / {}",
                            fmt_count(tokens_in.copied().unwrap_or(0.0)),
                            fmt_count(tokens_out.copied().unwrap_or(0.0))
                        ));
                    }
                });
                row.col(|ui| {
                    if step.event.ok {
                        ui.label(RichText::new("ok").color(GOOD));
                    } else {
                        let message = step.event.error.as_deref().unwrap_or("error");
                        ui.label(RichText::new(one_line(message, 120)).color(BAD));
                    }
                });
                if row.response().clicked() {
                    state.selected_step = Some(index);
                }
            });
        });
}

fn charts_section(ui: &mut egui::Ui, run: &Run) {
    // Two charts every run gets for free, then one per emitted metric.
    let durations: Vec<[f64; 2]> =
        run.steps.iter().map(|s| [s.end_s, s.event.duration_ms]).collect();
    let mut running_total = 0.0;
    let tokens: Vec<[f64; 2]> = run
        .steps
        .iter()
        .map(|s| {
            running_total += s.event.metrics.get("input_tokens").copied().unwrap_or(0.0)
                + s.event.metrics.get("output_tokens").copied().unwrap_or(0.0);
            [s.end_s, running_total]
        })
        .collect();

    // (title, color, points, draw as separate dots instead of a line)
    let mut charts: Vec<(&str, Color32, &[[f64; 2]], bool)> = vec![
        ("Step duration (ms)", Color32::from_rgb(240, 180, 60), &durations, true),
        ("Total tokens so far", Color32::from_rgb(90, 160, 245), &tokens, false),
    ];
    let palette = [
        Color32::from_rgb(110, 200, 130),
        Color32::from_rgb(190, 140, 235),
        Color32::from_rgb(235, 120, 90),
        Color32::from_rgb(80, 200, 210),
    ];
    for (index, (name, points)) in run.metrics.iter().enumerate() {
        charts.push((name.as_str(), palette[index % palette.len()], points, false));
    }

    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let column_width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
        for pair in charts.chunks(2) {
            ui.horizontal(|ui| {
                for (name, color, points, as_dots) in pair {
                    ui.vertical(|ui| {
                        ui.set_width(column_width);
                        ui.label(RichText::new(*name).color(*color).strong());
                        Plot::new(("chart", *name))
                            .height(170.0)
                            .width(column_width)
                            .include_y(0.0)
                            .allow_scroll(false)
                            .allow_zoom(false)
                            .allow_drag(false)
                            .allow_boxed_zoom(false)
                            .x_axis_label("seconds into run")
                            .show(ui, |plot_ui| {
                                let data = PlotPoints::from(points.to_vec());
                                if *as_dots {
                                    // Durations of unrelated steps: joining
                                    // them with a line would suggest a trend.
                                    plot_ui.points(Points::new(*name, data).color(*color).radius(3.0));
                                } else {
                                    plot_ui.line(Line::new(*name, data).color(*color).width(1.5));
                                }
                            });
                    });
                }
            });
            ui.add_space(8.0);
        }
    });
}

fn log_section(ui: &mut egui::Ui, run: &Run) {
    if run.logs.is_empty() {
        ui.label(RichText::new("No log lines.").weak());
        return;
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            for line in &run.logs {
                let color = match line.level.as_str() {
                    "error" => BAD,
                    "warn" => WARN,
                    "debug" => ui.visuals().weak_text_color(),
                    _ => ui.visuals().text_color(),
                };
                ui.label(
                    RichText::new(format!(
                        "{:>8}  {:<5}  {}",
                        fmt_secs(line.at_s),
                        line.level,
                        line.message
                    ))
                    .monospace()
                    .color(color),
                );
            }
        });
}

// ---------------------------------------------------------------------------
// Evals view
// ---------------------------------------------------------------------------

fn eval_view(ui: &mut egui::Ui, run: &Run, store: &Store, state: &mut EvalState) {
    if run.cases.is_empty() {
        ui.label(RichText::new("This run has no eval cases.").weak());
        return;
    }

    // Baseline picker.
    let candidates: Vec<&Run> = store
        .newest_first()
        .into_iter()
        .filter(|other| other.id != run.id && other.run_type() == RunType::Eval)
        .collect();
    if state
        .baseline
        .as_ref()
        .is_some_and(|id| !candidates.iter().any(|c| &c.id == id))
    {
        state.baseline = None;
    }
    let describe = |other: &Run| {
        let model = other.attrs.get("model").map(|m| format!(" · {m}")).unwrap_or_default();
        format!("{}{model} · {}", other.display_title(), local_time(other.started))
    };
    ui.horizontal(|ui| {
        ui.label("Compare with");
        let current = state
            .baseline
            .as_ref()
            .and_then(|id| store.runs.get(id))
            .map(describe)
            .unwrap_or_else(|| "nothing".to_string());
        egui::ComboBox::from_id_salt("baseline")
            .selected_text(current)
            .width(340.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.baseline, None, "nothing");
                for other in &candidates {
                    ui.selectable_value(&mut state.baseline, Some(other.id.clone()), describe(other));
                }
            });
    });

    let baseline = state.baseline.as_ref().and_then(|id| store.runs.get(id));
    let rows = store::compare(run, baseline);
    let summary = run.eval_summary();
    let base_summary = baseline.map(Run::eval_summary);

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        delta_stat(
            ui,
            "Pass rate",
            &format!("{} ({}/{})", fmt_pct(summary.pass_rate), summary.passed, summary.cases),
            base_summary.map(|b| (summary.pass_rate - b.pass_rate) * 100.0),
            " pts",
            true,
        );
        delta_stat(
            ui,
            "Mean score",
            &format!("{:.3}", summary.mean_score),
            base_summary.map(|b| summary.mean_score - b.mean_score),
            "",
            true,
        );
        if let Some(duration) = summary.mean_duration_ms {
            delta_stat(
                ui,
                "Mean time per case",
                &fmt_ms(duration),
                base_summary.and_then(|b| b.mean_duration_ms).map(|b| duration - b),
                " ms",
                false,
            );
        }
        delta_stat(
            ui,
            "Cost",
            &fmt_cost(summary.cost_usd),
            base_summary.map(|b| summary.cost_usd - b.cost_usd),
            " $",
            false,
        );
        if baseline.is_some() {
            let (regressed, improved, new) = store::change_counts(&rows);
            ui.vertical(|ui| {
                ui.label(RichText::new("Against baseline").small().weak());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{regressed} regressed"))
                            .size(18.0)
                            .color(if regressed > 0 { BAD } else { ui.visuals().text_color() }),
                    );
                    ui.label(
                        RichText::new(format!("{improved} improved"))
                            .size(18.0)
                            .color(if improved > 0 { GOOD } else { ui.visuals().text_color() }),
                    );
                    if new > 0 {
                        ui.label(RichText::new(format!("{new} new")).size(18.0));
                    }
                });
            });
        }
    });
    ui.add_space(4.0);

    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.filter)
                .hint_text("Filter cases (id, tag, text)")
                .desired_width(260.0),
        );
        ui.selectable_value(&mut state.show, Show::All, "All");
        ui.selectable_value(&mut state.show, Show::Failures, "Failures");
        ui.add_enabled_ui(baseline.is_some(), |ui| {
            ui.selectable_value(&mut state.show, Show::Regressions, "Regressions");
            ui.selectable_value(&mut state.show, Show::Improvements, "Improvements");
        });
    });
    if baseline.is_none() && matches!(state.show, Show::Regressions | Show::Improvements) {
        state.show = Show::All;
    }
    ui.separator();

    let mut visible = filter_rows(&rows, &state.filter, state.show);
    sort_rows(&mut visible, state.sort, state.ascending);

    // Detail of the selected case, docked at the bottom.
    let selected_row = state
        .selected_case
        .as_ref()
        .and_then(|id| rows.iter().find(|row| &row.case.event.case == id));
    if let Some(row) = selected_row {
        egui::Panel::bottom("case_detail")
            .resizable(true)
            .default_size(230.0)
            .show(ui, |ui| {
                ui.add_space(4.0);
                let case = &row.case.event;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&case.case).strong());
                    ui.label(pass_text(case.passed));
                    ui.label(format!("score {:.2}", case.score));
                    if !case.tags.is_empty() {
                        ui.label(RichText::new(case.tags.join(", ")).weak());
                    }
                });
                if let Some(error) = &case.error {
                    ui.label(RichText::new(error).color(BAD));
                }
                let mut columns = vec![
                    ("Input", case.input.as_deref()),
                    ("Expected", case.expected.as_deref()),
                    ("Output", case.output.as_deref()),
                ];
                if let Some(base) = row.baseline {
                    columns.push(("Baseline output", base.event.output.as_deref()));
                }
                text_columns(ui, "case_text", &columns);
            });
    }

    if visible.is_empty() {
        ui.label(RichText::new("No cases match.").weak());
        return;
    }

    let has_baseline = baseline.is_some();
    let text_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
    let mut clicked_header: Option<SortBy> = None;
    let mut header_cell = |ui: &mut egui::Ui, title: &str, column: SortBy| {
        let arrow = match (state.sort == column, state.ascending) {
            (false, _) => "",
            (true, true) => " ↑",
            (true, false) => " ↓",
        };
        let text = RichText::new(format!("{title}{arrow}")).strong();
        if ui.add(egui::Button::new(text).frame(false)).clicked() {
            clicked_header = Some(column);
        }
    };

    TableBuilder::new(ui)
        .striped(true)
        .sense(egui::Sense::click())
        .column(Column::initial(200.0).at_least(90.0).clip(true).resizable(true))
        .column(Column::exact(64.0))
        .column(Column::exact(64.0))
        .column(Column::exact(120.0))
        .column(Column::exact(84.0))
        .column(Column::initial(120.0).at_least(60.0).clip(true).resizable(true))
        .column(Column::remainder().clip(true))
        .header(22.0, |mut header| {
            header.col(|ui| header_cell(ui, "Case", SortBy::Case));
            header.col(|ui| header_cell(ui, "Result", SortBy::Result));
            header.col(|ui| header_cell(ui, "Score", SortBy::Score));
            header.col(|ui| header_cell(ui, "Change", SortBy::Delta));
            header.col(|ui| header_cell(ui, "Time", SortBy::Duration));
            header.col(|ui| {
                ui.strong("Tags");
            });
            header.col(|ui| {
                ui.strong("Output");
            });
        })
        .body(|body| {
            body.rows(text_height, visible.len(), |mut table_row| {
                let row = &visible[table_row.index()];
                let case = &row.case.event;
                table_row.set_selected(state.selected_case.as_deref() == Some(case.case.as_str()));
                table_row.col(|ui| {
                    ui.label(&case.case);
                });
                table_row.col(|ui| {
                    ui.label(pass_text(case.passed));
                });
                table_row.col(|ui| {
                    ui.label(format!("{:.2}", case.score));
                });
                table_row.col(|ui| {
                    if has_baseline {
                        let color = match row.change {
                            Change::Regressed => BAD,
                            Change::Improved => GOOD,
                            _ => ui.visuals().weak_text_color(),
                        };
                        let delta = row
                            .score_delta()
                            .map(|d| format!(" {d:+.2}"))
                            .unwrap_or_default();
                        ui.label(RichText::new(format!("{}{delta}", row.change.label())).color(color));
                    }
                });
                table_row.col(|ui| {
                    if let Some(duration) = row.case.duration_ms() {
                        ui.label(fmt_ms(duration));
                    }
                });
                table_row.col(|ui| {
                    ui.label(RichText::new(case.tags.join(", ")).weak());
                });
                table_row.col(|ui| {
                    let preview = case.error.as_deref().or(case.output.as_deref()).unwrap_or("");
                    ui.label(one_line(preview, 200));
                });
                if table_row.response().clicked() {
                    state.selected_case = Some(case.case.clone());
                }
            });
        });

    if let Some(column) = clicked_header {
        if state.sort == column {
            if state.ascending {
                state.ascending = false;
            } else {
                // Third click returns to the order in the file.
                state.sort = SortBy::FileOrder;
                state.ascending = true;
            }
        } else {
            state.sort = column;
            state.ascending = true;
        }
    }
}

fn pass_text(passed: bool) -> RichText {
    if passed {
        RichText::new("pass").color(GOOD)
    } else {
        RichText::new("fail").color(BAD)
    }
}

/// A readout with a change-versus-baseline line under it.
fn delta_stat(
    ui: &mut egui::Ui,
    label: &str,
    value: &str,
    delta: Option<f64>,
    unit: &str,
    higher_is_better: bool,
) {
    ui.vertical(|ui| {
        ui.label(RichText::new(label).small().weak());
        ui.label(RichText::new(value).size(18.0));
        if let Some(delta) = delta {
            let text = if unit == " $" {
                format!("{}${:.4}", if delta < 0.0 { "-" } else { "+" }, delta.abs())
            } else if unit == " ms" {
                format!("{delta:+.0}{unit}")
            } else if unit == " pts" {
                format!("{delta:+.1}{unit}")
            } else {
                format!("{delta:+.3}{unit}")
            };
            let negligible = delta.abs() < 1e-9;
            let color = if negligible {
                ui.visuals().weak_text_color()
            } else if (delta > 0.0) == higher_is_better {
                GOOD
            } else {
                BAD
            };
            ui.label(RichText::new(text).small().color(color));
        }
    });
    ui.add_space(18.0);
}

fn filter_rows<'a>(rows: &[CaseRow<'a>], filter: &str, show: Show) -> Vec<CaseRow<'a>> {
    let needle = filter.trim().to_lowercase();
    rows.iter()
        .filter(|row| match show {
            Show::All => true,
            Show::Failures => !row.case.event.passed,
            Show::Regressions => row.change == Change::Regressed,
            Show::Improvements => row.change == Change::Improved,
        })
        .filter(|row| {
            if needle.is_empty() {
                return true;
            }
            let case = &row.case.event;
            let fields = [
                Some(case.case.as_str()),
                case.input.as_deref(),
                case.output.as_deref(),
                case.expected.as_deref(),
                case.error.as_deref(),
            ];
            fields.into_iter().flatten().any(|text| text.to_lowercase().contains(&needle))
                || case.tags.iter().any(|tag| tag.to_lowercase().contains(&needle))
        })
        .copied()
        .collect()
}

fn sort_rows(rows: &mut [CaseRow], sort: SortBy, ascending: bool) {
    use std::cmp::Ordering;
    let number = |a: f64, b: f64| a.partial_cmp(&b).unwrap_or(Ordering::Equal);
    // Rows without a value (no baseline, no timing) go last either way.
    let optional = |a: Option<f64>, b: Option<f64>, ascending: bool| match (a, b) {
        (Some(a), Some(b)) => {
            if ascending {
                number(a, b)
            } else {
                number(b, a)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    };
    let directed = |ordering: Ordering| if ascending { ordering } else { ordering.reverse() };

    match sort {
        SortBy::FileOrder => {}
        SortBy::Case => rows.sort_by(|a, b| directed(a.case.event.case.cmp(&b.case.event.case))),
        SortBy::Result => {
            // Ascending puts failures first, which is what you want to look at.
            rows.sort_by(|a, b| directed(a.case.event.passed.cmp(&b.case.event.passed)))
        }
        SortBy::Score => rows.sort_by(|a, b| directed(number(a.case.event.score, b.case.event.score))),
        SortBy::Delta => rows.sort_by(|a, b| optional(a.score_delta(), b.score_delta(), ascending)),
        SortBy::Duration => {
            rows.sort_by(|a, b| optional(a.case.duration_ms(), b.case.duration_ms(), ascending))
        }
    }
}

// ---------------------------------------------------------------------------
// Shared pieces
// ---------------------------------------------------------------------------

/// Side-by-side scrollable text boxes, one per (title, text) pair.
fn text_columns(ui: &mut egui::Ui, id: &str, columns: &[(&str, Option<&str>)]) {
    ui.columns(columns.len(), |uis| {
        for (index, (title, text)) in columns.iter().enumerate() {
            let ui = &mut uis[index];
            ui.label(RichText::new(*title).small().weak());
            egui::ScrollArea::vertical()
                .id_salt((id, index))
                .auto_shrink([false, false])
                .show(ui, |ui| match text {
                    Some(text) if !text.is_empty() => {
                        ui.add(egui::Label::new(RichText::new(*text).monospace()).wrap());
                    }
                    _ => {
                        ui.label(RichText::new("(none)").weak());
                    }
                });
        }
    });
}

/// First line of `text`, cut to `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("");
    if line.chars().count() > max {
        let cut: String = line.chars().take(max).collect();
        format!("{cut}…")
    } else if text.lines().nth(1).is_some() {
        format!("{line} …")
    } else {
        line.to_string()
    }
}

fn local_time(ts: DateTime<Utc>) -> String {
    ts.with_timezone(&Local).format("%b %-d %H:%M:%S").to_string()
}

fn fmt_secs(seconds: f64) -> String {
    if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else if seconds < 3600.0 {
        format!("{}m {:02}s", (seconds / 60.0) as u64, (seconds % 60.0) as u64)
    } else {
        format!("{}h {:02}m", (seconds / 3600.0) as u64, ((seconds % 3600.0) / 60.0) as u64)
    }
}

fn fmt_ms(ms: f64) -> String {
    if ms < 1000.0 {
        format!("{ms:.0} ms")
    } else {
        fmt_secs(ms / 1000.0)
    }
}

/// 950 -> "950", 12_400 -> "12.4k", 3_200_000 -> "3.2M"
fn fmt_count(value: f64) -> String {
    if value < 1000.0 {
        format!("{value:.0}")
    } else if value < 1_000_000.0 {
        format!("{:.1}k", value / 1000.0)
    } else {
        format!("{:.1}M", value / 1_000_000.0)
    }
}

fn fmt_cost(usd: f64) -> String {
    if usd == 0.0 {
        "$0".to_string()
    } else if usd < 1.0 {
        format!("${usd:.4}")
    } else {
        format!("${usd:.2}")
    }
}

fn fmt_pct(fraction: f64) -> String {
    format!("{:.0}%", fraction * 100.0)
}

/// Whole numbers without a decimal point, others with up to 4 places.
fn fmt_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        format!("{value:.4}").trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::parse_line;

    #[test]
    fn formats_numbers_for_display() {
        assert_eq!(fmt_secs(4.26), "4.3 s");
        assert_eq!(fmt_secs(65.0), "1m 05s");
        assert_eq!(fmt_secs(3725.0), "1h 02m");
        assert_eq!(fmt_ms(840.4), "840 ms");
        assert_eq!(fmt_ms(2710.0), "2.7 s");
        assert_eq!(fmt_count(950.0), "950");
        assert_eq!(fmt_count(12_400.0), "12.4k");
        assert_eq!(fmt_count(3_200_000.0), "3.2M");
        assert_eq!(fmt_cost(0.0), "$0");
        assert_eq!(fmt_cost(0.0031), "$0.0031");
        assert_eq!(fmt_cost(12.5), "$12.50");
        assert_eq!(fmt_pct(0.826), "83%");
        assert_eq!(fmt_number(812.0), "812");
        assert_eq!(fmt_number(0.0031), "0.0031");
        assert_eq!(fmt_number(38.2), "38.2");
    }

    #[test]
    fn previews_are_single_lines() {
        assert_eq!(one_line("short", 10), "short");
        assert_eq!(one_line("first\nsecond", 10), "first …");
        assert_eq!(one_line("abcdefghijkl", 5), "abcde…");
        assert_eq!(one_line("", 5), "");
    }

    fn eval_store() -> Store {
        let mut store = Store::default();
        let mut add = |line: String| store.apply(parse_line(&line).unwrap());
        for (run, minute, dataset, cases) in [
            ("old", 1, "d1", vec![("a", true, 0.9, Some(900)), ("b", true, 0.8, Some(100)), ("c", false, 0.1, None)]),
            ("other-data", 2, "d2", vec![("a", true, 1.0, None)]),
            ("new", 3, "d1", vec![("a", true, 0.9, Some(500)), ("b", false, 0.2, Some(300)), ("c", true, 0.7, None), ("d", true, 1.0, Some(50))]),
        ] {
            add(format!(r#"{{"v":1,"ts":"2026-12-16T21:{minute:02}:00Z","run":"{run}","kind":"run.start","run_type":"eval","solution":"demo","attrs":{{"dataset":"{dataset}"}}}}"#));
            for (case, passed, score, ms) in cases {
                let metrics = ms.map(|ms| format!(r#","metrics":{{"duration_ms":{ms}}}"#)).unwrap_or_default();
                add(format!(r#"{{"v":1,"ts":"2026-12-16T21:{minute:02}:05Z","run":"{run}","kind":"eval.case","case":"{case}","passed":{passed},"score":{score},"output":"answer for {case}","tags":["t-{case}"]{metrics}}}"#));
            }
        }
        store
    }

    fn ids(rows: &[CaseRow]) -> Vec<String> {
        rows.iter().map(|r| r.case.event.case.clone()).collect()
    }

    #[test]
    fn picks_the_latest_earlier_run_with_the_same_dataset_as_baseline() {
        let store = eval_store();
        assert_eq!(default_baseline(&store, &store.runs["new"]).as_deref(), Some("old"));
        // No earlier run shares d2, so fall back to the latest earlier eval run.
        assert_eq!(default_baseline(&store, &store.runs["other-data"]).as_deref(), Some("old"));
        assert_eq!(default_baseline(&store, &store.runs["old"]), None);
    }

    #[test]
    fn filters_eval_rows() {
        let store = eval_store();
        let rows = store::compare(&store.runs["new"], Some(&store.runs["old"]));
        assert_eq!(ids(&filter_rows(&rows, "", Show::All)), ["a", "b", "c", "d"]);
        assert_eq!(ids(&filter_rows(&rows, "", Show::Failures)), ["b"]);
        assert_eq!(ids(&filter_rows(&rows, "", Show::Regressions)), ["b"]);
        assert_eq!(ids(&filter_rows(&rows, "", Show::Improvements)), ["c"]);
        assert_eq!(ids(&filter_rows(&rows, "T-C", Show::All)), ["c"]); // tag, any case
        assert_eq!(ids(&filter_rows(&rows, "answer for d", Show::All)), ["d"]);
        assert!(filter_rows(&rows, "zzz", Show::All).is_empty());
    }

    #[test]
    fn sorts_eval_rows_with_missing_values_last() {
        let store = eval_store();
        let rows = store::compare(&store.runs["new"], Some(&store.runs["old"]));
        let sorted = |sort, ascending| {
            let mut rows = rows.clone();
            sort_rows(&mut rows, sort, ascending);
            ids(&rows)
        };
        assert_eq!(sorted(SortBy::Score, true), ["b", "c", "a", "d"]);
        assert_eq!(sorted(SortBy::Score, false), ["d", "a", "c", "b"]);
        assert_eq!(sorted(SortBy::Result, true)[0], "b");
        assert_eq!(sorted(SortBy::Case, false), ["d", "c", "b", "a"]);
        // "d" has no baseline, so no delta: last in both directions.
        assert_eq!(sorted(SortBy::Delta, true), ["b", "a", "c", "d"]);
        assert_eq!(sorted(SortBy::Delta, false), ["c", "a", "b", "d"]);
        // "c" has no timing: last in both directions.
        assert_eq!(sorted(SortBy::Duration, true), ["d", "b", "a", "c"]);
        assert_eq!(sorted(SortBy::Duration, false), ["a", "b", "d", "c"]);
        assert_eq!(sorted(SortBy::FileOrder, true), ["a", "b", "c", "d"]);
    }
}
