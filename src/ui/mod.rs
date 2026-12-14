mod dns;
mod hops;
mod link;
mod overview;
mod speed;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Tabs};
use ratatui::{DefaultTerminal, Frame};

use crate::probes::{self, speed::Provider};
use crate::state::{self, Snapshot};
use crate::verdict::{self, Status, Verdict, LOSS_FAIL_PCT, LOSS_WARN_PCT};

const TABS: [&str; 5] = [
    "1 Overview",
    "2 Hops",
    "3 DNS",
    "4 Speed & Bloat",
    "5 Link & Extras",
];
const FRAME: Duration = Duration::from_millis(250);

pub fn status_color(status: Status) -> Color {
    match status {
        Status::Pass => Color::Green,
        Status::Warn => Color::Yellow,
        Status::Fail => Color::Red,
    }
}

pub fn loss_color(loss_pct: f64) -> Color {
    if loss_pct >= LOSS_FAIL_PCT {
        Color::Red
    } else if loss_pct >= LOSS_WARN_PCT {
        Color::Yellow
    } else {
        Color::Green
    }
}

pub fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn status_bar(snapshot: &Snapshot, verdict: &Verdict) -> Line<'static> {
    let link = &snapshot.link;
    let ssid = link
        .wifi
        .as_ref()
        .and_then(|wifi| wifi.ssid.clone())
        .unwrap_or("wired".into());
    let mut spans = vec![
        Span::styled(" netcheck ", bold().bg(Color::Blue)),
        Span::raw(format!(
            " {} | {} | gw {} | ",
            link.interface.as_deref().unwrap_or("-"),
            ssid,
            link.gateway.as_deref().unwrap_or("-")
        )),
        Span::styled(
            format!("{:?}", verdict.status).to_uppercase(),
            bold().fg(status_color(verdict.status)),
        ),
        Span::raw(format!(" {}", verdict.root_cause)),
    ];
    if !link.online() {
        spans.push(Span::styled(" OFFLINE", bold().fg(Color::Red)));
    }
    if snapshot.paused {
        spans.push(Span::styled(" PAUSED", bold().fg(Color::Yellow)));
    }
    Line::from(spans)
}

struct Selection {
    providers: Vec<Provider>,
    cursor: usize,
    selected: Vec<bool>,
}

fn draw(
    frame: &mut Frame,
    tab: usize,
    snapshot: &Snapshot,
    verdict: &Verdict,
    selection: &Selection,
    message: &str,
) {
    let [status_area, tabs_area, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    frame.render_widget(Paragraph::new(status_bar(snapshot, verdict)), status_area);
    frame.render_widget(
        Tabs::new(TABS)
            .select(tab)
            .highlight_style(bold().fg(Color::Cyan)),
        tabs_area,
    );
    match tab {
        0 => overview::draw(frame, body, snapshot, verdict),
        1 => hops::draw(frame, body, snapshot),
        2 => dns::draw(frame, body, snapshot),
        3 => speed::draw(
            frame,
            body,
            snapshot,
            &selection.providers,
            selection.cursor,
            &selection.selected,
        ),
        _ => link::draw(frame, body, snapshot),
    }
    let speed_keys = if tab == 3 {
        "  Up/Down/j/k move  Space select  a all"
    } else {
        ""
    };
    frame.render_widget(
        Paragraph::new(format!(
            " q quit  1-5/Tab tabs  s speed test{speed_keys}  r reset  p pause  e export  {message}"
        ))
        .style(Style::default().fg(Color::DarkGray)),
        footer,
    );
}

fn export(snapshot: &Snapshot, verdict: &Verdict) -> Result<String> {
    let name = format!("netcheck-{}", unix_now());
    std::fs::write(
        format!("{name}.json"),
        crate::report::json(snapshot, verdict)?,
    )?;
    std::fs::write(
        format!("{name}.txt"),
        crate::report::text(snapshot, verdict, true),
    )?;
    Ok(format!("{name}.json and {name}.txt"))
}

fn run_loop(terminal: &mut DefaultTerminal, providers: &[Provider]) -> Result<()> {
    let runtime = tokio::runtime::Handle::current();
    let mut tab = 0;
    let mut message = String::new();
    let all = probes::speed::providers();
    let mut selection = Selection {
        selected: all
            .iter()
            .map(|provider| providers.contains(provider))
            .collect(),
        providers: all,
        cursor: 0,
    };
    loop {
        let snapshot = state::snapshot();
        let verdict = verdict::evaluate(&snapshot);
        terminal.draw(|frame| draw(frame, tab, &snapshot, &verdict, &selection, &message))?;
        if !event::poll(FRAME)? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
            KeyCode::Char(number @ '1'..='5') => tab = number as usize - '1' as usize,
            KeyCode::Tab => tab = (tab + 1) % TABS.len(),
            KeyCode::BackTab => tab = (tab + TABS.len() - 1) % TABS.len(),
            KeyCode::Char('s') => {
                let chosen =
                    speed::chosen(&selection.providers, selection.cursor, &selection.selected);
                message = if snapshot.speed.running {
                    "speed test already running".into()
                } else {
                    format!("speed test started, {} provider(s)", chosen.len())
                };
                runtime.spawn(probes::speed::run(chosen));
            }
            KeyCode::Char('r') => {
                state::reset();
                message = "stats reset".into();
            }
            KeyCode::Char('p') => {
                let paused = state::with(|state| {
                    state.paused = !state.paused;
                    state.paused
                });
                message = if paused { "paused" } else { "resumed" }.into();
            }
            KeyCode::Char('e') => {
                message = match export(&snapshot, &verdict) {
                    Ok(path) => format!("exported {path}"),
                    Err(error) => format!("export failed: {error}"),
                };
            }
            code if tab == 3 => speed::key(code, &mut selection.cursor, &mut selection.selected),
            _ => {}
        }
    }
}

pub fn run(providers: Vec<Provider>) -> Result<()> {
    let mut terminal = ratatui::init();
    let result = run_loop(&mut terminal, &providers);
    ratatui::restore();
    result
}
