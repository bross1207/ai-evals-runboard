//! The egui user interface: run list on the left, and for the selected run
//! either the Live view (timeline, steps, charts, log) or the Evals view
//! (summary, comparison against a baseline run, case table).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use egui_plot::{Bar, BarChart, GridInput, GridMark, Line, Plot, PlotPoints, Points};

use crate::diff::{self, LineKind};
use crate::event::{Level, Rating, RunType, StepType};
use crate::feedback::{self, NewCase};
use crate::host;
use crate::lab_view::LabView;
use crate::prices::{self, Price, Prices, StepCost};
use crate::store::{self, CaseRow, Change, Run, Status, Store};
use crate::trends::{self, Range, Trends};
use crate::watcher::{Update, Watcher};

pub(crate) const GOOD: Color32 = industrial_egui_theme::colors::GREEN;
pub(crate) const BAD: Color32 = industrial_egui_theme::colors::RED;
pub(crate) const WARN: Color32 = industrial_egui_theme::colors::AMBER;
pub(crate) const RUNNING: Color32 = industrial_egui_theme::colors::CYAN;

/// The version in Cargo.toml, shown in the top right corner.
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where that version label links to.
const RELEASES_URL: &str = "https://github.com/bross1207/ai-evals-runboard/releases";
const LIVENESS_CHECK_EVERY: Duration = Duration::from_secs(2);

fn step_color(step_type: StepType) -> Color32 {
    match step_type {
        StepType::Llm => industrial_egui_theme::colors::BLUE,
        StepType::Tool => industrial_egui_theme::colors::GREEN,
        StepType::Retrieval => industrial_egui_theme::colors::PURPLE,
        StepType::Other => industrial_egui_theme::colors::MUTED,
    }
}

fn status_color(status: Status) -> Color32 {
    match status {
        Status::Running => RUNNING,
        Status::Ok => GOOD,
        Status::Error => BAD,
        Status::Cancelled | Status::Abandoned => WARN,
    }
}

