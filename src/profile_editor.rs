use crate::profile::{
    BoolExpr, Comparator, FidelityRequirement, KNOWN_METRICS, MetricConstraint, MetricDirection,
    MetricStat, MetricWeight, QualityProfile, RequirementStrength, SizeReductionPolicy,
    validate_constraint_id, validate_profile_name,
};
use crossterm::ExecutableCommand;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap};
use std::io::{self, Stdout};
use std::path::{Path, PathBuf};

const FIDELITY_DIMENSIONS: &[&str] = &["chroma", "bit-depth"];
const CHROMA_CLASSES: &[&str] = &["full-chroma", "quarter-chroma", "source-exact"];
const BIT_DEPTH_CLASSES: &[&str] = &["8bit", "10bit", "12bit"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfilePickOutcome {
    Use(String),
    Edit(String),
    Create(String),
    Cancel,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileEditOutcome {
    pub profile: QualityProfile,
    pub saved_path: Option<PathBuf>,
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        stdout.execute(EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = self.terminal.backend_mut().execute(LeaveAlternateScreen);
    }
}

pub fn pick_profile(
    profiles: &[String],
    default_name: &str,
    allow_use: bool,
) -> io::Result<ProfilePickOutcome> {
    let mut state = ProfilePickerState::new(profiles, default_name, allow_use);
    let mut guard = TerminalGuard::enter()?;
    loop {
        guard.terminal.draw(|frame| state.render(frame))?;
        if let Event::Key(key) = event::read()? {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if is_ctrl_c(key) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            if let Some(outcome) = state.handle_key(key) {
                return Ok(outcome);
            }
        }
    }
}

pub fn edit_profile(
    profile: QualityProfile,
    profiles_dir: &Path,
    target_path: Option<PathBuf>,
) -> io::Result<ProfileEditOutcome> {
    let mut state =
        ProfileEditorState::new_with_path(profile, profiles_dir.to_path_buf(), target_path);
    let mut guard = TerminalGuard::enter()?;
    loop {
        guard.terminal.draw(|frame| state.render(frame))?;
        if let Event::Key(key) = event::read()? {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if is_ctrl_c(key) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            if let Some(outcome) = state.handle_key(key) {
                return Ok(outcome);
            }
        }
    }
}

fn is_ctrl_c(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c')
}

struct ProfilePickerState {
    profiles: Vec<String>,
    selected: usize,
    allow_use: bool,
    creating_name: Option<String>,
    error: Option<String>,
}

impl ProfilePickerState {
    fn new(profiles: &[String], default_name: &str, allow_use: bool) -> Self {
        let mut items = profiles.to_vec();
        if !items.iter().any(|name| name == "default") {
            items.insert(0, "default".to_string());
        }
        if !default_name.is_empty() && !items.iter().any(|name| name == default_name) {
            items.insert(0, default_name.to_string());
        }
        let selected = items
            .iter()
            .position(|name| name == default_name)
            .unwrap_or(0);
        Self {
            profiles: items,
            selected,
            allow_use,
            creating_name: None,
            error: None,
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Option<ProfilePickOutcome> {
        if let Some(buffer) = &mut self.creating_name {
            match key.code {
                KeyCode::Esc => {
                    self.creating_name = None;
                    self.error = None;
                }
                KeyCode::Enter => {
                    let name = buffer.trim().to_string();
                    match validate_profile_name(&name) {
                        Ok(()) if self.profiles.iter().any(|existing| existing == &name) => {
                            self.error = Some(format!(
                                "profile `{name}` already exists; select it and press `e` to edit"
                            ));
                        }
                        Ok(()) => return Some(ProfilePickOutcome::Create(name)),
                        Err(err) => self.error = Some(err.to_string()),
                    }
                }
                KeyCode::Backspace => {
                    buffer.pop();
                    self.error = None;
                }
                KeyCode::Char(ch) => {
                    buffer.push(ch);
                    self.error = None;
                }
                _ => {}
            }
            return None;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(ProfilePickOutcome::Cancel),
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.profiles.is_empty() {
                    self.selected = (self.selected + 1).min(self.profiles.len() - 1);
                }
                None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                None
            }
            KeyCode::Enter => {
                let name = self.profiles.get(self.selected)?.clone();
                if self.allow_use {
                    Some(ProfilePickOutcome::Use(name))
                } else {
                    Some(ProfilePickOutcome::Edit(name))
                }
            }
            KeyCode::Char('e') => {
                let name = self.profiles.get(self.selected)?.clone();
                Some(ProfilePickOutcome::Edit(name))
            }
            KeyCode::Char('n') => {
                self.creating_name = Some(String::new());
                self.error = None;
                None
            }
            _ => None,
        }
    }

    fn render(&self, frame: &mut ratatui::Frame) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(5), Constraint::Length(3)])
            .split(frame.area());

        let items: Vec<_> = self
            .profiles
            .iter()
            .map(|name| ListItem::new(name.as_str()))
            .collect();
        let mut list_state = ListState::default();
        list_state.select(Some(self.selected));
        let title = if self.allow_use {
            "select quality profile"
        } else {
            "select quality profile to edit"
        };
        let list = List::new(items)
            .block(Block::default().title(title).borders(Borders::ALL))
            .highlight_symbol("> ")
            .highlight_style(Style::default().add_modifier(Modifier::BOLD));
        frame.render_stateful_widget(list, chunks[0], &mut list_state);

        let help = if self.allow_use {
            "up/down: move  enter: use  e: edit  n: new profile  esc: cancel"
        } else {
            "up/down: move  enter/e: edit  n: new profile  esc: cancel"
        };
        frame.render_widget(
            Paragraph::new(help).block(Block::default().borders(Borders::ALL)),
            chunks[1],
        );

        if let Some(buffer) = &self.creating_name {
            render_text_prompt(
                frame,
                "new profile name",
                buffer,
                self.error.as_deref(),
                "enter: create  esc: cancel",
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Constraints,
    Gate,
    Weights,
    Fidelity,
    SizeReduction,
}

impl Section {
    const ALL: &[Self] = &[
        Self::Constraints,
        Self::Gate,
        Self::Weights,
        Self::Fidelity,
        Self::SizeReduction,
    ];

    fn index(self) -> usize {
        match self {
            Self::Constraints => 0,
            Self::Gate => 1,
            Self::Weights => 2,
            Self::Fidelity => 3,
            Self::SizeReduction => 4,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Constraints => "1:Constraints",
            Self::Gate => "2:Gate",
            Self::Weights => "3:Weights",
            Self::Fidelity => "4:Fidelity",
            Self::SizeReduction => "5:Size",
        }
    }

    fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone)]
enum Modal {
    ConstraintForm {
        edit_index: Option<usize>,
        field: usize,
        id: String,
        metric_idx: usize,
        statistic: String,
        op_idx: usize,
        value: String,
        error: Option<String>,
    },
    GateInput {
        expression: String,
        error: Option<String>,
    },
    WeightForm {
        edit_index: Option<usize>,
        field: usize,
        metric_idx: usize,
        statistic: String,
        weight: String,
        low: String,
        high: String,
        direction: MetricDirection,
        error: Option<String>,
    },
    FidelityForm {
        edit_index: Option<usize>,
        field: usize,
        dimension: String,
        class: String,
        strength: RequirementStrength,
        error: Option<String>,
    },
    SizeReductionInput {
        is_percent: bool,
        value: String,
        error: Option<String>,
    },
    SaveAsPrompt {
        name: String,
        confirm_overwrite: Option<String>,
        error: Option<String>,
    },
    ConfirmDiscard,
}

pub(crate) struct ProfileEditorState {
    profile: QualityProfile,
    profiles_dir: PathBuf,
    target_path: Option<PathBuf>,
    section: Section,
    selected_row: [usize; 5],
    gate_auto_and: bool,
    custom_gate_text: String,
    dirty: bool,
    saved_path: Option<PathBuf>,
    status_message: Option<String>,
    modal: Option<Modal>,
}

impl ProfileEditorState {
    #[cfg(test)]
    pub(crate) fn new(profile: QualityProfile, profiles_dir: PathBuf) -> Self {
        Self::new_with_path(profile, profiles_dir, None)
    }

    pub(crate) fn new_with_path(
        profile: QualityProfile,
        profiles_dir: PathBuf,
        target_path: Option<PathBuf>,
    ) -> Self {
        let auto_gate = default_all_and(&profile.constraints);
        let gate_auto_and = profile.gate == auto_gate;
        let custom_gate_text = if gate_auto_and || profile.gate == BoolExpr::Accept {
            String::new()
        } else {
            profile.gate.to_string()
        };
        Self {
            profile,
            profiles_dir,
            target_path,
            section: Section::Constraints,
            selected_row: [0; 5],
            gate_auto_and,
            custom_gate_text,
            dirty: false,
            saved_path: None,
            status_message: None,
            modal: None,
        }
    }

    fn current_validation(&self) -> Result<(), String> {
        let mut candidate = self.profile.clone();
        if !self.gate_auto_and {
            let trimmed = self.custom_gate_text.trim();
            if trimmed.is_empty() {
                if !candidate.constraints.is_empty() {
                    return Err("custom gate expression is empty".to_string());
                }
                candidate.gate = BoolExpr::Accept;
            } else {
                candidate.gate = BoolExpr::parse(trimmed).map_err(|err| err.to_string())?;
            }
        }
        candidate.validate().map_err(|err| err.to_string())
    }

    fn sync_auto_gate(&mut self) {
        if self.gate_auto_and {
            self.profile.gate = default_all_and(&self.profile.constraints);
        }
    }

    fn save_current(&mut self) {
        if let Err(err) = self.current_validation() {
            self.status_message = Some(format!("Cannot save: {err}"));
            return;
        }
        let result = if let Some(path) = self.target_path.clone() {
            self.profile.save_to_path(&path).map(|()| path)
        } else {
            self.profile.save(&self.profiles_dir)
        };
        match result {
            Ok(path) => {
                self.dirty = false;
                self.status_message = Some(format!("Saved {}", path.display()));
                self.target_path = Some(path.clone());
                self.saved_path = Some(path);
            }
            Err(err) => {
                self.status_message = Some(format!("Save failed: {err}"));
            }
        }
    }

    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> Option<ProfileEditOutcome> {
        if self.modal.is_some() {
            return self.handle_modal_key(key);
        }
        self.status_message = None;

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            self.save_current();
            return None;
        }

        match key.code {
            KeyCode::Tab => self.section = self.section.next(),
            KeyCode::BackTab => self.section = self.section.prev(),
            KeyCode::Char('1') => self.section = Section::Constraints,
            KeyCode::Char('2') => self.section = Section::Gate,
            KeyCode::Char('3') => self.section = Section::Weights,
            KeyCode::Char('4') => self.section = Section::Fidelity,
            KeyCode::Char('5') => self.section = Section::SizeReduction,
            KeyCode::Char('s') => self.save_current(),
            KeyCode::Char('S') | KeyCode::Char('A') => {
                self.modal = Some(Modal::SaveAsPrompt {
                    name: self.profile.name.clone(),
                    confirm_overwrite: None,
                    error: None,
                });
            }
            KeyCode::Char('R') => {
                let name = self.profile.name.clone();
                self.profile = QualityProfile::default_named(&name);
                self.gate_auto_and = true;
                self.sync_auto_gate();
                self.selected_row = [0; 5];
                self.dirty = true;
                self.status_message = Some("Reset to built-in default (unsaved)".to_string());
            }
            KeyCode::Char('q') | KeyCode::Esc => {
                if self.dirty {
                    self.modal = Some(Modal::ConfirmDiscard);
                } else {
                    return Some(ProfileEditOutcome {
                        profile: self.profile.clone(),
                        saved_path: self.saved_path.clone(),
                    });
                }
            }
            _ => self.handle_section_key(key),
        }
        None
    }

    fn handle_section_key(&mut self, key: KeyEvent) {
        let idx = self.section.index();
        match self.section {
            Section::Constraints => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    if !self.profile.constraints.is_empty() {
                        self.selected_row[idx] =
                            (self.selected_row[idx] + 1).min(self.profile.constraints.len() - 1);
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.selected_row[idx] = self.selected_row[idx].saturating_sub(1);
                }
                KeyCode::Char('a') => {
                    let next_id = format!("rule_{}", self.profile.constraints.len() + 1);
                    self.modal = Some(Modal::ConstraintForm {
                        edit_index: None,
                        field: 0,
                        id: next_id,
                        metric_idx: 0,
                        statistic: "mean".to_string(),
                        op_idx: 0,
                        value: "95.0".to_string(),
                        error: None,
                    });
                }
                KeyCode::Enter => {
                    if let Some(item) = self.profile.constraints.get(self.selected_row[idx]) {
                        let metric_idx = KNOWN_METRICS
                            .iter()
                            .position(|m| *m == item.metric)
                            .unwrap_or(0);
                        let op_idx = Comparator::ALL
                            .iter()
                            .position(|op| *op == item.op)
                            .unwrap_or(0);
                        self.modal = Some(Modal::ConstraintForm {
                            edit_index: Some(self.selected_row[idx]),
                            field: 0,
                            id: item.id.clone(),
                            metric_idx,
                            statistic: item.statistic.to_string(),
                            op_idx,
                            value: item.value.to_string(),
                            error: None,
                        });
                    }
                }
                KeyCode::Char('d') | KeyCode::Delete
                    if self.selected_row[idx] < self.profile.constraints.len() =>
                {
                    self.profile.constraints.remove(self.selected_row[idx]);
                    if self.selected_row[idx] >= self.profile.constraints.len() {
                        self.selected_row[idx] = self.profile.constraints.len().saturating_sub(1);
                    }
                    self.sync_auto_gate();
                    self.dirty = true;
                }
                _ => {}
            },
            Section::Gate => match key.code {
                KeyCode::Char('m') | KeyCode::Char(' ') => {
                    self.gate_auto_and = !self.gate_auto_and;
                    if self.gate_auto_and {
                        self.sync_auto_gate();
                    } else if self.custom_gate_text.trim().is_empty() {
                        if self.profile.gate != BoolExpr::Accept {
                            self.custom_gate_text = self.profile.gate.to_string();
                        }
                    } else if let Ok(parsed) = BoolExpr::parse(self.custom_gate_text.trim()) {
                        self.profile.gate = parsed;
                    }
                    self.dirty = true;
                }
                KeyCode::Enter => {
                    let initial = if self.gate_auto_and && self.custom_gate_text.is_empty() {
                        if self.profile.gate == BoolExpr::Accept {
                            String::new()
                        } else {
                            self.profile.gate.to_string()
                        }
                    } else {
                        self.custom_gate_text.clone()
                    };
                    self.modal = Some(Modal::GateInput {
                        expression: initial,
                        error: None,
                    });
                }
                _ => {}
            },
            Section::Weights => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    if !self.profile.weights.is_empty() {
                        self.selected_row[idx] =
                            (self.selected_row[idx] + 1).min(self.profile.weights.len() - 1);
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.selected_row[idx] = self.selected_row[idx].saturating_sub(1);
                }
                KeyCode::Char('a') => {
                    self.modal = Some(Modal::WeightForm {
                        edit_index: None,
                        field: 0,
                        metric_idx: 0,
                        statistic: "mean".to_string(),
                        weight: "1.0".to_string(),
                        low: "80.0".to_string(),
                        high: "100.0".to_string(),
                        direction: MetricDirection::HigherIsBetter,
                        error: None,
                    });
                }
                KeyCode::Enter => {
                    if let Some(item) = self.profile.weights.get(self.selected_row[idx]) {
                        let metric_idx = KNOWN_METRICS
                            .iter()
                            .position(|m| *m == item.metric)
                            .unwrap_or(0);
                        self.modal = Some(Modal::WeightForm {
                            edit_index: Some(self.selected_row[idx]),
                            field: 0,
                            metric_idx,
                            statistic: item.statistic.to_string(),
                            weight: item.weight.to_string(),
                            low: item.low.to_string(),
                            high: item.high.to_string(),
                            direction: item.direction,
                            error: None,
                        });
                    }
                }
                KeyCode::Char('d') | KeyCode::Delete
                    if self.selected_row[idx] < self.profile.weights.len() =>
                {
                    self.profile.weights.remove(self.selected_row[idx]);
                    if self.selected_row[idx] >= self.profile.weights.len() {
                        self.selected_row[idx] = self.profile.weights.len().saturating_sub(1);
                    }
                    self.dirty = true;
                }
                _ => {}
            },
            Section::Fidelity => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    if !self.profile.fidelity.is_empty() {
                        self.selected_row[idx] =
                            (self.selected_row[idx] + 1).min(self.profile.fidelity.len() - 1);
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.selected_row[idx] = self.selected_row[idx].saturating_sub(1);
                }
                KeyCode::Char('a') => {
                    self.modal = Some(Modal::FidelityForm {
                        edit_index: None,
                        field: 0,
                        dimension: "chroma".to_string(),
                        class: "full-chroma".to_string(),
                        strength: RequirementStrength::Preferred,
                        error: None,
                    });
                }
                KeyCode::Enter => {
                    if let Some(item) = self.profile.fidelity.get(self.selected_row[idx]) {
                        self.modal = Some(Modal::FidelityForm {
                            edit_index: Some(self.selected_row[idx]),
                            field: 0,
                            dimension: item.dimension.clone(),
                            class: item.class.clone(),
                            strength: item.strength,
                            error: None,
                        });
                    }
                }
                KeyCode::Char('d') | KeyCode::Delete
                    if self.selected_row[idx] < self.profile.fidelity.len() =>
                {
                    self.profile.fidelity.remove(self.selected_row[idx]);
                    if self.selected_row[idx] >= self.profile.fidelity.len() {
                        self.selected_row[idx] = self.profile.fidelity.len().saturating_sub(1);
                    }
                    self.dirty = true;
                }
                _ => {}
            },
            Section::SizeReduction => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    self.selected_row[idx] = (self.selected_row[idx] + 1).min(1);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.selected_row[idx] = self.selected_row[idx].saturating_sub(1);
                }
                KeyCode::Enter => {
                    let is_percent = self.selected_row[idx] == 0;
                    let value = if is_percent {
                        self.profile
                            .size_reduction
                            .percent
                            .map(|v| v.to_string())
                            .unwrap_or_default()
                    } else {
                        self.profile
                            .size_reduction
                            .bytes
                            .map(|v| v.to_string())
                            .unwrap_or_default()
                    };
                    self.modal = Some(Modal::SizeReductionInput {
                        is_percent,
                        value,
                        error: None,
                    });
                }
                KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace => {
                    if self.selected_row[idx] == 0 {
                        self.profile.size_reduction.percent = None;
                    } else {
                        self.profile.size_reduction.bytes = None;
                    }
                    self.dirty = true;
                }
                _ => {}
            },
        }
    }

    fn handle_modal_key(&mut self, key: KeyEvent) -> Option<ProfileEditOutcome> {
        let mut modal = self.modal.take()?;
        let mut keep_modal = true;
        let mut exit_outcome = None;

        match &mut modal {
            Modal::ConfirmDiscard => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    keep_modal = false;
                    exit_outcome = Some(ProfileEditOutcome {
                        profile: self.profile.clone(),
                        saved_path: self.saved_path.clone(),
                    });
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    keep_modal = false;
                }
                _ => {}
            },
            Modal::SaveAsPrompt {
                name,
                confirm_overwrite,
                error,
            } => match key.code {
                KeyCode::Esc => keep_modal = false,
                KeyCode::Enter => {
                    let new_name = name.trim().to_string();
                    let destination = self.profiles_dir.join(format!("{new_name}.kdl"));
                    if let Err(err) = validate_profile_name(&new_name) {
                        *confirm_overwrite = None;
                        *error = Some(err.to_string());
                    } else if destination.exists()
                        && self.target_path.as_deref() != Some(destination.as_path())
                        && confirm_overwrite.as_deref() != Some(new_name.as_str())
                    {
                        *confirm_overwrite = Some(new_name.clone());
                        *error = Some(format!(
                            "Profile `{new_name}` already exists. Press Enter again to overwrite."
                        ));
                    } else {
                        let old_name = std::mem::replace(&mut self.profile.name, new_name);
                        if let Err(err) = self.current_validation() {
                            self.profile.name = old_name;
                            *error = Some(err);
                        } else {
                            match self.profile.save(&self.profiles_dir) {
                                Ok(path) => {
                                    self.dirty = false;
                                    self.status_message = Some(format!("Saved {}", path.display()));
                                    self.target_path = Some(path.clone());
                                    self.saved_path = Some(path);
                                    keep_modal = false;
                                }
                                Err(err) => {
                                    self.profile.name = old_name;
                                    *error = Some(err.to_string());
                                }
                            }
                        }
                    }
                }
                KeyCode::Backspace => {
                    name.pop();
                    *confirm_overwrite = None;
                    *error = None;
                }
                KeyCode::Char(ch) => {
                    name.push(ch);
                    *confirm_overwrite = None;
                    *error = None;
                }
                _ => {}
            },
            Modal::ConstraintForm {
                edit_index,
                field,
                id,
                metric_idx,
                statistic,
                op_idx,
                value,
                error,
            } => match key.code {
                KeyCode::Esc => keep_modal = false,
                KeyCode::Down | KeyCode::Tab => *field = (*field + 1) % 5,
                KeyCode::Up | KeyCode::BackTab => *field = (*field + 4) % 5,
                KeyCode::Right if *field == 1 => {
                    *metric_idx = (*metric_idx + 1) % KNOWN_METRICS.len();
                    *error = None;
                }
                KeyCode::Left if *field == 1 => {
                    *metric_idx = (*metric_idx + KNOWN_METRICS.len() - 1) % KNOWN_METRICS.len();
                    *error = None;
                }
                KeyCode::Right if *field == 3 => {
                    *op_idx = (*op_idx + 1) % Comparator::ALL.len();
                    *error = None;
                }
                KeyCode::Left if *field == 3 => {
                    *op_idx = (*op_idx + Comparator::ALL.len() - 1) % Comparator::ALL.len();
                    *error = None;
                }
                KeyCode::Char(' ') if *field == 1 => {
                    *metric_idx = (*metric_idx + 1) % KNOWN_METRICS.len();
                    *error = None;
                }
                KeyCode::Char(' ') if *field == 3 => {
                    *op_idx = (*op_idx + 1) % Comparator::ALL.len();
                    *error = None;
                }
                KeyCode::Backspace => {
                    match *field {
                        0 => {
                            id.pop();
                        }
                        2 => {
                            statistic.pop();
                        }
                        4 => {
                            value.pop();
                        }
                        _ => {}
                    }
                    *error = None;
                }
                KeyCode::Char(ch) => {
                    match *field {
                        0 => id.push(ch),
                        2 => statistic.push(ch),
                        4 => value.push(ch),
                        _ => {}
                    }
                    *error = None;
                }
                KeyCode::Enter => {
                    let parsed = (|| -> Result<MetricConstraint, String> {
                        let trimmed_id = id.trim();
                        validate_constraint_id(trimmed_id).map_err(|e| e.to_string())?;
                        let duplicate = self
                            .profile
                            .constraints
                            .iter()
                            .enumerate()
                            .any(|(i, c)| Some(i) != *edit_index && c.id == trimmed_id);
                        if duplicate {
                            return Err(format!("duplicate constraint id `{trimmed_id}`"));
                        }
                        let stat =
                            MetricStat::parse(statistic.trim()).map_err(|e| e.to_string())?;
                        let num: f64 = value
                            .trim()
                            .parse()
                            .map_err(|_| "value must be a number".to_string())?;
                        if !num.is_finite() {
                            return Err("value must be finite".to_string());
                        }
                        Ok(MetricConstraint {
                            id: trimmed_id.to_string(),
                            metric: KNOWN_METRICS[*metric_idx].to_string(),
                            statistic: stat,
                            op: Comparator::ALL[*op_idx].clone(),
                            value: num,
                        })
                    })();
                    match parsed {
                        Ok(constraint) => {
                            if let Some(i) = *edit_index {
                                self.profile.constraints[i] = constraint;
                            } else {
                                self.profile.constraints.push(constraint);
                                self.selected_row[Section::Constraints.index()] =
                                    self.profile.constraints.len() - 1;
                            }
                            self.sync_auto_gate();
                            self.dirty = true;
                            keep_modal = false;
                        }
                        Err(err) => *error = Some(err),
                    }
                }
                _ => {}
            },
            Modal::GateInput { expression, error } => match key.code {
                KeyCode::Esc => keep_modal = false,
                KeyCode::Backspace => {
                    expression.pop();
                    *error = None;
                }
                KeyCode::Char(ch) => {
                    expression.push(ch);
                    *error = None;
                }
                KeyCode::Enter => {
                    let trimmed = expression.trim();
                    if trimmed.is_empty() {
                        if self.profile.constraints.is_empty() {
                            self.profile.gate = BoolExpr::Accept;
                            self.custom_gate_text.clear();
                            self.gate_auto_and = false;
                            self.dirty = true;
                            keep_modal = false;
                        } else {
                            *error = Some("gate expression cannot be empty".to_string());
                        }
                    } else {
                        match BoolExpr::parse(trimmed) {
                            Ok(parsed) => {
                                let ids: std::collections::HashSet<&str> = self
                                    .profile
                                    .constraints
                                    .iter()
                                    .map(|c| c.id.as_str())
                                    .collect();
                                if let Some(missing) = parsed
                                    .referenced_constraints()
                                    .into_iter()
                                    .find(|id| !ids.contains(id))
                                {
                                    *error = Some(format!(
                                        "gate references unknown constraint `{missing}`"
                                    ));
                                } else {
                                    self.profile.gate = parsed;
                                    self.custom_gate_text = trimmed.to_string();
                                    self.gate_auto_and = false;
                                    self.dirty = true;
                                    keep_modal = false;
                                }
                            }
                            Err(err) => *error = Some(err.to_string()),
                        }
                    }
                }
                _ => {}
            },
            Modal::WeightForm {
                edit_index,
                field,
                metric_idx,
                statistic,
                weight,
                low,
                high,
                direction,
                error,
            } => match key.code {
                KeyCode::Esc => keep_modal = false,
                KeyCode::Down | KeyCode::Tab => *field = (*field + 1) % 6,
                KeyCode::Up | KeyCode::BackTab => *field = (*field + 5) % 6,
                KeyCode::Right | KeyCode::Char(' ') if *field == 0 => {
                    *metric_idx = (*metric_idx + 1) % KNOWN_METRICS.len();
                    *error = None;
                }
                KeyCode::Left if *field == 0 => {
                    *metric_idx = (*metric_idx + KNOWN_METRICS.len() - 1) % KNOWN_METRICS.len();
                    *error = None;
                }
                KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if *field == 5 => {
                    *direction = match *direction {
                        MetricDirection::HigherIsBetter => MetricDirection::LowerIsBetter,
                        MetricDirection::LowerIsBetter => MetricDirection::HigherIsBetter,
                    };
                    *error = None;
                }
                KeyCode::Backspace => {
                    match *field {
                        1 => {
                            statistic.pop();
                        }
                        2 => {
                            weight.pop();
                        }
                        3 => {
                            low.pop();
                        }
                        4 => {
                            high.pop();
                        }
                        _ => {}
                    }
                    *error = None;
                }
                KeyCode::Char(ch) => {
                    match *field {
                        1 => statistic.push(ch),
                        2 => weight.push(ch),
                        3 => low.push(ch),
                        4 => high.push(ch),
                        _ => {}
                    }
                    *error = None;
                }
                KeyCode::Enter => {
                    let parsed = (|| -> Result<MetricWeight, String> {
                        let stat =
                            MetricStat::parse(statistic.trim()).map_err(|e| e.to_string())?;
                        let w: f64 = weight
                            .trim()
                            .parse()
                            .map_err(|_| "weight must be a number".to_string())?;
                        let lo: f64 = low
                            .trim()
                            .parse()
                            .map_err(|_| "low anchor must be a number".to_string())?;
                        let hi: f64 = high
                            .trim()
                            .parse()
                            .map_err(|_| "high anchor must be a number".to_string())?;
                        if !w.is_finite() || w <= 0.0 {
                            return Err("weight must be positive".to_string());
                        }
                        if !lo.is_finite() || !hi.is_finite() || lo == hi {
                            return Err("low and high anchors must be finite and distinct".into());
                        }
                        Ok(MetricWeight {
                            metric: KNOWN_METRICS[*metric_idx].to_string(),
                            statistic: stat,
                            weight: w,
                            low: lo,
                            high: hi,
                            direction: *direction,
                        })
                    })();
                    match parsed {
                        Ok(entry) => {
                            if let Some(i) = *edit_index {
                                self.profile.weights[i] = entry;
                            } else {
                                self.profile.weights.push(entry);
                                self.selected_row[Section::Weights.index()] =
                                    self.profile.weights.len() - 1;
                            }
                            self.dirty = true;
                            keep_modal = false;
                        }
                        Err(err) => *error = Some(err),
                    }
                }
                _ => {}
            },
            Modal::FidelityForm {
                edit_index,
                field,
                dimension,
                class,
                strength,
                error,
            } => match key.code {
                KeyCode::Esc => keep_modal = false,
                KeyCode::Down | KeyCode::Tab => *field = (*field + 1) % 3,
                KeyCode::Up | KeyCode::BackTab => *field = (*field + 2) % 3,
                KeyCode::Left | KeyCode::Right if *field == 0 => {
                    *dimension = cycle_preset(dimension, FIDELITY_DIMENSIONS).to_string();
                    if dimension == "chroma" && !CHROMA_CLASSES.contains(&class.as_str()) {
                        *class = CHROMA_CLASSES[0].to_string();
                    } else if dimension == "bit-depth"
                        && !BIT_DEPTH_CLASSES.contains(&class.as_str())
                    {
                        *class = BIT_DEPTH_CLASSES[1].to_string();
                    }
                    *error = None;
                }
                KeyCode::Left | KeyCode::Right if *field == 1 => {
                    let presets = if dimension == "bit-depth" {
                        BIT_DEPTH_CLASSES
                    } else {
                        CHROMA_CLASSES
                    };
                    *class = cycle_preset(class, presets).to_string();
                    *error = None;
                }
                KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if *field == 2 => {
                    *strength = match *strength {
                        RequirementStrength::Required => RequirementStrength::Preferred,
                        RequirementStrength::Preferred => RequirementStrength::Required,
                    };
                    *error = None;
                }
                KeyCode::Backspace => {
                    match *field {
                        0 => {
                            dimension.pop();
                        }
                        1 => {
                            class.pop();
                        }
                        _ => {}
                    }
                    *error = None;
                }
                KeyCode::Char(ch) => {
                    match *field {
                        0 => dimension.push(ch),
                        1 => class.push(ch),
                        _ => {}
                    }
                    *error = None;
                }
                KeyCode::Enter => {
                    let dim = dimension.trim();
                    let cls = class.trim();
                    if let Err(err) = validate_fidelity_entry(dim, cls) {
                        *error = Some(err);
                    } else {
                        let req = FidelityRequirement {
                            dimension: dim.to_string(),
                            class: cls.to_string(),
                            strength: *strength,
                        };
                        if let Some(i) = *edit_index {
                            self.profile.fidelity[i] = req;
                        } else {
                            self.profile.fidelity.push(req);
                            self.selected_row[Section::Fidelity.index()] =
                                self.profile.fidelity.len() - 1;
                        }
                        self.dirty = true;
                        keep_modal = false;
                    }
                }
                _ => {}
            },
            Modal::SizeReductionInput {
                is_percent,
                value,
                error,
            } => match key.code {
                KeyCode::Esc => keep_modal = false,
                KeyCode::Backspace => {
                    value.pop();
                    *error = None;
                }
                KeyCode::Char(ch) => {
                    value.push(ch);
                    *error = None;
                }
                KeyCode::Enter => {
                    let trimmed = value.trim();
                    if *is_percent {
                        if trimmed.is_empty() {
                            self.profile.size_reduction.percent = None;
                            self.dirty = true;
                            keep_modal = false;
                        } else {
                            match trimmed.parse::<f64>() {
                                Ok(v) if v.is_finite() && v >= 0.0 => {
                                    self.profile.size_reduction.percent = Some(v);
                                    self.dirty = true;
                                    keep_modal = false;
                                }
                                _ => {
                                    *error = Some(
                                        "percent must be a non-negative number (or empty)"
                                            .to_string(),
                                    );
                                }
                            }
                        }
                    } else if trimmed.is_empty() {
                        self.profile.size_reduction.bytes = None;
                        self.dirty = true;
                        keep_modal = false;
                    } else {
                        match trimmed.parse::<u64>() {
                            Ok(v) => {
                                self.profile.size_reduction.bytes = Some(v);
                                self.dirty = true;
                                keep_modal = false;
                            }
                            Err(_) => {
                                *error = Some(
                                    "bytes must be a non-negative integer (or empty)".to_string(),
                                );
                            }
                        }
                    }
                }
                _ => {}
            },
        }

        if keep_modal {
            self.modal = Some(modal);
        }
        exit_outcome
    }

    fn render(&self, frame: &mut ratatui::Frame) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(8),
                Constraint::Length(3),
                Constraint::Length(3),
            ])
            .split(frame.area());

        let dirty_mark = if self.dirty { "*" } else { "" };
        let tab_titles: Vec<Line> = Section::ALL.iter().map(|s| Line::from(s.title())).collect();
        let tabs = Tabs::new(tab_titles)
            .select(self.section.index())
            .block(
                Block::default()
                    .title(format!(
                        "quality profile: {}{dirty_mark}",
                        self.profile.name
                    ))
                    .borders(Borders::ALL),
            )
            .highlight_style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );
        frame.render_widget(tabs, chunks[0]);

        self.render_section(frame, chunks[1]);

        let (status_line, status_color) = match (&self.status_message, self.current_validation()) {
            (Some(msg), Ok(())) => (msg.clone(), Color::Green),
            (Some(msg), Err(_)) => (msg.clone(), Color::Red),
            (None, Ok(())) => ("Valid quality profile".to_string(), Color::Green),
            (None, Err(err)) => (format!("Validation error: {err}"), Color::Red),
        };
        frame.render_widget(
            Paragraph::new(Span::styled(status_line, Style::default().fg(status_color)))
                .block(Block::default().title("status").borders(Borders::ALL)),
            chunks[2],
        );

        let help = match self.section {
            Section::Gate => {
                "tab/1-5: section  m/space: toggle auto-AND/custom  enter: edit expr  s: save  S: save-as  R: reset  q: quit"
            }
            Section::SizeReduction => {
                "tab/1-5: section  up/down: move  enter: edit  d: clear  s: save  S: save-as  R: reset  q: quit"
            }
            _ => {
                "tab/1-5: section  up/down: move  a: add  enter: edit  d: delete  s: save  S: save-as  R: reset  q: quit"
            }
        };
        frame.render_widget(
            Paragraph::new(help).block(Block::default().borders(Borders::ALL)),
            chunks[3],
        );

        if let Some(modal) = &self.modal {
            self.render_modal(frame, modal);
        }
    }

    fn render_section(&self, frame: &mut ratatui::Frame, area: Rect) {
        let idx = self.section.index();
        match self.section {
            Section::Constraints => {
                let items: Vec<_> = if self.profile.constraints.is_empty() {
                    vec![ListItem::new("(no metric constraints — press `a` to add)")]
                } else {
                    self.profile
                        .constraints
                        .iter()
                        .map(|c| {
                            ListItem::new(format!(
                                "{:<16} {:<16} {:<8} {:<3} {}",
                                c.id, c.metric, c.statistic, c.op, c.value
                            ))
                        })
                        .collect()
                };
                render_selectable_list(
                    frame,
                    area,
                    "metric constraints",
                    items,
                    self.selected_row[idx],
                );
            }
            Section::Gate => {
                let mode = if self.gate_auto_and {
                    "Auto-AND (all constraints)"
                } else {
                    "Custom expression"
                };
                let expr = if self.gate_auto_and {
                    if self.profile.gate == BoolExpr::Accept {
                        "(accept all — no constraints)".to_string()
                    } else {
                        self.profile.gate.to_string()
                    }
                } else if self.custom_gate_text.is_empty() {
                    "(empty)".to_string()
                } else {
                    self.custom_gate_text.clone()
                };
                let ids: Vec<&str> = self
                    .profile
                    .constraints
                    .iter()
                    .map(|c| c.id.as_str())
                    .collect();
                let ids_text = if ids.is_empty() {
                    "(none)".to_string()
                } else {
                    ids.join(", ")
                };
                let body = vec![
                    Line::from(format!("Mode: {mode}   [press `m` or Space to toggle]")),
                    Line::from(""),
                    Line::from(format!("Expression: {expr}   [press Enter to edit]")),
                    Line::from(""),
                    Line::from(format!("Available constraint IDs: {ids_text}")),
                    Line::from("Operators: and, or, not / !, parentheses ( )"),
                ];
                frame.render_widget(
                    Paragraph::new(body)
                        .wrap(Wrap { trim: false })
                        .block(Block::default().title("boolean gate").borders(Borders::ALL)),
                    area,
                );
            }
            Section::Weights => {
                let items: Vec<_> = if self.profile.weights.is_empty() {
                    vec![ListItem::new(
                        "(no quality score weights — press `a` to add)",
                    )]
                } else {
                    self.profile
                        .weights
                        .iter()
                        .map(|w| {
                            ListItem::new(format!(
                                "{:<16} {:<8} weight={}  range=[{}..{}]  {}",
                                w.metric,
                                w.statistic,
                                w.weight,
                                w.low,
                                w.high,
                                w.direction.as_str()
                            ))
                        })
                        .collect()
                };
                render_selectable_list(
                    frame,
                    area,
                    "quality score weights",
                    items,
                    self.selected_row[idx],
                );
            }
            Section::Fidelity => {
                let items: Vec<_> = if self.profile.fidelity.is_empty() {
                    vec![ListItem::new(
                        "(no fidelity requirements — press `a` to add)",
                    )]
                } else {
                    self.profile
                        .fidelity
                        .iter()
                        .map(|f| {
                            ListItem::new(format!(
                                "{:<14} class={:<16} requirement={}",
                                f.dimension,
                                f.class,
                                f.strength.as_str()
                            ))
                        })
                        .collect()
                };
                render_selectable_list(
                    frame,
                    area,
                    "fidelity requirements",
                    items,
                    self.selected_row[idx],
                );
            }
            Section::SizeReduction => {
                let SizeReductionPolicy { percent, bytes } = self.profile.size_reduction;
                let items = vec![
                    ListItem::new(format!(
                        "percent: {}",
                        percent
                            .map(|v| format!("{v}%"))
                            .unwrap_or_else(|| "(none)".to_string())
                    )),
                    ListItem::new(format!(
                        "bytes:   {}",
                        bytes
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "(none)".to_string())
                    )),
                ];
                render_selectable_list(
                    frame,
                    area,
                    "size reduction policy (original-copy fallback)",
                    items,
                    self.selected_row[idx],
                );
            }
        }
    }

    fn render_modal(&self, frame: &mut ratatui::Frame, modal: &Modal) {
        match modal {
            Modal::ConfirmDiscard => {
                let area = centered_rect(56, 25, frame.area());
                frame.render_widget(Clear, area);
                let text = vec![
                    Line::from("You have unsaved changes."),
                    Line::from(""),
                    Line::from("Press `y` to discard and exit, or `n`/`Esc` to stay."),
                ];
                frame.render_widget(
                    Paragraph::new(text).wrap(Wrap { trim: false }).block(
                        Block::default()
                            .title("unsaved changes")
                            .borders(Borders::ALL),
                    ),
                    area,
                );
            }
            Modal::SaveAsPrompt { name, error, .. } => {
                render_text_prompt(
                    frame,
                    "save profile as",
                    name,
                    error.as_deref(),
                    "enter: save  esc: cancel",
                );
            }
            Modal::GateInput { expression, error } => {
                render_text_prompt(
                    frame,
                    "custom gate expression",
                    expression,
                    error.as_deref(),
                    "enter: apply  esc: cancel",
                );
            }
            Modal::SizeReductionInput {
                is_percent,
                value,
                error,
            } => {
                let title = if *is_percent {
                    "size_reduction percent (empty to clear)"
                } else {
                    "size_reduction bytes (empty to clear)"
                };
                render_text_prompt(
                    frame,
                    title,
                    value,
                    error.as_deref(),
                    "enter: apply  esc: cancel",
                );
            }
            Modal::ConstraintForm {
                edit_index,
                field,
                id,
                metric_idx,
                statistic,
                op_idx,
                value,
                error,
            } => {
                let title = if edit_index.is_some() {
                    "edit metric constraint"
                } else {
                    "add metric constraint"
                };
                let rows = [
                    ("id", id.clone(), "type"),
                    (
                        "metric",
                        KNOWN_METRICS[*metric_idx].to_string(),
                        "left/right",
                    ),
                    ("statistic", statistic.clone(), "mean/median/min/max/p05"),
                    (
                        "op",
                        Comparator::ALL[*op_idx].as_str().to_string(),
                        "left/right",
                    ),
                    ("value", value.clone(), "number"),
                ];
                render_form_modal(frame, title, &rows, *field, error.as_deref());
            }
            Modal::WeightForm {
                edit_index,
                field,
                metric_idx,
                statistic,
                weight,
                low,
                high,
                direction,
                error,
            } => {
                let title = if edit_index.is_some() {
                    "edit quality score weight"
                } else {
                    "add quality score weight"
                };
                let rows = [
                    (
                        "metric",
                        KNOWN_METRICS[*metric_idx].to_string(),
                        "left/right",
                    ),
                    ("statistic", statistic.clone(), "mean/median/min/max/p05"),
                    ("weight", weight.clone(), "positive number"),
                    ("low", low.clone(), "number"),
                    ("high", high.clone(), "number != low"),
                    ("direction", direction.as_str().to_string(), "left/right"),
                ];
                render_form_modal(frame, title, &rows, *field, error.as_deref());
            }
            Modal::FidelityForm {
                edit_index,
                field,
                dimension,
                class,
                strength,
                error,
            } => {
                let title = if edit_index.is_some() {
                    "edit fidelity requirement"
                } else {
                    "add fidelity requirement"
                };
                let rows = [
                    ("dimension", dimension.clone(), "type or left/right"),
                    ("class", class.clone(), "type or left/right"),
                    ("requirement", strength.as_str().to_string(), "left/right"),
                ];
                render_form_modal(frame, title, &rows, *field, error.as_deref());
            }
        }
    }
}

