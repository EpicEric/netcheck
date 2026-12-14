use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Row, Table};
use ratatui::Frame;

use super::bold;
use crate::report::ms;
use crate::state::Snapshot;
use crate::verdict::{DNS_ERROR_FAIL_PCT, DNS_ERROR_WARN_PCT};

pub fn draw(frame: &mut Frame, area: Rect, snapshot: &Snapshot) {
    let rows = snapshot.dns.iter().map(|entry| {
        let stats = &entry.last_5m;
        // Shown on the tcp row: what the TCP handshake adds over UDP for the same resolver
        let delta = (entry.kind == "tcp")
            .then(|| {
                let udp = snapshot
                    .dns
                    .iter()
                    .find(|other| other.kind == "udp" && other.address == entry.address)?;
                Some(format!("{:+.1}", stats.p50_ms? - udp.last_5m.p50_ms?))
            })
            .flatten()
            .unwrap_or_default();
        let color = if stats.loss_pct >= DNS_ERROR_FAIL_PCT {
            Color::Red
        } else if stats.loss_pct >= DNS_ERROR_WARN_PCT {
            Color::Yellow
        } else {
            Color::Green
        };
        Row::new([
            entry.name.clone(),
            entry.address.clone(),
            entry.kind.clone(),
            format!("{:.1}%", stats.loss_pct),
            ms(stats.p50_ms),
            ms(stats.p95_ms),
            ms(stats.max_ms),
            delta,
            stats.samples.to_string(),
        ])
        .style(Style::default().fg(color))
    });
    frame.render_widget(
        Table::new(
            rows,
            [
                Constraint::Length(11),
                Constraint::Min(24),
                Constraint::Length(5),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(9),
                Constraint::Length(7),
            ],
        )
        .header(
            Row::new([
                "resolver", "address", "via", "errors", "p50", "p95", "max", "tcp-udp", "queries",
            ])
            .style(bold()),
        )
        .block(Block::bordered().title(" DNS, random uncached names (ms, 5 min) ")),
        area,
    );
}