/// Dot and label color for how a run came out (None: still running).
fn level_color(level: Option<Level>) -> Color32 {
    match level {
        None => RUNNING,
        Some(Level::Good) => GOOD,
        Some(Level::Warn) => WARN,
        Some(Level::Bad) => BAD,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Live,
    Evals,
    Trends,
    Lab,
}

struct TrendState {
    /// None: every solution.
    solution: Option<String>,
    range: Range,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveSection {
    Steps,
    Charts,
    Log,
    Compare,
}

struct LiveState {
    section: LiveSection,
    selected_step: Option<usize>,
    /// The run shown next to this one in the Compare section.
    compare_with: Option<String>,
    /// Which row of the comparison has its details open.
    selected_pair: Option<usize>,
    /// Set when "Open in Lab" is clicked on a step; the app acts on it.
    open_in_lab: Option<usize>,
    /// In those details: compare the steps' inputs instead of their outputs.
    compare_inputs: bool,
    feedback: FeedbackForm,
}

/// What is typed into the verdict row and the "add to eval set" form,
/// for one run at a time.
#[derive(Default)]
struct FeedbackForm {
    /// The run these fields belong to; they are refilled when it changes.
    run: String,
    reason: String,
    note: String,
    /// The "add to eval set" form is open.
    adding: bool,
    dataset: String,
    input: String,
    expected: String,
    must_include: String,
    /// What the last action said, and whether it was an error.
    message: Option<(String, bool)>,
}

/// The explanation shown in the price window, so nobody has to take the
/// figures on trust. Keep in step with `prices::Price::cost` and the README.
const COST_EXPLAINED: &[&str] = &[
    "1. A step that reports its own cost (cost_usd) is taken as is. The price list is not used for it.",
    "2. Otherwise, for a model step with token counts, the model's row is found: the exact name, or else the longest \
     row name the model's name starts with.",
    "3. Cost = (input tokens × Input + output tokens × Output + cache-read tokens × Cache read + cache-write tokens × \
     Cache write + 1-hour cache-write tokens × Cache write, 1 h) ÷ 1,000,000.",
    "4. Input tokens here are the ones charged at the normal rate. Tokens read from or written to a cache are counted \
     separately and never twice.",
    "5. A cache price left empty falls back: 1-hour write to Cache write, then to Input. The result is shown with ≈ \
     and called an estimate.",
    "6. A model with no row has no cost. Its calls are counted and reported as not included.",
    "7. A run's cost is the sum over its steps, plus any cost its eval cases reported. Trends adds up the runs.",
    "Not applied: batch discounts, surcharges for long prompts, region or speed, and per-request fees such as web \
     search. For calls billed that way, have the program report cost_usd.",
    "Cache writes reported by OpenAI-style APIs are not read automatically; cache reads are. Runs recorded before \
     cache support through such an API count cached tokens as input, so their cost is an upper bound.",
    "Prices are yours to enter and are applied to every run when shown, old runs included. This is a calculation, \
     not your provider's invoice: the README lists every known way the two can differ.",
];

/// The price list being edited in its window.
struct PriceEditor {
    rows: Vec<PriceRow>,
    new_name: String,
    error: Option<String>,
}

/// One model in the price editor. The cache prices are optional, so they
/// are edited as text: an empty box means "not set".
struct PriceRow {
    name: String,
    input: f64,
    output: f64,
    cache_read: String,
    cache_write: String,
    cache_write_1h: String,
}

impl PriceRow {
    fn new(name: String, price: Price) -> Self {
        let text = |value: Option<f64>| value.map(|v| v.to_string()).unwrap_or_default();
        PriceRow {
            name,
            input: price.input,
            output: price.output,
            cache_read: text(price.cache_read),
            cache_write: text(price.cache_write),
            cache_write_1h: text(price.cache_write_1h),
        }
    }

    fn price(&self) -> Result<Price, String> {
        let parse = |text: &str, what: &str| {
            prices::parse_optional_price(text).map_err(|e| format!("{}, {what}: {e}.", self.name))
        };
        Ok(Price {
            input: self.input,
            output: self.output,
            cache_read: parse(&self.cache_read, "cache read")?,
            cache_write: parse(&self.cache_write, "cache write")?,
            cache_write_1h: parse(&self.cache_write_1h, "1-hour cache write")?,
        })
    }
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
    /// Show only cases that failed for this reason (set from "What failed").
    reason: Option<String>,
}

pub struct RunboardApp {
    folder: PathBuf,
    store: Store,
    updates: Receiver<Update>,
    _watcher: Watcher,
    folder_error: Option<String>,
    ctx: egui::Context,

    selected: Option<String>,
    /// This machine's name, for telling whether a run's program is still alive.
    hostname: Option<String>,
    last_liveness_check: Option<std::time::Instant>,
    follow_latest: bool,
    run_filter: String,
    attention_only: bool,
    rated_bad_only: bool,
    /// Dollars per million tokens, per model (prices.json in the folder).
    prices: Prices,
    prices_error: Option<String>,
    price_editor: Option<PriceEditor>,
    tab: Tab,
    trends: TrendState,
    lab: LabView,
    live: LiveState,
    evals: EvalState,
}

impl RunboardApp {
    pub fn new(cc: &eframe::CreationContext<'_>, folder: PathBuf) -> Self {
        let ctx = cc.egui_ctx.clone();
        let (updates, watcher) = start_watcher(&folder, &ctx);
        let (prices, prices_error) = match Prices::load(&folder) {
            Ok(prices) => (prices, None),
            Err(message) => (Prices::default(), Some(message)),
        };
        RunboardApp {
            folder,
            store: Store::default(),
            updates,
            _watcher: watcher,
            folder_error: None,
            ctx,
            selected: None,
            hostname: host::hostname(),
            last_liveness_check: None,
            follow_latest: true,
            run_filter: String::new(),
            attention_only: false,
            rated_bad_only: false,
            prices,
            prices_error,
            price_editor: None,
            tab: Tab::Live,
            trends: TrendState { solution: None, range: Range::Week },
            lab: LabView::new(cc.egui_ctx.clone()),
            live: LiveState {
                section: LiveSection::Steps,
                selected_step: None,
                compare_with: None,
                selected_pair: None,
                open_in_lab: None,
                compare_inputs: false,
                feedback: FeedbackForm::default(),
            },
            evals: EvalState {
                baseline: None,
                filter: String::new(),
                show: Show::All,
                sort: SortBy::FileOrder,
                ascending: true,
                selected_case: None,
                reason: None,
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
        (self.prices, self.prices_error) = match Prices::load(&self.folder) {
            Ok(prices) => (prices, None),
            Err(message) => (Prices::default(), Some(message)),
        };
        self.price_editor = None;
    }

    /// The window for editing model prices.
    fn price_window(&mut self, ctx: &egui::Context) {
        /// How much bigger the text in this window is than elsewhere.
        const PRICE_WINDOW_EXTRA_PT: f32 = 3.0;
        let Some(editor) = &mut self.price_editor else { return };
        let mut open = true;
        let mut save = false;
        // Opens in the middle of the window, large enough to read from a
        // normal sitting distance, with text a few points bigger than the
        // rest of the app.
        let middle = ctx.content_rect().center();
        egui::Window::new(RichText::new("Model prices").size(22.0))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(middle)
            .default_size([980.0, 520.0])
            .min_width(820.0)
            .show(
            ctx,
            |ui| {
                for font in ui.style_mut().text_styles.values_mut() {
                    font.size += PRICE_WINDOW_EXTRA_PT;
                }
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.spacing_mut().button_padding = egui::vec2(8.0, 4.0);
                ui.spacing_mut().interact_size.y = 26.0;
                ui.label(
                    RichText::new(
                        "Dollars per million tokens. A name also covers every model whose name starts with it, so \
                         \"claude-sonnet\" prices each version. Steps that report their own cost are left as they are.",
                    )
                    .weak(),
                );
                ui.label(
                    RichText::new(
                        "Local models cost nothing per call and can stay empty. Give one a hosted model's price to \
                         see what the same work would cost there.",
                    )
                    .weak(),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "The three cache prices matter only for models called with prompt caching. Left empty, cached \
                         tokens are charged at the input price and the cost is marked as an estimate.",
                    )
                    .weak(),
                );
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                    egui::Grid::new("price_rows").striped(true).spacing([22.0, 8.0]).min_col_width(96.0).show(ui, |ui| {
                        for (heading, hint) in [
                            ("Model or prefix", ""),
                            ("Input", "Tokens sent at the normal rate."),
                            ("Output", "Tokens the model wrote, reasoning included."),
                            ("Cache read", "Tokens read from a prompt cache. Often a fraction of the input price."),
                            ("Cache write", "Tokens written to a prompt cache (the short-lived kind). Often above the input price."),
                            ("Cache write, 1 h", "Tokens written to a one-hour prompt cache, where the provider has one."),
                        ] {
                            let label = ui.label(RichText::new(heading).weak());
                            if !hint.is_empty() {
                                label.on_hover_text(format!("{hint} Dollars per million tokens."));
                            }
                        }
                        ui.end_row();
                        for row in &mut editor.rows {
                            ui.label(row.name.as_str());
                            for value in [&mut row.input, &mut row.output] {
                                ui.add(egui::DragValue::new(value).range(0.0..=10_000.0).speed(0.05).max_decimals(3).prefix("$"));
                            }
                            for text in [&mut row.cache_read, &mut row.cache_write, &mut row.cache_write_1h] {
                                let valid = prices::parse_optional_price(text).is_ok();
                                let mut edit = egui::TextEdit::singleline(text).desired_width(86.0).hint_text("not set");
                                if !valid {
                                    edit = edit.text_color(BAD);
                                }
                                ui.add(edit);
                            }
                            ui.end_row();
                        }
                    });
                });
                egui::CollapsingHeader::new("How cost is worked out").id_salt("cost_formula").show(ui, |ui| {
                    for line in COST_EXPLAINED {
                        ui.label(RichText::new(*line).weak());
                    }
                });
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut editor.new_name).hint_text("another model or prefix").desired_width(300.0));
                    let name = editor.new_name.trim().to_string();
                    let known = editor.rows.iter().any(|row| row.name.eq_ignore_ascii_case(&name));
                    if ui.add_enabled(!name.is_empty() && !known, egui::Button::new("Add")).clicked() {
                        editor.rows.push(PriceRow::new(name, Price::default()));
                        editor.new_name.clear();
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    save = ui.button("Save").clicked();
                    ui.label(RichText::new(prices::file(&self.folder).display().to_string()).monospace().weak());
                });
                if let Some(error) = &editor.error {
                    ui.label(RichText::new(error).color(BAD));
                }
            },
        );
        if save {
            let parsed: Result<std::collections::BTreeMap<String, Price>, String> =
                editor.rows.iter().map(|row| row.price().map(|price| (row.name.clone(), price))).collect();
            match parsed.and_then(|by_model| {
                let list = Prices { by_model };
                list.save(&self.folder).map(|()| list).map_err(|e| format!("Could not save: {e}"))
            }) {
                Ok(list) => {
                    self.prices = list;
                    self.prices_error = None;
                    self.price_editor = None;
                }
                Err(message) => editor.error = Some(message),
            }
        } else if !open {
            self.price_editor = None;
        }
    }

    fn open_price_editor(&mut self) {
        let mut rows: Vec<PriceRow> =
            self.prices.by_model.iter().map(|(name, price)| PriceRow::new(name.clone(), *price)).collect();
        for model in prices::models_seen(self.store.runs.values()) {
            if !rows.iter().any(|row| row.name.eq_ignore_ascii_case(&model)) {
                rows.push(PriceRow::new(model, Price::default()));
            }
        }
        self.price_editor = Some(PriceEditor { rows, new_name: String::new(), error: None });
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
                self.select(id, false);
            }
        }
    }

    /// `clicked`: the user picked this run, as opposed to it being selected
    /// because it just arrived. Only a click leaves the Trends tab.
    fn select(&mut self, id: String, clicked: bool) {
        let Some(run) = self.store.runs.get(&id) else { return };
        if clicked || !matches!(self.tab, Tab::Trends | Tab::Lab) {
            self.tab = match run.run_type() {
                RunType::Agent => Tab::Live,
                RunType::Eval => Tab::Evals,
            };
        }
        if self.selected.as_ref() == Some(&id) {
            return;
        }
        self.live.selected_step = None;
        self.live.selected_pair = None;
        self.live.compare_with =
            diff::previous_run_of_same_input(self.store.runs.values(), run).map(|other| other.id.clone());
        if self.live.section == LiveSection::Compare && self.live.compare_with.is_none() {
            self.live.section = LiveSection::Steps;
        }
        self.evals.selected_case = None;
        self.evals.reason = None;
        self.evals.baseline = default_baseline(&self.store, run);
        self.selected = Some(id);
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Runboard");
            ui.separator();
            if ui.button("Open folder…").clicked()
                && let Some(folder) = rfd::FileDialog::new()
                    .set_title("Folder of run files")
                    .set_directory(&self.folder)
                    .pick_folder()
                {
                    self.open_folder(folder);
                }
            ui.label(RichText::new(self.folder.display().to_string()).monospace().weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Right to left: the version sits in the corner, the counts beside it.
                ui.add(egui::Hyperlink::from_label_and_url(
                    RichText::new(format!("v{VERSION}")).weak(),
                    RELEASES_URL,
                ))
                .on_hover_text(format!("Runboard {VERSION}. Click to see all releases on GitHub."));
                ui.separator();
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
        if let Some(error) = &self.prices_error {
            ui.label(RichText::new(format!("Model prices could not be read, so none are used. {error}")).color(WARN));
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
        ui.checkbox(&mut self.attention_only, "Only runs needing attention")
            .on_hover_text("Runs that ended in an error, were cancelled, or reported a warn or bad outcome.");
        ui.checkbox(&mut self.rated_bad_only, "Only runs rated bad")
            .on_hover_text("Runs a person marked as bad in the Live tab.");
        ui.separator();

        let needle = self.run_filter.trim().to_lowercase();
        let mut clicked: Option<String> = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let runs = self.store.newest_first();
            if runs.is_empty() {
                ui.label(RichText::new("No runs in this folder yet.").weak());
            }
            let total = runs.len();
            let mut shown = 0;
            for run in runs {
                let result = run.result_label();
                let haystack =
                    format!("{} {} {} {result}", run.display_title(), run.solution, run.id)
                        .to_lowercase();
                if !needle.is_empty() && !haystack.contains(&needle) {
                    continue;
                }
                if self.attention_only && !run.needs_attention() {
                    continue;
                }
                let rating = run.feedback.as_ref().map(|feedback| feedback.rating);
                if self.rated_bad_only && rating != Some(Rating::Bad) {
                    continue;
                }
                shown += 1;
                let color = level_color(run.result_level());
                let selected = self.selected.as_deref() == Some(run.id.as_str());
                let kind = match run.run_type() {
                    RunType::Agent => "live",
                    RunType::Eval => "eval",
                };

                // The whole entry (both lines, full width) is one click target.
                let background = ui.painter().add(egui::Shape::Noop);
                let entry = ui
                    .scope_builder(egui::UiBuilder::new().sense(egui::Sense::click()), |ui| {
                        rows_take_the_pointer(ui);
                        ui.set_width(ui.available_width());
                        ui.add_space(3.0);
                        ui.horizontal(|ui| {
                            ui.add_space(4.0);
                            ui.label(RichText::new("●").color(color));
                            let title = RichText::new(run.display_title());
                            ui.add(egui::Label::new(if selected { title.strong() } else { title }).truncate());
                        });
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.label(RichText::new(format!("       {} · {kind} · ", run.solution)).small().weak());
                            // The result stands out only when it needs a look.
                            let text = RichText::new(result).small();
                            ui.label(if run.needs_attention() { text.color(color) } else { text.weak() });
                            ui.label(RichText::new(format!(" · {}", local_time(run.started))).small().weak());
                            match rating {
                                Some(Rating::Bad) => {
                                    ui.label(RichText::new(" · rated bad").small().color(BAD));
                                }
                                Some(Rating::Good) => {
                                    ui.label(RichText::new(" · rated good").small().color(GOOD));
                                }
                                None => {}
                            }
                        });
                        ui.add_space(3.0);
                    })
                    .response
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if selected || entry.hovered() {
                    let visuals = ui.visuals();
                    let fill = if selected {
                        visuals.selection.bg_fill.gamma_multiply(if entry.hovered() { 0.75 } else { 0.55 })
                    } else {
                        visuals.widgets.hovered.weak_bg_fill
                    };
                    ui.painter().set(background, egui::Shape::rect_filled(entry.rect, 4.0, fill));
                }
                if entry.clicked() {
                    clicked = Some(run.id.clone());
                }
                ui.add_space(2.0);
            }
            if shown == 0 && total > 0 {
                ui.label(RichText::new("No runs match.").weak());
            }
        });
        if let Some(id) = clicked {
            self.select(id, true);
        }
    }

    fn run_view(&mut self, ui: &mut egui::Ui) {
        let run = self.selected.as_ref().and_then(|id| self.store.runs.get(id));

        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Live, "Live");
            ui.selectable_value(&mut self.tab, Tab::Evals, "Evals");
            ui.selectable_value(&mut self.tab, Tab::Trends, "Trends");
            ui.selectable_value(&mut self.tab, Tab::Lab, "Lab");
            ui.separator();
            if self.tab == Tab::Trends {
                ui.label(RichText::new("Across runs").strong());
                return;
            }
            if self.tab == Tab::Lab {
                ui.label(RichText::new("Run a model call again, with changes").strong());
                return;
            }
            let Some(run) = run else { return };
            ui.label(RichText::new(run.display_title()).strong());
            let status = run.status();
            ui.label(RichText::new(status.label()).color(status_color(status)));
            if let Some(outcome) = run.ended.as_ref().and_then(|end| end.outcome.as_ref()) {
                ui.label(RichText::new(outcome).color(level_color(run.result_level())).strong());
            }
            ui.label(RichText::new(&run.solution).weak());
            for key in ["model", "dataset"] {
                if let Some(value) = run.attrs.get(key) {
                    ui.label(RichText::new(format!("{key}: {value}")).weak());
                }
            }
        });

        if self.tab == Tab::Trends {
            ui.separator();
            if trends_view(ui, &self.store, &mut self.trends, &self.prices) {
                self.open_price_editor();
            }
            return;
        }
        if self.tab == Tab::Lab {
            ui.separator();
            self.lab.show(ui, &self.folder, self.hostname.as_deref());
            return;
        }
        let Some(run) = run else {
            ui.separator();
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
        if let Some(error) = run.ended.as_ref().and_then(|end| end.error.as_ref()) {
            ui.label(RichText::new(error).color(BAD));
        }
        ui.separator();

        match self.tab {
            Tab::Live => {
                live_view(ui, run, &self.store, &mut self.live, &self.folder, &self.prices);
                // "Open in Lab" was clicked on one of this run's steps.
                if let Some(step) = self.live.open_in_lab.take().and_then(|index| run.steps.get(index)) {
                    self.lab.open(run, &step.event);
                    self.tab = Tab::Lab;
                }
            }
            Tab::Evals => eval_view(ui, run, &self.store, &mut self.evals, &self.prices),
            Tab::Trends | Tab::Lab => {}
        }
    }
}

