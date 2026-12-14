use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph, Row, Sparkline, Table, Wrap};
use ratatui::Frame;

use super::{bold, status_color};
use crate::report::ms;
use crate::state::{EntrySnapshot, Snapshot};
use crate::verdict::Verdict;

const SPARKLINE_TARGETS: [&str; 2] = ["gateway", "cloudflare"];

pub fn draw(frame: &mut Frame, area: Rect, snapshot: &Snapshot, verdict: &Verdict) {
    let [cause, checks, gateway, cloudflare, dns] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(6),
        Constraint::Length(5),
        Constraint::Length(5),
        Constraint::Length(5),
    ])
    .areas(area);

    frame.render_widget(
        Paragraph::new(Line::styled(
            verdict.root_cause.clone(),
            bold().fg(status_color(verdict.status)),
        ))
        .wrap(Wrap { trim: true })
        .block(Block::bordered().title(" Verdict ")),
        cause,
    );

    let rows = verdict.checks.iter().map(|check| {
        Row::new([
            format!("{:?}", check.status).to_lowercase(),
            check.name.clone(),
            check.detail.clone(),
        ])
        .style(Style::default().fg(status_color(check.status)))
    });
    frame.render_widget(
        Table::new(
            rows,
            [
                Constraint::Length(6),
                Constraint::Length(12),
                Constraint::Min(20),
            ],
        )
        .header(Row::new(["status", "check", "detail"]).style(bold()))
        .block(Block::bordered().title(" Checks ")),
        checks,
    );

    for (name, area) in SPARKLINE_TARGETS.into_iter().zip([gateway, cloudflare]) {
        if let Some(hop) = snapshot.hops.iter().find(|hop| hop.name == name) {
            graph(frame, area, &format!("{name} {}", hop.address), hop);
        }
    }
    let system = snapshot.link.dns_servers.first();
    if let Some(resolver) = snapshot
        .dns
        .iter()
        .find(|entry| entry.kind == "udp" && Some(&entry.address) == system)
    {
        let label = format!("dns lookup *.{}", crate::probes::dns::DOMAIN);
        graph(frame, dns, &label, resolver);
    }
}

fn graph(frame: &mut Frame, area: Rect, label: &str, entry: &EntrySnapshot) {
    let data: Vec<Option<u64>> = entry
        .history
        .iter()
        .map(|rtt| rtt.map(|rtt| rtt.ceil() as u64))
        .collect();
    let title = format!(
        " {label} last {} ms, p95 {} ms, loss {:.1}% (60 s) ",
        ms(entry.last_60s.last_ms),
        ms(entry.last_60s.p95_ms),
        entry.last_60s.loss_pct
    );
    frame.render_widget(
        Sparkline::default()
            .data(data)
            .absent_value_symbol("x")
            .absent_value_style(Style::default().fg(Color::Red))
            .style(Style::default().fg(Color::Cyan))
            .block(Block::bordered().title(title)),
        area,
    );
}
