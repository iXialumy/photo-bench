use crate::benchmark::AggregateEvaluation;
use crossterm::ExecutableCommand;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use std::io::{self, Stdout};

pub fn pick_candidate(candidates: &[AggregateEvaluation]) -> io::Result<Option<usize>> {
    if candidates.is_empty() {
        return Ok(None);
    }
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    stdout.execute(EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let result = picker_loop(&mut terminal, candidates);
    disable_raw_mode()?;
    terminal.backend_mut().execute(LeaveAlternateScreen)?;
    result
}

fn picker_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    candidates: &[AggregateEvaluation],
) -> io::Result<Option<usize>> {
    let mut state = ListState::default();
    state.select(Some(0));
    loop {
        terminal.draw(|frame| {
            let area = frame.area();
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(5), Constraint::Length(3)])
                .split(area);
            let items: Vec<_> = candidates
                .iter()
                .map(|candidate| {
                    let pareto = !candidates.iter().any(|other| {
                        other.average_output_size <= candidate.average_output_size
                            && other.average_encode_ms <= candidate.average_encode_ms
                            && (other.average_output_size < candidate.average_output_size
                                || other.average_encode_ms < candidate.average_encode_ms)
                    });
                    ListItem::new(format!(
                        "{} {}  size={:.0}  encode-ms={:.0}  ssim-p05={:.2}  butter-max={:.3}  {}{}{}",
                        candidate.codec,
                        candidate.fidelity,
                        candidate.average_output_size,
                        candidate.average_encode_ms,
                        candidate.ssimulacra2_p05,
                        candidate.butteraugli_max,
                        if pareto { " pareto" } else { "" },
                        if candidate.approximation { " approximation" } else { "" },
                        serde_json::to_string(&candidate.settings).unwrap_or_default()
                    ))
                })
                .collect();
            let list = List::new(items)
                .block(
                    Block::default()
                        .title("passing codec candidates")
                        .borders(Borders::ALL),
                )
                .highlight_symbol("> ");
            frame.render_stateful_widget(list, chunks[0], &mut state);
            frame.render_widget(
                Paragraph::new("up/down: move  enter: select  esc: automatic winner")
                    .block(Block::default().borders(Borders::ALL)),
                chunks[1],
            );
        })?;
        if let Event::Key(key) = event::read()? {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            match key.code {
                KeyCode::Enter => return Ok(state.selected()),
                KeyCode::Esc => return Ok(None),
                KeyCode::Down | KeyCode::Char('j') => {
                    let selected = state.selected().unwrap_or(0);
                    state.select(Some((selected + 1).min(candidates.len() - 1)));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let selected = state.selected().unwrap_or(0);
                    state.select(Some(selected.saturating_sub(1)));
                }
                _ => {}
            }
        }
    }
}