impl eframe::App for RunboardApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.receive();

        // Every couple of seconds, look for runs whose program has died
        // without ending them, so they don't sit at "running" forever.
        let due = self
            .last_liveness_check
            .is_none_or(|last| last.elapsed() >= LIVENESS_CHECK_EVERY);
        if due {
            self.last_liveness_check = Some(std::time::Instant::now());
            self.store.find_abandoned(Utc::now(), self.hostname.as_deref(), host::is_alive);
        }
        if self.store.runs.values().any(|run| run.status() == Status::Running) {
            self.ctx.request_repaint_after(LIVENESS_CHECK_EVERY);
        }

        // Keep the elapsed-time readout and timeline moving for live runs.
        let watching_live_run = self
            .selected
            .as_ref()
            .and_then(|id| self.store.runs.get(id))
            .is_some_and(|run| run.status() == Status::Running);
        if watching_live_run {
            self.ctx.request_repaint_after(Duration::from_millis(250));
        }

        self.price_window(&ui.ctx().clone());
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

/// Colors for result labels in the "Runs by result" chart: a few shades per
/// level, so NEEDS_REVIEW and QUARANTINED are both warnings but can be told
/// apart.
fn result_colors(labels: &[(String, Option<Level>)]) -> Vec<Color32> {
    const GOODS: [Color32; 3] = [GOOD, Color32::from_rgb(70, 170, 160), Color32::from_rgb(150, 200, 90)];
    const WARNS: [Color32; 3] = [WARN, Color32::from_rgb(235, 130, 70), Color32::from_rgb(185, 140, 230)];
    const BADS: [Color32; 2] = [BAD, Color32::from_rgb(170, 60, 90)];
    let mut used = [0usize; 3];
    labels
        .iter()
        .map(|(_, level)| match level {
            None => RUNNING,
            Some(level) => {
                let (shades, slot): (&[Color32], usize) = match level {
                    Level::Good => (&GOODS, 0),
                    Level::Warn => (&WARNS, 1),
                    Level::Bad => (&BADS, 2),
                };
                used[slot] += 1;
                shades[(used[slot] - 1) % shades.len()]
            }
        })
        .collect()
}

/// A plot over the trend buckets: x is the bucket number, labelled with
/// its hour or day.
fn bucket_plot<'a>(id: &str, trends: &Trends, height: f32) -> Plot<'a> {
    let labels: Vec<String> = (0..trends.buckets.len()).map(|i| trends.bucket_label(i)).collect();
    let count = labels.len();
    // About six labels across, on whole buckets.
    let step = (count as f64 / 6.0).ceil().max(1.0);
    Plot::new(id.to_string())
        .height(height)
        .include_x(-0.6)
        .include_x(count as f64 - 0.4)
        .include_y(0.0)
        .y_axis_min_width(40.0)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .show_grid([false, true])
        .x_grid_spacer(move |input: GridInput| {
            let mut marks = Vec::new();
            let mut x = (input.bounds.0 / step).ceil().max(0.0) * step;
            while x <= input.bounds.1 && x < count as f64 {
                // The library hides labels it thinks are closer than 60 points,
                // judging by step_size. The spacing is already chosen above,
                // so report a step wide enough that every label is drawn.
                marks.push(GridMark { value: x, step_size: count as f64 });
                x += step;
            }
            marks
        })
        .x_axis_formatter(move |mark: GridMark, _range| {
            let index = mark.value.round();
            if (mark.value - index).abs() > 0.01 || index < 0.0 {
                return String::new();
            }
            labels.get(index as usize).cloned().unwrap_or_default()
        })
}

/// "↑ 12% vs before" style note comparing a value with the previous window.
/// `lower_is_better` picks which direction is shown as good.
fn change_note(now: Option<f64>, before: Option<f64>, lower_is_better: bool, fmt: impl Fn(f64) -> String) -> Option<RichText> {
    let (now, before) = (now?, before?);
    let delta = now - before;
    if delta.abs() < 1e-9 {
        return Some(RichText::new("same as before").small().weak());
    }
    let arrow = if delta > 0.0 { "↑" } else { "↓" };
    let better = (delta < 0.0) == lower_is_better;
    Some(
        RichText::new(format!("{arrow} {} vs before", fmt(delta.abs())))
            .small()
            .color(if better { GOOD } else { WARN }),
    )
}

/// Series names with their colors, on one line above a chart (kept out of
/// the plot so it never covers the data). Always takes one line of height,
/// so charts side by side stay aligned.
fn legend_row<'a>(ui: &mut egui::Ui, entries: impl Iterator<Item = (&'a str, Color32)>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(RichText::new(" ").small());
        for (name, color) in entries {
            ui.label(RichText::new("■").small().color(color));
            ui.label(RichText::new(name).small().weak());
            ui.add_space(6.0);
        }
    });
}

/// A readout with an optional line under it.
/// Room allowed for one Trends readout when working out how many fit in a row.
const STAT_WIDTH: f32 = 100.0;

fn stat_with_note(ui: &mut egui::Ui, label: &str, value: &str, color: Option<Color32>, note: Option<RichText>) {
    ui.vertical(|ui| {
        ui.label(RichText::new(label).small().weak());
        let text = RichText::new(value).size(18.0);
        ui.label(match color {
            Some(color) => text.color(color),
            None => text,
        });
        ui.label(note.unwrap_or_else(|| RichText::new(" ").small()));
    });
    ui.add_space(18.0);
}

