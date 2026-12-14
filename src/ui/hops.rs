use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::symbols::Marker;
use ratatui::widgets::{Axis, Block, Chart, Dataset, GraphType, Row, Table};
use ratatui::Frame;

use super::{bold, loss_color};
use crate::report::ms;
use crate::state::Snapshot;

const COLORS: [Color; 6] = [
    Color::Cyan,
    Color::Magenta,
    Color::Yellow,
    Color::Green,
    Color::Blue,
    Color::LightRed,
];

pub fn draw(frame: &mut Frame, area: Rect, snapshot: &Snapshot) {
    let [table, chart] = Layout::vertical([
        Constraint::Length(snapshot.hops.len() as u16 + 3),
        Constraint::Min(8),
    ])
    .areas(area);

    let rows = snapshot.hops.iter().map(|hop| {
        let short = &hop.last_60s;
        Row::new([
            hop.name.clone(),
            hop.address.clone(),
            ms(short.last_ms),
            ms(short.p50_ms),
            ms(short.p95_ms),
            ms(short.max_ms),
            ms(short.jitter_ms),
            format!("{:.1}%", short.loss_pct),
            format!("{:.1}%", hop.last_5m.loss_pct),
            hop.last_5m.bursts.to_string(),
        ])
        .style(Style::default().fg(loss_color(short.loss_pct.max(hop.last_5m.loss_pct))))
    });
    frame.render_widget(
        Table::new(
            rows,
            [
                Constraint::Length(12),
                Constraint::Length(16),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(7),
            ],
        )
        .header(
            Row::new([
                "tag", "address", "last", "p50", "p95", "max", "jitter", "loss 60s", "loss 5m",
                "bursts",
            ])
            .style(bold()),
        )
        .block(Block::bordered().title(format!(
            " Hops via {} (ms, 60 s unless noted) ",
            snapshot.ping_method
        ))),
        table,
    );

    let series: Vec<Vec<(f64, f64)>> = snapshot
        .hops
        .iter()
        .map(|hop| {
            hop.history
                .iter()
                .enumerate()
                .filter_map(|(index, rtt)| Some((index as f64, (*rtt)?)))
                .collect()
        })
        .collect();
    let top = series
        .iter()
        .flatten()
        .map(|(_, rtt)| *rtt)
        .fold(1.0, f64::max)
        .ceil();
    let width = snapshot
        .hops
        .iter()
        .map(|hop| hop.history.len())
        .max()
        .unwrap_or(1) as f64;
    let datasets = snapshot
        .hops
        .iter()
        .zip(&series)
        .enumerate()
        .map(|(index, (hop, points))| {
            Dataset::default()
                .name(hop.name.clone())
                .marker(Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(COLORS[index % COLORS.len()]))
                .data(points)
        })
        .collect();
    frame.render_widget(
        Chart::new(datasets)
            .block(Block::bordered().title(" RTT, last 60 s "))
            .x_axis(Axis::default().bounds([0.0, width]))
            .y_axis(
                Axis::default()
                    .bounds([0.0, top])
                    .labels(["0".to_string(), format!("{top} ms")]),
            ),
        chart,
    );
}