fn validate_fidelity_entry(dimension: &str, class: &str) -> Result<(), String> {
    match dimension {
        "chroma" => {
            if CHROMA_CLASSES.contains(&class) {
                Ok(())
            } else {
                Err(format!(
                    "chroma class must be one of: {}",
                    CHROMA_CLASSES.join(", ")
                ))
            }
        }
        "bit-depth" | "bit_depth" | "bitdepth" => {
            let digits: String = class.chars().filter(|ch| ch.is_ascii_digit()).collect();
            if digits.parse::<u32>().is_ok_and(|bits| bits > 0) {
                Ok(())
            } else {
                Err("bit-depth class must include a positive bit depth (e.g. 8bit, 10bit)".into())
            }
        }
        _ => Err("fidelity dimension must be `chroma` or `bit-depth`".to_string()),
    }
}

fn default_all_and(constraints: &[MetricConstraint]) -> BoolExpr {
    let ids: Vec<&str> = constraints.iter().map(|c| c.id.as_str()).collect();
    BoolExpr::all_and(&ids)
}

fn cycle_preset<'a>(current: &str, presets: &'a [&'a str]) -> &'a str {
    let pos = presets
        .iter()
        .position(|preset| *preset == current)
        .map(|i| (i + 1) % presets.len())
        .unwrap_or(0);
    presets[pos]
}

fn render_selectable_list(
    frame: &mut ratatui::Frame,
    area: Rect,
    title: &str,
    items: Vec<ListItem<'_>>,
    selected: usize,
) {
    let mut state = ListState::default();
    if !items.is_empty() {
        state.select(Some(selected.min(items.len() - 1)));
    }
    let list = List::new(items)
        .block(Block::default().title(title).borders(Borders::ALL))
        .highlight_symbol("> ")
        .highlight_style(Style::default().add_modifier(Modifier::BOLD));
    frame.render_stateful_widget(list, area, &mut state);
}

fn render_text_prompt(
    frame: &mut ratatui::Frame,
    title: &str,
    value: &str,
    error: Option<&str>,
    help: &str,
) {
    let area = centered_rect(64, 30, frame.area());
    frame.render_widget(Clear, area);
    let mut lines = vec![Line::from(format!("> {value}_")), Line::from("")];
    if let Some(err) = error {
        lines.push(Line::from(Span::styled(
            err,
            Style::default().fg(Color::Red),
        )));
    }
    lines.push(Line::from(help));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::default().title(title).borders(Borders::ALL)),
        area,
    );
}