/// Returns true when "Model prices" was clicked.
fn trends_view(ui: &mut egui::Ui, store: &Store, state: &mut TrendState, prices: &Prices) -> bool {
    let mut edit_prices = false;
    let mut solutions: Vec<&str> = store.runs.values().map(|run| run.solution.as_str()).collect();
    solutions.sort_unstable();
    solutions.dedup();
    if !solutions.is_empty() && state.solution.as_deref().is_some_and(|name| !solutions.contains(&name)) {
        state.solution = None;
    }

    ui.horizontal(|ui| {
        ui.label("Solution");
        egui::ComboBox::from_id_salt("trend_solution")
            .selected_text(state.solution.as_deref().unwrap_or("All solutions"))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.solution, None, "All solutions");
                for name in &solutions {
                    ui.selectable_value(&mut state.solution, Some(name.to_string()), *name);
                }
            });
        ui.separator();
        ui.label("Last");
        for range in Range::ALL {
            ui.selectable_value(&mut state.range, range, range.label());
        }
        ui.separator();
        edit_prices = ui
            .button("Model prices…")
            .on_hover_text("What each model costs per million tokens. Used to work out cost for steps that don't report it.")
            .clicked();
    });
    ui.add_space(6.0);

    let trends = trends::build(store.runs.values(), state.solution.as_deref(), state.range, Local::now(), prices);
    let summary = &trends.summary;
    // Nothing to compare with if the earlier window was empty.
    let before = trends.previous.as_ref().filter(|previous| previous.runs > 0);
    let per = match trends.grain {
        trends::Grain::Hour => "hour",
        trends::Grain::Day => "day",
    };

    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        // The readouts are collected first and then laid out in rows of
        // as many as fit, so a narrow window gets more rows, not a cut-off one.
        let mut stats: Vec<(&str, String, Option<Color32>, Option<RichText>)> = Vec::new();
        {
            let mut add = |label: &'static str, value: &str, color: Option<Color32>, note: Option<RichText>| {
                stats.push((label, value.to_string(), color, note));
            };
            let pct = |v: f64| format!("{:.0} pts", v * 100.0);
            add(
                "Runs",
                &summary.runs.to_string(),
                None,
                // More or fewer runs is neither good nor bad, so no color.
                before.map(|b| {
                    let delta = summary.runs as i64 - b.runs as i64;
                    RichText::new(match delta {
                        0 => "same as before".to_string(),
                        d if d > 0 => format!("↑ {d} vs before"),
                        d => format!("↓ {} vs before", -d),
                    })
                    .small()
                    .weak()
                }),
            );
            let attention = summary.attention_rate();
            add(
                "Need attention",
                &attention.map_or("–".into(), fmt_pct),
                attention.filter(|rate| *rate > 0.0).map(|_| WARN),
                change_note(attention, before.and_then(|b| b.attention_rate()), true, pct),
            );
            let errors = summary.error_rate();
            add(
                "Errors",
                &errors.map_or("–".into(), fmt_pct),
                errors.filter(|rate| *rate > 0.0).map(|_| BAD),
                change_note(errors, before.and_then(|b| b.error_rate()), true, pct),
            );
            add(
                "Median time",
                &summary.median_s.map_or("–".into(), fmt_secs),
                None,
                change_note(summary.median_s, before.and_then(|b| b.median_s), true, fmt_secs),
            );
            add("95% finish within", &summary.p95_s.map_or("–".into(), fmt_secs), None, None);
            add(
                "Tokens per run",
                &summary.tokens_per_run.map_or("–".into(), fmt_count),
                None,
                change_note(summary.tokens_per_run, before.and_then(|b| b.tokens_per_run), true, fmt_count),
            );
            if let Some(share) = summary.cache_read_share() {
                add(
                    "Input from cache",
                    &format!("{:.0}%", share * 100.0),
                    None,
                    Some(RichText::new("of all tokens sent").small().weak()),
                );
            }
            if summary.cost > 0.0 {
                let cost = if summary.assumed_calls > 0 { format!("≈ {}", fmt_cost(summary.cost)) } else { fmt_cost(summary.cost) };
                add("Cost", &cost, None, None);
                add(
                    "Cost per run",
                    &summary.cost_per_run().map_or("–".into(), fmt_cost),
                    None,
                    change_note(summary.cost_per_run(), before.and_then(|b| b.cost_per_run()), true, fmt_cost),
                );
                add(
                    "Cost per good result",
                    &summary.cost_per_good_result().map_or("–".into(), fmt_cost),
                    None,
                    change_note(summary.cost_per_good_result(), before.and_then(|b| b.cost_per_good_result()), true, fmt_cost),
                );
            }
            let rated = summary.rated_good + summary.rated_bad;
            if rated > 0 {
                add(
                    "Rated bad",
                    &format!("{} of {rated}", summary.rated_bad),
                    (summary.rated_bad > 0).then_some(BAD),
                    Some(RichText::new("of the runs someone rated").small().weak()),
                );
            }
        }
        let per_row = ((ui.available_width() / STAT_WIDTH).floor() as usize).max(1);
        for (index, row) in stats.chunks(per_row).enumerate() {
            if index > 0 {
                ui.add_space(6.0);
            }
            ui.horizontal(|ui| {
                for (label, value, color, note) in row {
                    stat_with_note(ui, label, value, *color, note.clone());
                }
            });
        }
        if summary.cost > 0.0 {
            ui.label(
                RichText::new(
                    "Cost per good result is everything spent in the window, failed runs included, divided by the runs that ended well.",
                )
                .small()
                .weak(),
            );
        }
        // What stands between these figures and the bill.
        if summary.assumed_calls > 0 {
            ui.label(
                RichText::new(format!(
                    "Cost is an estimate: {} model call(s) used cached tokens whose model has no cache price, so they were \
                     charged at the input price. Set cache prices under Model prices.",
                    summary.assumed_calls
                ))
                .small()
                .color(WARN),
            );
        }
        if summary.unpriced_calls > 0 && summary.cost > 0.0 {
            ui.label(
                RichText::new(format!(
                    "{} model call(s) have token counts but no price for their model and are not in the cost.",
                    summary.unpriced_calls
                ))
                .small()
                .color(WARN),
            );
        }
        if before.is_some() {
            ui.label(
                RichText::new(format!(
                    "\"Before\" is the {} just before this window. Eval runs are counted separately, below.",
                    state.range.label()
                ))
                .small()
                .weak(),
            );
        }
        ui.add_space(8.0);

        if summary.runs == 0 && trends.evals.is_empty() {
            ui.label(RichText::new("No runs in this window.").weak());
            return;
        }

        let chart_height = 170.0;
        ui.columns(2, |columns| {
            // --- Runs by result ------------------------------------------
            let ui = &mut columns[0];
            ui.label(RichText::new(format!("Runs per {per}, by result")).strong());
            let colors = result_colors(&trends.labels);
            legend_row(ui, trends.labels.iter().map(|(label, _)| label.as_str()).zip(colors.iter().copied()));
            let mut charts: Vec<BarChart> = Vec::new();
            for ((label, _), color) in trends.labels.iter().zip(colors) {
                let bars = trends
                    .buckets
                    .iter()
                    .enumerate()
                    .map(|(i, bucket)| {
                        let count = bucket.results.get(label).copied().unwrap_or(0);
                        Bar::new(i as f64, count as f64).width(0.8).fill(color).stroke(egui::Stroke::NONE)
                    })
                    .collect();
                let chart = BarChart::new(label.clone(), bars)
                    .color(color)
                    .stack_on(&charts.iter().collect::<Vec<_>>());
                charts.push(chart);
            }
            bucket_plot("trend_results", &trends, chart_height)
                .show(ui, |plot| {
                    for chart in charts {
                        plot.bar_chart(chart);
                    }
                });

            // --- Duration ------------------------------------------------
            let ui = &mut columns[1];
            ui.label(RichText::new("Run time (seconds)").strong());
            let series = |value: fn(&trends::Bucket) -> Option<f64>| -> Vec<[f64; 2]> {
                trends
                    .buckets
                    .iter()
                    .enumerate()
                    .filter_map(|(i, bucket)| value(bucket).map(|v| [i as f64, v]))
                    .collect()
            };
            let median = series(trends::Bucket::median_s);
            let p95 = series(trends::Bucket::p95_s);
            let blue = industrial_egui_theme::colors::BLUE;
            legend_row(ui, [("Median", blue), ("95th percentile", WARN)].into_iter());
            bucket_plot("trend_duration", &trends, chart_height)
                .show(ui, |plot| {
                    plot.line(Line::new("95th percentile", PlotPoints::from(p95.clone())).color(WARN.gamma_multiply(0.7)).width(1.5));
                    plot.points(Points::new("95th percentile", PlotPoints::from(p95)).color(WARN).radius(2.5));
                    plot.line(Line::new("Median", PlotPoints::from(median.clone())).color(blue).width(2.0));
                    plot.points(Points::new("Median", PlotPoints::from(median)).color(blue).radius(2.5));
                });
        });
        ui.add_space(8.0);

        ui.columns(2, |columns| {
            // --- Tokens --------------------------------------------------
            let ui = &mut columns[0];
            ui.label(RichText::new("Tokens per run").strong());
            legend_row(ui, std::iter::empty());
            let violet = Color32::from_rgb(185, 140, 230);
            let bars: Vec<Bar> = trends
                .buckets
                .iter()
                .enumerate()
                .filter_map(|(i, bucket)| {
                    bucket
                        .tokens_per_run()
                        .map(|v| Bar::new(i as f64, v).width(0.8).fill(violet).stroke(egui::Stroke::NONE))
                })
                .collect();
            bucket_plot("trend_tokens", &trends, chart_height).show(ui, |plot| {
                plot.bar_chart(BarChart::new("Tokens per run", bars).color(violet));
            });

            // --- Eval pass rate ------------------------------------------
            let ui = &mut columns[1];
            ui.label(RichText::new("Eval pass rate (%)").strong());
            let mut datasets: Vec<&str> = trends.evals.iter().map(|e| e.dataset.as_str()).collect();
            datasets.sort_unstable();
            datasets.dedup();
            let palette = [GOOD, industrial_egui_theme::colors::BLUE, WARN, Color32::from_rgb(185, 140, 230)];
            legend_row(
                ui,
                datasets.iter().enumerate().map(|(n, dataset)| (*dataset, palette[n % palette.len()])),
            );
            bucket_plot("trend_evals", &trends, chart_height)
                .include_y(100.0)
                .show(ui, |plot| {
                    for (n, dataset) in datasets.iter().enumerate() {
                        let color = palette[n % palette.len()];
                        // Points are placed by start time; the bar charts sit on
                        // bucket centers, half a bucket further right.
                        let points: Vec<[f64; 2]> = trends
                            .evals
                            .iter()
                            .filter(|e| e.dataset == *dataset)
                            .map(|e| [e.x - 0.5, e.pass_rate * 100.0])
                            .collect();
                        plot.line(Line::new(dataset.to_string(), PlotPoints::from(points.clone())).color(color.gamma_multiply(0.6)).width(1.5));
                        plot.points(Points::new(dataset.to_string(), PlotPoints::from(points)).color(color).radius(4.0));
                    }
                });
        });

        // --- Model calls -------------------------------------------------
        if !trends.models.is_empty() {
            ui.add_space(10.0);
            ui.label(RichText::new("Model calls").strong());
            egui::Grid::new("trend_model_table").striped(true).spacing([18.0, 4.0]).show(ui, |ui| {
                for heading in ["Model", "Calls", "Errors", "Median time", "Tokens/sec", "First token", "Tokens", "Cost"] {
                    ui.label(RichText::new(heading).weak());
                }
                ui.end_row();
                for model in &trends.models {
                    ui.label(&model.model);
                    ui.label(model.calls.to_string());
                    let errors = RichText::new(model.errors.to_string());
                    ui.label(if model.errors > 0 { errors.color(BAD) } else { errors });
                    ui.label(model.median_ms.map_or("–".into(), fmt_ms));
                    ui.label(model.tokens_per_sec.map_or("–".into(), |v| format!("{v:.1}")));
                    ui.label(model.ttft_ms.map_or("–".into(), fmt_ms));
                    ui.label(fmt_count(model.tokens));
                    match model.cost {
                        Some(cost) => ui.label(fmt_cost(cost)),
                        None => ui.label(RichText::new("no price").weak()),
                    };
                    ui.end_row();
                }
            });
            ui.label(
                RichText::new("Every model step in the window, from live and eval runs. Speed and first-token time show only for steps that reported them.")
                    .small()
                    .weak(),
            );
        }

        // --- Why runs were rated bad ------------------------------------
        if !trends.bad_reasons.is_empty() {
            ui.add_space(10.0);
            ui.label(RichText::new("Why runs were rated bad").strong());
            egui::Grid::new("trend_reason_table").striped(true).spacing([18.0, 4.0]).show(ui, |ui| {
                for heading in ["Reason", "Runs"] {
                    ui.label(RichText::new(heading).weak());
                }
                ui.end_row();
                for (reason, count) in &trends.bad_reasons {
                    ui.label(reason);
                    ui.label(count.to_string());
                    ui.end_row();
                }
            });
        }

        // --- Latest eval per dataset and model ---------------------------
        let rows = trends::latest_by_model(&trends.evals);
        if !rows.is_empty() {
            ui.add_space(10.0);
            ui.label(RichText::new("Latest eval for each dataset and model").strong());
            egui::Grid::new("trend_eval_table").striped(true).spacing([18.0, 4.0]).show(ui, |ui| {
                for heading in ["Dataset", "Model", "Pass rate", "Mean score", "Cases", "Runs", "Last run"] {
                    ui.label(RichText::new(heading).weak());
                }
                ui.end_row();
                for (point, runs) in rows {
                    ui.label(&point.dataset);
                    ui.label(&point.model);
                    ui.label(RichText::new(fmt_pct(point.pass_rate)).color(if point.pass_rate >= 1.0 {
                        GOOD
                    } else {
                        ui.visuals().text_color()
                    }));
                    ui.label(format!("{:.2}", point.mean_score));
                    ui.label(point.cases.to_string());
                    ui.label(runs.to_string());
                    ui.label(point.started.format("%b %-d %H:%M").to_string());
                    ui.end_row();
                }
            });
        }
    });
    edit_prices
}

/// A cost for display, with a note on where the number comes from.
fn cost_stat(ui: &mut egui::Ui, cost: prices::RunCost) {
    let (text, note) = if cost.usd <= 0.0 && cost.unpriced_calls > 0 {
        (
            "no price".to_string(),
            format!(
                "{} model call(s) have token counts but no price for their model. Set prices under Trends, Model prices.",
                cost.unpriced_calls
            ),
        )
    } else {
        let mut note = String::new();
        if cost.priced_usd > 0.0 {
            note = format!("{} of this is worked out from token counts and your model prices.", fmt_cost(cost.priced_usd));
        }
        if cost.unpriced_calls > 0 {
            note += &format!(" {} model call(s) have no price and are not included.", cost.unpriced_calls);
        }
        if cost.assumed_calls > 0 {
            note += &format!(
                " An estimate: {} model call(s) used cached tokens with no cache price set, charged at the input price.",
                cost.assumed_calls
            );
        }
        let text = if cost.assumed_calls > 0 { format!("≈ {}", fmt_cost(cost.usd)) } else { fmt_cost(cost.usd) };
        (text, note.trim().to_string())
    };
    let response = ui
        .vertical(|ui| {
            ui.label(RichText::new("Cost").small().weak());
            let value = RichText::new(text).size(18.0);
            ui.label(if cost.usd <= 0.0 && cost.unpriced_calls > 0 { value.weak() } else { value });
        })
        .response;
    if !note.is_empty() {
        response.on_hover_text(note);
    }
    ui.add_space(18.0);
}