fn render_form_modal(
    frame: &mut ratatui::Frame,
    title: &str,
    rows: &[(&str, String, &str)],
    active: usize,
    error: Option<&str>,
) {
    let area = centered_rect(70, 50, frame.area());
    frame.render_widget(Clear, area);
    let mut lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .map(|(idx, (label, value, hint))| {
            let prefix = if idx == active { "> " } else { "  " };
            let cursor = if idx == active { "_" } else { "" };
            let style = if idx == active {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            Line::from(Span::styled(
                format!("{prefix}{label:<12}: {value}{cursor}   ({hint})"),
                style,
            ))
        })
        .collect();
    lines.push(Line::from(""));
    if let Some(err) = error {
        lines.push(Line::from(Span::styled(
            err,
            Style::default().fg(Color::Red),
        )));
    }
    lines.push(Line::from("up/down/tab: field  enter: apply  esc: cancel"));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::default().title(title).borders(Borders::ALL)),
        area,
    );
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(state: &mut ProfileEditorState, text: &str) {
        for ch in text.chars() {
            state.handle_key(key(KeyCode::Char(ch)));
        }
    }

    #[test]
    fn adding_and_deleting_constraint_updates_auto_gate() {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            ProfileEditorState::new(QualityProfile::default_named("custom"), dir.path().into());
        assert!(state.gate_auto_and);
        assert_eq!(state.profile.constraints.len(), 3);

        // Add a 4th constraint with default form values
        state.handle_key(key(KeyCode::Char('a')));
        state.handle_key(key(KeyCode::Enter));
        assert_eq!(state.profile.constraints.len(), 4);
        assert!(state.profile.gate.to_string().contains("rule_4"));

        // Delete the newly added constraint
        state.handle_key(key(KeyCode::Char('d')));
        assert_eq!(state.profile.constraints.len(), 3);
        assert!(!state.profile.gate.to_string().contains("rule_4"));
    }

    #[test]
    fn toggling_gate_mode_preserves_custom_expression() {
        let dir = tempfile::tempdir().unwrap();
        let mut profile = QualityProfile::default_named("custom");
        profile.gate = BoolExpr::parse("ssim_mean or butter_max").unwrap();
        let mut state = ProfileEditorState::new(profile, dir.path().into());
        assert!(!state.gate_auto_and);

        state.handle_key(key(KeyCode::Char('2')));
        // Toggle to Auto-AND
        state.handle_key(key(KeyCode::Char('m')));
        assert!(state.gate_auto_and);
        assert_eq!(
            state.profile.gate.to_string(),
            "ssim_mean and ssim_p05 and butter_max"
        );

        // Toggle back to Custom: custom expression is restored and saved
        state.handle_key(key(KeyCode::Char('m')));
        assert!(!state.gate_auto_and);
        assert_eq!(state.profile.gate.to_string(), "ssim_mean or butter_max");

        state.handle_key(key(KeyCode::Char('s')));
        let saved = QualityProfile::load(&dir.path().join("custom.kdl")).unwrap();
        assert_eq!(saved.gate.to_string(), "ssim_mean or butter_max");
    }

    #[test]
    fn cancelling_gate_edit_preserves_auto_and() {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            ProfileEditorState::new(QualityProfile::default_named("custom"), dir.path().into());
        assert!(state.gate_auto_and);

        state.handle_key(key(KeyCode::Char('2')));
        state.handle_key(key(KeyCode::Enter));
        state.handle_key(key(KeyCode::Esc));
        assert!(state.gate_auto_and);

        state.handle_key(key(KeyCode::Char('1')));
        state.handle_key(key(KeyCode::Char('a')));
        state.handle_key(key(KeyCode::Enter));
        assert!(state.profile.gate.to_string().contains("rule_4"));
    }

    #[test]
    fn custom_gate_rejects_unknown_constraint_and_saves_valid_expression() {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            ProfileEditorState::new(QualityProfile::default_named("custom"), dir.path().into());

        // Switch to Gate tab and open custom expression modal
        state.handle_key(key(KeyCode::Char('2')));
        state.handle_key(key(KeyCode::Enter));
        for _ in 0..64 {
            state.handle_key(key(KeyCode::Backspace));
        }
        type_text(&mut state, "ssim_mean or missing_id");
        state.handle_key(key(KeyCode::Enter));
        // Modal remains open on unknown constraint
        assert!(state.modal.is_some());

        // Fix expression and apply
        for _ in 0..64 {
            state.handle_key(key(KeyCode::Backspace));
        }
        type_text(&mut state, "ssim_mean or ssim_p05");
        state.handle_key(key(KeyCode::Enter));
        assert!(state.modal.is_none());
        assert_eq!(state.profile.gate.to_string(), "ssim_mean or ssim_p05");

        // Save to disk and verify round-trip
        state.handle_key(key(KeyCode::Char('s')));
        assert!(!state.dirty);
        let saved = dir.path().join("custom.kdl");
        let reloaded = QualityProfile::load(&saved).unwrap();
        assert_eq!(reloaded.gate.to_string(), "ssim_mean or ssim_p05");
    }

    #[test]
    fn unsaved_changes_require_confirmation_before_exit() {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            ProfileEditorState::new(QualityProfile::default_named("custom"), dir.path().into());
        // Clean exit succeeds immediately
        assert!(state.handle_key(key(KeyCode::Char('q'))).is_some());

        // Dirty exit asks confirmation
        state.handle_key(key(KeyCode::Char('R')));
        assert!(state.dirty);
        assert!(state.handle_key(key(KeyCode::Char('q'))).is_none());
        assert!(matches!(state.modal, Some(Modal::ConfirmDiscard)));
        // Pressing 'n' stays in editor
        assert!(state.handle_key(key(KeyCode::Char('n'))).is_none());
        assert!(state.modal.is_none());
        // Pressing 'q' then 'y' exits
        state.handle_key(key(KeyCode::Char('q')));
        assert!(state.handle_key(key(KeyCode::Char('y'))).is_some());
    }

    #[test]
    fn save_as_writes_new_profile_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            ProfileEditorState::new(QualityProfile::default_named("default"), dir.path().into());
        state.handle_key(key(KeyCode::Char('S')));
        for _ in 0..16 {
            state.handle_key(key(KeyCode::Backspace));
        }
        type_text(&mut state, "archive");
        state.handle_key(key(KeyCode::Enter));
        assert_eq!(state.profile.name, "archive");
        assert!(dir.path().join("archive.kdl").is_file());
    }

    #[test]
    fn save_as_requires_confirmation_before_overwriting_existing_profile() {
        let dir = tempfile::tempdir().unwrap();
        let mut existing = QualityProfile::default_named("archive");
        existing.size_reduction.percent = Some(15.0);
        existing.save(dir.path()).unwrap();

        let mut state =
            ProfileEditorState::new(QualityProfile::default_named("custom"), dir.path().into());
        state.handle_key(key(KeyCode::Char('S')));
        for _ in 0..16 {
            state.handle_key(key(KeyCode::Backspace));
        }
        type_text(&mut state, "archive");
        // First Enter warns without overwriting
        state.handle_key(key(KeyCode::Enter));
        assert!(state.modal.is_some());
        let still_existing = QualityProfile::load(&dir.path().join("archive.kdl")).unwrap();
        assert_eq!(still_existing.size_reduction.percent, Some(15.0));

        // Second Enter confirms overwrite
        state.handle_key(key(KeyCode::Enter));
        assert!(state.modal.is_none());
        let overwritten = QualityProfile::load(&dir.path().join("archive.kdl")).unwrap();
        assert_eq!(overwritten.size_reduction.percent, Some(5.0));
    }

    #[test]
    fn size_reduction_edit_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            ProfileEditorState::new(QualityProfile::default_named("custom"), dir.path().into());
        state.handle_key(key(KeyCode::Char('5')));
        // Clear percent
        state.handle_key(key(KeyCode::Char('d')));
        assert_eq!(state.profile.size_reduction.percent, None);
        // Set bytes
        state.handle_key(key(KeyCode::Down));
        state.handle_key(key(KeyCode::Enter));
        type_text(&mut state, "4096");
        state.handle_key(key(KeyCode::Enter));
        assert_eq!(state.profile.size_reduction.bytes, Some(4096));
    }

    #[test]
    fn saving_external_target_path_writes_back_without_overwriting_managed_profile() {
        let managed_dir = tempfile::tempdir().unwrap();
        let external_dir = tempfile::tempdir().unwrap();
        let managed = QualityProfile::default_named("default");
        managed.save(managed_dir.path()).unwrap();

        let external_path = external_dir.path().join("custom.kdl");
        let mut external = QualityProfile::default_named("default");
        external.size_reduction.percent = Some(15.0);
        external.save_to_path(&external_path).unwrap();

        let mut state = ProfileEditorState::new_with_path(
            external,
            managed_dir.path().into(),
            Some(external_path.clone()),
        );
        state.handle_key(key(KeyCode::Char('5')));
        state.handle_key(key(KeyCode::Enter));
        for _ in 0..10 {
            state.handle_key(key(KeyCode::Backspace));
        }
        type_text(&mut state, "25");
        state.handle_key(key(KeyCode::Enter));
        state.handle_key(key(KeyCode::Char('s')));

        let reloaded_external = QualityProfile::load(&external_path).unwrap();
        assert_eq!(reloaded_external.size_reduction.percent, Some(25.0));
        let reloaded_managed =
            QualityProfile::load(&managed_dir.path().join("default.kdl")).unwrap();
        assert_eq!(reloaded_managed.size_reduction.percent, Some(5.0));
    }

    #[test]
    fn picker_rejects_creating_existing_profile_name() {
        let mut picker =
            ProfilePickerState::new(&["default".into(), "archive".into()], "default", true);
        assert!(picker.handle_key(key(KeyCode::Char('n'))).is_none());
        for ch in "archive".chars() {
            assert!(picker.handle_key(key(KeyCode::Char(ch))).is_none());
        }
        assert!(picker.handle_key(key(KeyCode::Enter)).is_none());
        assert!(
            picker
                .error
                .as_deref()
                .unwrap_or("")
                .contains("already exists")
        );
    }

    #[test]
    fn picker_supports_use_edit_and_create() {
        let profiles = vec!["archive".to_string(), "default".to_string()];
        let mut picker = ProfilePickerState::new(&profiles, "default", true);
        assert_eq!(picker.selected, 1);
        assert_eq!(
            picker.handle_key(key(KeyCode::Enter)),
            Some(ProfilePickOutcome::Use("default".to_string()))
        );
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('e'))),
            Some(ProfilePickOutcome::Edit("default".to_string()))
        );
        picker.handle_key(key(KeyCode::Char('n')));
        for ch in "web".chars() {
            picker.handle_key(key(KeyCode::Char(ch)));
        }
        assert_eq!(
            picker.handle_key(key(KeyCode::Enter)),
            Some(ProfilePickOutcome::Create("web".to_string()))
        );
    }

    #[test]
    fn fidelity_form_rejects_unknown_dimension_or_class() {
        let dir = tempfile::tempdir().unwrap();
        let mut state =
            ProfileEditorState::new(QualityProfile::default_named("custom"), dir.path().into());
        state.handle_key(key(KeyCode::Char('4')));
        state.handle_key(key(KeyCode::Char('a')));
        // Mistyped chroma class
        state.handle_key(key(KeyCode::Down));
        for _ in 0..20 {
            state.handle_key(key(KeyCode::Backspace));
        }
        type_text(&mut state, "full_chroma");
        state.handle_key(key(KeyCode::Enter));
        assert!(state.modal.is_some());
        assert_eq!(state.profile.fidelity.len(), 1);

        // Fix to valid chroma class
        for _ in 0..20 {
            state.handle_key(key(KeyCode::Backspace));
        }
        type_text(&mut state, "source-exact");
        state.handle_key(key(KeyCode::Enter));
        assert!(state.modal.is_none());
        assert_eq!(state.profile.fidelity.len(), 2);
    }

    #[test]
    fn picker_preserves_configured_profile_path_as_default() {
        let profiles = vec!["archive".to_string(), "default".to_string()];
        let custom_path = "/tmp/my-custom-profile.kdl";
        let mut picker = ProfilePickerState::new(&profiles, custom_path, true);
        assert_eq!(
            picker.handle_key(key(KeyCode::Enter)),
            Some(ProfilePickOutcome::Use(custom_path.to_string()))
        );
    }
}