/// The verdict row under a run's numbers: rate it, say why, and add it to
/// an eval set. Everything here is written to files straight away.
fn feedback_row(ui: &mut egui::Ui, run: &Run, store: &Store, form: &mut FeedbackForm, folder: &Path) {
    if form.run != run.id {
        let feedback = run.feedback.as_ref();
        *form = FeedbackForm {
            run: run.id.clone(),
            reason: feedback.and_then(|f| f.reason.clone()).unwrap_or_default(),
            note: feedback.and_then(|f| f.note.clone()).unwrap_or_default(),
            dataset: format!("{}-feedback", run.solution),
            input: run.main_input().unwrap_or_default().to_string(),
            ..FeedbackForm::default()
        };
    }
    let rating = run.feedback.as_ref().map(|feedback| feedback.rating);
    let mut write: Option<Option<Rating>> = None;

    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Your verdict").weak());
        let good = egui::Button::new(RichText::new("Good").color(GOOD)).selected(rating == Some(Rating::Good));
        if ui.add(good).on_hover_text("This run did what it should.").clicked() {
            write = Some(Some(Rating::Good));
        }
        let bad = egui::Button::new(RichText::new("Bad").color(BAD)).selected(rating == Some(Rating::Bad));
        if ui.add(bad).on_hover_text("This run got it wrong.").clicked() {
            write = Some(Some(Rating::Bad));
        }
        ui.add(egui::TextEdit::singleline(&mut form.reason).hint_text("reason, in a few words").desired_width(170.0))
            .on_hover_text("A short name for what was wrong, such as \"wrong value\". Runs are grouped by it in Trends, so reuse the same words.");
        // Reasons already used, so the same thing gets the same name.
        let mut used: Vec<&str> =
            store.runs.values().filter_map(|other| other.feedback.as_ref()?.reason.as_deref()).collect();
        used.sort_unstable();
        used.dedup();
        if !used.is_empty() {
            ui.menu_button("Used before", |ui| {
                for reason in used {
                    if ui.button(reason).clicked() {
                        form.reason = reason.to_string();
                        ui.close();
                    }
                }
            });
        }
        ui.add(egui::TextEdit::singleline(&mut form.note).hint_text("note (optional)").desired_width(260.0));
        if let Some(current) = rating {
            let saved = run.feedback.as_ref();
            let changed = saved.and_then(|f| f.reason.as_deref()).unwrap_or_default() != form.reason.trim()
                || saved.and_then(|f| f.note.as_deref()).unwrap_or_default() != form.note.trim();
            if ui.add_enabled(changed, egui::Button::new("Save")).clicked() {
                write = Some(Some(current));
            }
            if ui.small_button("Clear").on_hover_text("Withdraw the rating.").clicked() {
                write = Some(None);
            }
        }
        ui.separator();
        if ui
            .selectable_label(form.adding, "Add to eval set…")
            .on_hover_text("Keep this run as a test case: what was asked, and what a right answer is.")
            .clicked()
        {
            form.adding = !form.adding;
            form.message = None;
            // A run rated good is its own right answer; start from it.
            if form.adding && form.expected.is_empty() && rating == Some(Rating::Good) {
                form.expected = run.main_output().unwrap_or_default().to_string();
            }
        }
        for (dataset, _) in &run.promoted {
            ui.label(RichText::new(format!("in eval set {dataset}")).small().color(GOOD));
        }
    });

    if let Some(rating) = write {
        form.message = match feedback::rate(folder, &run.id, rating, &form.reason, &form.note) {
            Ok(()) => None,
            Err(e) => Some((format!("Could not save the rating: {e}"), true)),
        };
        if rating.is_none() {
            form.reason.clear();
            form.note.clear();
        }
    }

    if form.adding {
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label("Eval set");
                ui.add(egui::TextEdit::singleline(&mut form.dataset).desired_width(220.0));
                let existing = feedback::list_datasets(folder);
                if !existing.is_empty() {
                    ui.menu_button("Existing", |ui| {
                        for (name, cases) in existing {
                            if ui.button(format!("{name} ({cases})")).clicked() {
                                form.dataset = name;
                                ui.close();
                            }
                        }
                    });
                }
                ui.label(
                    RichText::new(format!("saved in {}", feedback::datasets_folder(folder).display())).small().weak(),
                );
            });
            let row_width = ui.available_width();
            ui.label(RichText::new("What was asked").small().weak());
            ui.add(egui::TextEdit::multiline(&mut form.input).desired_rows(2).desired_width(row_width));
            if let Some(output) = run.main_output() {
                ui.label(RichText::new("What this run answered").small().weak());
                ui.label(RichText::new(one_line(output, 260)).weak());
            }
            ui.columns(2, |columns| {
                columns[0].label(RichText::new("The right answer, in words").small().weak());
                columns[0].add(egui::TextEdit::multiline(&mut form.expected).desired_rows(3).desired_width(f32::INFINITY));
                columns[1].label(RichText::new("Phrases a right answer must include, one per line").small().weak());
                columns[1].add(
                    egui::TextEdit::multiline(&mut form.must_include)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .hint_text("a phrase\nanother phrase"),
                );
            });
            ui.horizontal(|ui| {
                if ui.button("Add to eval set").clicked() {
                    let case = NewCase {
                        dataset: &form.dataset,
                        input: &form.input,
                        expected: &form.expected,
                        must_include: &form.must_include,
                    };
                    form.message = Some(match feedback::promote(folder, run, &case) {
                        Ok(path) => {
                            form.adding = false;
                            (format!("Added to {}", path.display()), false)
                        }
                        Err(e) => (e.to_string(), true),
                    });
                }
                if ui.button("Cancel").clicked() {
                    form.adding = false;
                }
                ui.label(RichText::new("Fill in at least one of the two boxes above.").small().weak());
            });
        });
    }
    if let Some((message, is_error)) = &form.message {
        ui.label(RichText::new(message).small().color(if *is_error { BAD } else { GOOD }));
    }
}

fn live_view(ui: &mut egui::Ui, run: &Run, store: &Store, state: &mut LiveState, folder: &Path, prices: &Prices) {
    let now = Utc::now();
    let elapsed = run.elapsed_s(now);

    ui.horizontal_wrapped(|ui| {
        stat(ui, "Elapsed", &fmt_secs(elapsed), None);
        stat(ui, "Steps", &run.steps.len().to_string(), None);
        let errors = run.totals.errors;
        stat(ui, "Errors", &errors.to_string(), (errors > 0).then_some(BAD));
        let cached = run.totals.cache_read_tokens + run.totals.cache_write_tokens;
        let tokens_in = ui
            .scope(|ui| stat(ui, "Tokens in", &fmt_count(run.totals.all_input_tokens()), None))
            .response;
        if cached > 0.0 {
            tokens_in.on_hover_text(format!(
                "Everything sent to models. {} was read from a prompt cache and {} written to one; {} was charged at the normal input rate.",
                fmt_count(run.totals.cache_read_tokens),
                fmt_count(run.totals.cache_write_tokens),
                fmt_count(run.totals.input_tokens)
            ));
        }
        stat(ui, "Tokens out", &fmt_count(run.totals.output_tokens), None);
        cost_stat(ui, prices::run_cost(run, prices));
        stat(ui, "Started", &local_time(run.started), None);
    });
    if run.ended.is_some() || run.abandoned {
        feedback_row(ui, run, store, &mut state.feedback, folder);
    }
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
        ui.selectable_value(&mut state.section, LiveSection::Compare, "Compare")
            .on_hover_text("Put this run next to another one: what changed in the steps, the timing and the output.");
    });
    ui.separator();

    match state.section {
        LiveSection::Steps => steps_section(ui, run, state, prices),
        LiveSection::Charts => charts_section(ui, run),
        LiveSection::Log => log_section(ui, run),
        LiveSection::Compare => compare_section(ui, run, store, state),
    }
}

/// Two texts compared. JSON objects are compared field by field; anything
/// else line by line. `old` is the other run's text, `new` is this run's.
pub(crate) fn diff_view(ui: &mut egui::Ui, id: &str, old: Option<&str>, new: Option<&str>) {
    let (Some(old), Some(new)) = (old, new) else {
        // Only one side exists: just show it.
        match old.or(new) {
            Some(text) => {
                let note = if new.is_some() { "Only this run has it." } else { "Only the other run has it." };
                ui.label(RichText::new(note).weak());
                egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(text).monospace()).wrap());
                });
            }
            None => {
                ui.label(RichText::new("Neither run recorded one.").weak());
            }
        }
        return;
    };
    if old == new {
        ui.label(RichText::new("Identical in both runs.").color(GOOD));
        egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(new).monospace().weak()).wrap());
        });
        return;
    }

    if let Some(changes) = diff::json_diff(old, new) {
        if changes.is_empty() {
            ui.label(RichText::new("Same data in both runs (only the formatting differs).").color(GOOD));
            return;
        }
        ui.label(RichText::new(format!("{} field(s) differ", changes.len())).strong());
        egui::ScrollArea::both().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new((id, "fields")).striped(true).spacing([18.0, 4.0]).show(ui, |ui| {
                for heading in ["Field", "Other run", "This run"] {
                    ui.label(RichText::new(heading).weak());
                }
                ui.end_row();
                for change in &changes {
                    ui.label(RichText::new(&change.path).monospace());
                    let side = |ui: &mut egui::Ui, value: &Option<String>, color: Color32| match value {
                        Some(value) => ui.label(RichText::new(one_line(value, 120)).monospace().color(color)),
                        None => ui.label(RichText::new("(absent)").weak()),
                    };
                    side(ui, &change.old, BAD);
                    side(ui, &change.new, GOOD);
                    ui.end_row();
                }
            });
        });
        return;
    }

    let lines = diff::line_diff(old, new);
    let changed = lines.iter().filter(|(kind, _)| *kind != LineKind::Same).count();
    ui.label(
        RichText::new(format!("{changed} line(s) differ.  − only in the other run   + only in this run")).weak(),
    );
    egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        for (kind, line) in lines {
            let (mark, color) = match kind {
                LineKind::Same => (" ", ui.visuals().weak_text_color()),
                LineKind::Removed => ("−", BAD),
                LineKind::Added => ("+", GOOD),
            };
            ui.add(egui::Label::new(RichText::new(format!("{mark} {line}")).monospace().color(color)).wrap());
        }
    });
}

/// This run next to another: a summary, then their steps lined up by name.
fn compare_section(ui: &mut egui::Ui, run: &Run, store: &Store, state: &mut LiveState) {
    // Runs of the same input first, then the rest of the solution's runs.
    let mut candidates: Vec<&Run> = store
        .newest_first()
        .into_iter()
        .filter(|other| other.id != run.id && other.solution == run.solution && other.run_type() == run.run_type())
        .collect();
    candidates.sort_by_key(|other| other.title != run.title); // stable: keeps newest first within each half
    candidates.truncate(300);
    if state.compare_with.as_ref().is_some_and(|id| !store.runs.contains_key(id)) {
        state.compare_with = None;
    }
    let describe = |other: &Run| {
        format!("{} · {} · {}", other.display_title(), other.result_label(), local_time(other.started))
    };

    // The detail panel is laid out first so it keeps the bottom of the
    // section; everything else then fills the space above it.
    let chosen = state.compare_with.as_ref().and_then(|id| store.runs.get(id));
    let pairs = chosen.map(|other| diff::align_steps(&run.steps, &other.steps)).unwrap_or_default();
    if state.selected_pair.is_some_and(|i| i >= pairs.len()) {
        state.selected_pair = None;
    }
    if let Some(pair) = state.selected_pair.and_then(|i| pairs.get(i)) {
        egui::Panel::bottom("pair_detail").resizable(true).default_size(200.0).show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(pair.name()).strong());
                ui.selectable_value(&mut state.compare_inputs, false, "Output");
                ui.selectable_value(&mut state.compare_inputs, true, "Input");
                for (label, step) in [("this run", pair.this), ("other run", pair.other)] {
                    if let Some(error) = step.and_then(|s| s.event.error.as_ref()) {
                        ui.label(RichText::new(format!("{label}: {error}")).color(BAD));
                    }
                }
            });
            let inputs = state.compare_inputs;
            fn text(step: Option<&store::Step>, inputs: bool) -> Option<&str> {
                let event = &step?.event;
                if inputs { event.input.as_deref() } else { event.output.as_deref() }
            }
            diff_view(ui, "pair_diff", text(pair.other, inputs), text(pair.this, inputs));
        });
    }


    let before = state.compare_with.clone();
    ui.horizontal(|ui| {
        ui.label("Compare with");
        let current = state
            .compare_with
            .as_ref()
            .and_then(|id| store.runs.get(id))
            .map(describe)
            .unwrap_or_else(|| "nothing".to_string());
        egui::ComboBox::from_id_salt("compare_with").selected_text(current).width(420.0).show_ui(ui, |ui| {
            ui.selectable_value(&mut state.compare_with, None, "nothing");
            for other in &candidates {
                ui.selectable_value(&mut state.compare_with, Some(other.id.clone()), describe(other));
            }
        });
        ui.label(RichText::new("Earlier runs of the same input are listed first.").small().weak());
    });
    if state.compare_with != before {
        state.selected_pair = None;
    }
    let Some(other) = state.compare_with.as_ref().and_then(|id| store.runs.get(id)) else {
        ui.add_space(8.0);
        ui.label(
            RichText::new(if candidates.is_empty() {
                "There is no other run of this solution to compare with yet."
            } else {
                "Pick a run to compare with. When an earlier run has the same title, it is chosen for you."
            })
            .weak(),
        );
        return;
    };
    ui.add_space(4.0);

    // --- Summary -------------------------------------------------------
    let now = Utc::now();
    let tokens = |r: &Run| r.totals.all_input_tokens() + r.totals.output_tokens;
    egui::Grid::new("compare_summary").spacing([24.0, 4.0]).show(ui, |ui| {
        for heading in ["", "This run", "Other run", "Change"] {
            ui.label(RichText::new(heading).weak());
        }
        ui.end_row();

        ui.label("Result");
        ui.label(RichText::new(run.result_label()).color(level_color(run.result_level())));
        ui.label(RichText::new(other.result_label()).color(level_color(other.result_level())));
        ui.label(if run.result_label() == other.result_label() {
            RichText::new("same").weak()
        } else {
            RichText::new("different").color(WARN)
        });
        ui.end_row();

        // (label, this, other, formatter). A lower number is better for all of them.
        let rows: [(&str, f64, f64, fn(f64) -> String); 4] = [
            ("Time", run.elapsed_s(now), other.elapsed_s(now), fmt_secs),
            ("Steps", run.steps.len() as f64, other.steps.len() as f64, |v| format!("{v:.0}")),
            ("Errors", run.totals.errors as f64, other.totals.errors as f64, |v| format!("{v:.0}")),
            ("Tokens", tokens(run), tokens(other), fmt_count),
        ];
        for (label, this, that, fmt) in rows {
            ui.label(label);
            ui.label(fmt(this));
            ui.label(fmt(that));
            let delta = this - that;
            ui.label(if delta.abs() < 1e-9 {
                RichText::new("same").weak()
            } else {
                let sign = if delta > 0.0 { "+" } else { "−" };
                RichText::new(format!("{sign}{}", fmt(delta.abs()))).color(if delta < 0.0 { GOOD } else { WARN })
            });
            ui.end_row();
        }

        ui.label("Started");
        ui.label(local_time(run.started));
        ui.label(local_time(other.started));
        ui.end_row();
    });
    let attrs = diff::attr_changes(run, other);
    if !attrs.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("What differed in the setup:").weak());
            let none = || "(not set)".to_string();
            for (name, this, that) in &attrs {
                ui.label(format!(
                    "{name}: {} → {}",
                    that.clone().unwrap_or_else(none),
                    this.clone().unwrap_or_else(none)
                ));
            }
        });
    }
    ui.separator();

    // --- Steps, lined up -----------------------------------------------
    if pairs.is_empty() {
        ui.label(RichText::new("Neither run has finished steps.").weak());
        return;
    }

    let text_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
    rows_take_the_pointer(ui);
    TableBuilder::new(ui)
        .striped(true)
        .sense(egui::Sense::click())
        .min_scrolled_height(0.0) // never spill over the detail panel docked below
        .column(Column::initial(200.0).at_least(100.0).clip(true).resizable(true))
        .column(Column::exact(70.0))
        .column(Column::exact(90.0))
        .column(Column::exact(90.0))
        .column(Column::exact(90.0))
        .column(Column::exact(120.0))
        .column(Column::remainder().clip(true))
        .header(22.0, |mut header| {
            for title in ["Step", "Type", "This run", "Other run", "Change", "Tokens (this/other)", "Output"] {
                header.col(|ui| {
                    ui.label(RichText::new(title).strong());
                });
            }
        })
        .body(|body| {
            body.rows(text_height, pairs.len(), |mut row| {
                let index = row.index();
                let pair = &pairs[index];
                row.set_selected(state.selected_pair == Some(index));
                let any = pair.this.or(pair.other).expect("a pair has at least one step");
                let duration = |step: Option<&store::Step>| match step {
                    Some(step) if step.event.ok => RichText::new(fmt_ms(step.event.duration_ms)),
                    Some(step) => RichText::new(format!("{} ✗", fmt_ms(step.event.duration_ms))).color(BAD),
                    None => RichText::new("–").weak(),
                };
                let step_tokens = |step: Option<&store::Step>| {
                    step.map(|s| prices::Usage::of(&s.event.metrics).total())
                    .filter(|total| *total > 0.0)
                    .map_or("–".to_string(), fmt_count)
                };
                row.col(|ui| {
                    ui.label(pair.name());
                });
                row.col(|ui| {
                    ui.label(RichText::new(any.event.step_type.label()).color(step_color(any.event.step_type)));
                });
                row.col(|ui| {
                    ui.label(duration(pair.this));
                });
                row.col(|ui| {
                    ui.label(duration(pair.other));
                });
                row.col(|ui| {
                    ui.label(match pair.extra_ms() {
                        // Small differences in timing are noise.
                        Some(extra) if extra.abs() < 50.0 => RichText::new("≈ same").weak(),
                        Some(extra) if extra > 0.0 => RichText::new(format!("+{}", fmt_ms(extra))).color(WARN),
                        Some(extra) => RichText::new(format!("−{}", fmt_ms(-extra))).color(GOOD),
                        None => RichText::new(""),
                    });
                });
                row.col(|ui| {
                    ui.label(format!("{} / {}", step_tokens(pair.this), step_tokens(pair.other)));
                });
                row.col(|ui| {
                    ui.label(match (pair.same_output(), pair.this.is_some()) {
                        (Some(true), _) => RichText::new("same").weak(),
                        (Some(false), _) => RichText::new("different").color(WARN),
                        (None, true) => RichText::new("only in this run").color(RUNNING),
                        (None, false) => RichText::new("only in the other run").color(RUNNING),
                    });
                });
                if row.response().clicked() {
                    state.selected_pair = Some(index);
                }
            });
        });
}

/// For tables and lists whose rows are clickable. Text in egui can normally
/// be selected with the mouse, which means each piece of text claims the
/// pointer: a row would only highlight and take clicks in the gaps between
/// its words. This turns text selection off for what is drawn next in `ui`,
/// so the whole row responds. The detail panels keep selectable text.
fn rows_take_the_pointer(ui: &mut egui::Ui) {
    ui.style_mut().interaction.selectable_labels = false;
}

/// "What failed": the failed cases grouped by reason and by tag. Clicking a
/// reason or a tag narrows the case table to it.
fn what_failed(ui: &mut egui::Ui, run: &Run, baseline: Option<&Run>, state: &mut EvalState) {
    let groups = store::failure_groups(run, baseline);
    if groups.is_empty() {
        return;
    }
    let tags = store::failures_by_tag(run, baseline);
    let failed = run.cases.iter().filter(|case| !case.event.passed).count();
    let versus = |now: usize, before: Option<usize>| match before {
        None => RichText::new(""),
        Some(before) if now > before => RichText::new(format!("+{} vs baseline", now - before)).color(BAD),
        Some(before) if now < before => RichText::new(format!("−{} vs baseline", before - now)).color(GOOD),
        Some(_) => RichText::new("same as baseline").weak(),
    };

    egui::CollapsingHeader::new(format!("What failed ({failed} of {} cases)", run.cases.len()))
        .id_salt("what_failed")
        .default_open(true)
        .show(ui, |ui| {
            ui.columns(2, |columns| {
                let ui = &mut columns[0];
                ui.label(RichText::new("By reason").small().weak());
                egui::ScrollArea::vertical().id_salt("by_reason").max_height(132.0).show(ui, |ui| {
                    egui::Grid::new("failure_reasons").striped(true).spacing([14.0, 3.0]).show(ui, |ui| {
                        for group in &groups {
                            let selected = state.reason.as_deref() == Some(group.reason.as_str());
                            if ui.selectable_label(selected, one_line(&group.reason, 60)).clicked() {
                                state.reason = if selected { None } else { Some(group.reason.clone()) };
                                state.show = Show::All;
                            }
                            let count = group.cases.len();
                            ui.label(format!("{count} case{}", if count == 1 { "" } else { "s" }));
                            ui.label(versus(count, group.in_baseline).small());
                            ui.end_row();
                        }
                    });
                });

                let ui = &mut columns[1];
                ui.label(RichText::new("By tag").small().weak());
                if tags.is_empty() {
                    ui.label(RichText::new("The failed cases have no tags.").weak());
                }
                egui::ScrollArea::vertical().id_salt("by_tag").max_height(132.0).show(ui, |ui| {
                    egui::Grid::new("failure_tags").striped(true).spacing([14.0, 3.0]).show(ui, |ui| {
                        for row in &tags {
                            if ui.selectable_label(state.filter == row.tag, &row.tag).clicked() {
                                state.filter = if state.filter == row.tag { String::new() } else { row.tag.clone() };
                                state.show = Show::Failures;
                                state.reason = None;
                            }
                            ui.label(format!("{} of {} failed", row.failed, row.cases));
                            ui.label(versus(row.failed, row.failed_in_baseline).small());
                            ui.end_row();
                        }
                    });
                });
            });
            ui.label(
                RichText::new("Click a reason or a tag to see only those cases. A case that failed for two reasons is counted under both.")
                    .small()
                    .weak(),
            );
        });
    ui.add_space(4.0);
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

fn steps_section(ui: &mut egui::Ui, run: &Run, state: &mut LiveState, prices: &Prices) {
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
                    if let Some(model) = &step.event.model {
                        ui.label(model);
                    }
                    if step.event.step_type == StepType::Llm
                        && ui
                            .button("Open in Lab")
                            .on_hover_text("Run this model call again with a changed prompt or model, and compare the replies.")
                            .clicked()
                    {
                        state.open_in_lab = state.selected_step;
                    }
                    for (name, value) in &step.event.metrics {
                        ui.label(RichText::new(format!("{name}: {}", fmt_number(*value))).weak());
                    }
                    match prices::step_cost(step, run, prices) {
                        StepCost::Priced { usd, assumed: false } => {
                            ui.label(RichText::new(format!("cost: {}", fmt_cost(usd))).weak())
                                .on_hover_text("Worked out from the token counts and your model prices.");
                        }
                        StepCost::Priced { usd, assumed: true } => {
                            ui.label(RichText::new(format!("cost: about {}", fmt_cost(usd))).color(WARN)).on_hover_text(
                                "An estimate. This call used cached tokens, and the price list has no cache price for \
                                 its model, so they were charged at the input price. Set the cache prices under \
                                 Trends, Model prices.",
                            );
                        }
                        StepCost::Unpriced => {
                            ui.label(RichText::new("cost: no price for this model").weak());
                        }
                        StepCost::Reported(_) | StepCost::Nothing => {}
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
    rows_take_the_pointer(ui);
    TableBuilder::new(ui)
        .striped(true)
        .sense(egui::Sense::click())
        .min_scrolled_height(0.0) // never spill over the detail panel docked below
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
                    // "In" is everything sent to the model, cached or not.
                    let usage = prices::Usage::of(&step.event.metrics);
                    if usage.total() > 0.0 || step.event.metrics.contains_key("input_tokens") {
                        let label = ui.label(format!("{} / {}", fmt_count(usage.all_input()), fmt_count(usage.output)));
                        if usage.cache_read + usage.cache_write > 0.0 {
                            label.on_hover_text(format!(
                                "Of the {} in: {} read from cache, {} written to cache, {} at the normal rate.",
                                fmt_count(usage.all_input()),
                                fmt_count(usage.cache_read),
                                fmt_count(usage.cache_write),
                                fmt_count(usage.input)
                            ));
                        }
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
            running_total += prices::Usage::of(&s.event.metrics).total();
            [s.end_s, running_total]
        })
        .collect();

    // (title, color, points, draw as separate dots instead of a line)
    let mut charts: Vec<(&str, Color32, &[[f64; 2]], bool)> = vec![
        ("Step duration (ms)", industrial_egui_theme::colors::AMBER, &durations, true),
        ("Total tokens so far", industrial_egui_theme::colors::BLUE, &tokens, false),
    ];
    let palette = [
        industrial_egui_theme::colors::GREEN,
        industrial_egui_theme::colors::PURPLE,
        industrial_egui_theme::colors::ORANGE,
        industrial_egui_theme::colors::CYAN,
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

fn eval_view(ui: &mut egui::Ui, run: &Run, store: &Store, state: &mut EvalState, prices: &Prices) {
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
        // What the run reported, plus what the price list adds for its model calls.
        let cost = prices::run_cost(run, prices).usd;
        delta_stat(
            ui,
            "Cost",
            &fmt_cost(cost),
            baseline.map(|base| cost - prices::run_cost(base, prices).usd),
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

    what_failed(ui, run, baseline, state);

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
        if let Some(reason) = state.reason.clone() {
            ui.separator();
            ui.label(RichText::new(format!("Failed on: {reason}")).color(WARN));
            if ui.small_button("✕ clear").clicked() {
                state.reason = None;
            }
        }
    });
    if baseline.is_none() && matches!(state.show, Show::Regressions | Show::Improvements) {
        state.show = Show::All;
    }
    ui.separator();

    let mut visible = filter_rows(&rows, &state.filter, state.show, state.reason.as_deref());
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
                if !case.passed && !case.failures.is_empty() {
                    ui.label(RichText::new(format!("Failed on: {}", case.failures.join(", "))).color(WARN));
                }
                // When both outputs are JSON, say which fields moved since the baseline.
                let moved = row
                    .baseline
                    .and_then(|base| diff::json_diff(base.event.output.as_deref()?, case.output.as_deref()?))
                    .filter(|changes| !changes.is_empty());
                if let Some(changes) = moved {
                    let shown: Vec<String> = changes
                        .iter()
                        .take(6)
                        .map(|c| {
                            let text = |v: &Option<String>| v.as_deref().map_or("(absent)".to_string(), |v| one_line(v, 30));
                            format!("{}: {} → {}", c.path, text(&c.old), text(&c.new))
                        })
                        .collect();
                    let more = if changes.len() > 6 { format!("  (+{} more)", changes.len() - 6) } else { String::new() };
                    ui.label(RichText::new(format!("Changed since baseline: {}{more}", shown.join("   "))).weak());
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

    rows_take_the_pointer(ui);
    TableBuilder::new(ui)
        .striped(true)
        .sense(egui::Sense::click())
        .min_scrolled_height(0.0) // never spill over the detail panel docked below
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

fn filter_rows<'a>(rows: &[CaseRow<'a>], filter: &str, show: Show, reason: Option<&str>) -> Vec<CaseRow<'a>> {
    let needle = filter.trim().to_lowercase();
    rows.iter()
        .filter(|row| {
            reason.is_none_or(|reason| store::failure_reasons(&row.case.event).iter().any(|r| r == reason))
        })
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

pub(crate) fn fmt_ms(ms: f64) -> String {
    if ms < 1000.0 {
        format!("{ms:.0} ms")
    } else {
        fmt_secs(ms / 1000.0)
    }
}

/// 950 -> "950", 12_400 -> "12.4k", 3_200_000 -> "3.2M"
pub(crate) fn fmt_count(value: f64) -> String {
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
        assert_eq!(ids(&filter_rows(&rows, "", Show::All, None)), ["a", "b", "c", "d"]);
        assert_eq!(ids(&filter_rows(&rows, "", Show::Failures, None)), ["b"]);
        assert_eq!(ids(&filter_rows(&rows, "", Show::Regressions, None)), ["b"]);
        assert_eq!(ids(&filter_rows(&rows, "", Show::Improvements, None)), ["c"]);
        assert_eq!(ids(&filter_rows(&rows, "T-C", Show::All, None)), ["c"]); // tag, any case
        assert_eq!(ids(&filter_rows(&rows, "answer for d", Show::All, None)), ["d"]);
        assert!(filter_rows(&rows, "zzz", Show::All, None).is_empty());
        // Narrowing to one failure reason: "b" failed without naming one.
        assert_eq!(ids(&filter_rows(&rows, "", Show::All, Some(store::NO_REASON))), ["b"]);
        assert!(filter_rows(&rows, "", Show::All, Some("something else")).is_empty());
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
