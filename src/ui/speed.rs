use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::symbols::Marker;
use ratatui::text::Span;
use ratatui::widgets::{Axis, Block, Cell, Chart, Dataset, Gauge, GraphType, Row, Table};
use ratatui::Frame;

use super::{bold, loss_color, status_color};
use crate::probes::speed::{Provider, COOLDOWN, DOWNLOAD, IDLE, UPLOAD};
use crate::report::ms;
use crate::state::{Snapshot, Speed, SpeedResult, Stats};
use crate::verdict::{Status, BLOAT_FAIL_GRADES, BLOAT_WARN_GRADES};

fn grade(grade: &Option<String>) -> Span<'static> {
    let Some(grade) = grade else {
        return Span::raw("-");
    };
    let status = if BLOAT_FAIL_GRADES.contains(&grade.as_str()) {
        Status::Fail
    } else if BLOAT_WARN_GRADES.contains(&grade.as_str()) {
        Status::Warn
    } else {
        Status::Pass
    };
    Span::styled(grade.clone(), bold().fg(status_color(status)))
}

fn row(target: &str, stage: &str, stats: &Stats, idle: &Stats) -> Row<'static> {
    let delta = stats
        .p50_ms
        .zip(idle.p50_ms)
        .map(|(loaded, idle)| format!("{:+.1}", loaded - idle))
        .unwrap_or_default();
    Row::new([
        target.to_string(),
        stage.to_string(),
        ms(stats.p50_ms),
        ms(stats.p95_ms),
        ms(stats.max_ms),
        delta,
        format!("{:.1}%", stats.loss_pct),
    ])
    .style(Style::default().fg(loss_color(stats.loss_pct)))
}

fn provider_row(
    provider: &Provider,
    result: Option<&SpeedResult>,
    cursor: bool,
    selected: bool,
) -> Row<'static> {
    let result = result.cloned().unwrap_or_default();
    let marker = format!(
        "{}[{}]",
        if cursor { ">" } else { " " },
        if selected { "x" } else { " " }
    );
    let upload = if provider.upload_url.is_none() {
        "n/a".into()
    } else {
        ms(result.upload_mbps)
    };
    let status_style = if result.status.starts_with("failed") {
        Style::default().fg(Color::Red)
    } else {
        Style::default()
    };
    let row = Row::new([
        Cell::from(marker),
        Cell::from(provider.name),
        Cell::from(ms(result.download_mbps)),
        Cell::from(upload),
        Cell::from(ms(result.idle_ms)),
        Cell::from(ms(result.download_ms)),
        Cell::from(ms(result.upload_ms)),
        Cell::from(grade(&result.grade_download)),
        Cell::from(grade(&result.grade_upload)),
        Cell::from(result.status.clone()).style(status_style),
    ]);
    if cursor {
        row.style(bold())
    } else {
        row
    }
}

fn line<'a>(name: &str, color: Color, points: &'a [(f64, f64)]) -> Dataset<'a> {
    Dataset::default()
        .name(name.to_string())
        .marker(Marker::Braille)
        .graph_type(GraphType::Line)
        .style(Style::default().fg(color))
        .data(points)
}

fn chart<'a>(
    title: &'a str,
    unit: &str,
    datasets: Vec<Dataset<'a>>,
    points: &[&[(f64, f64)]],
) -> Chart<'a> {
    let length = (IDLE + DOWNLOAD + COOLDOWN + UPLOAD).as_secs_f64();
    let top = points
        .iter()
        .flat_map(|points| points.iter())
        .map(|(_, value)| *value)
        .fold(1.0, f64::max)
        * 1.1;
    Chart::new(datasets)
        .block(Block::bordered().title(title))
        .x_axis(
            Axis::default()
                .bounds([0.0, length])
                .labels(["0 s".to_string(), format!("{length:.0} s")]),
        )
        .y_axis(
            Axis::default()
                .bounds([0.0, top])
                .labels(["0".to_string(), format!("{top:.0} {unit}")]),
        )
}

pub fn key(code: KeyCode, cursor: &mut usize, selected: &mut [bool]) {
    match code {
        KeyCode::Up | KeyCode::Char('k') => *cursor = cursor.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => *cursor = (*cursor + 1).min(selected.len() - 1),
        KeyCode::Char(' ') | KeyCode::Enter => selected[*cursor] = !selected[*cursor],
        KeyCode::Char('a') => {
            let all = selected.iter().all(|selected| *selected);
            selected.fill(!all);
        }
        _ => {}
    }
}

// The selected providers, or the one under the cursor when nothing is selected
pub fn chosen(providers: &[Provider], cursor: usize, selected: &[bool]) -> Vec<Provider> {
    let chosen: Vec<Provider> = providers
        .iter()
        .zip(selected)
        .filter(|(_, selected)| **selected)
        .map(|(provider, _)| *provider)
        .collect();
    if chosen.is_empty() {
        vec![providers[cursor]]
    } else {
        chosen
    }
}

// Gauge ratio and label, elapsed is the time spent in the current stage
pub fn progress(speed: &Speed, elapsed: f64) -> (f64, String) {
    if !speed.running {
        if speed.results.is_empty() {
            return (0.0, "not run, press s".into());
        }
        return (1.0, format!("{}, press s to run again", speed.stage));
    }
    let total = speed.stage_length.as_secs_f64();
    let elapsed = elapsed.min(total);
    let ratio = if total > 0.0 { elapsed / total } else { 0.0 };
    let label = format!(
        "{} {:.0}/{:.0} s {:.0}%",
        speed.stage,
        elapsed,
        total,
        ratio * 100.0
    );
    match speed.results.get(speed.current) {
        Some(result) if speed.results.len() > 1 => (
            ratio,
            format!(
                "{}/{} {}  {label}",
                speed.current + 1,
                speed.results.len(),
                result.provider
            ),
        ),
        _ => (ratio, label),
    }
}

pub fn draw(
    frame: &mut Frame,
    area: Rect,
    snapshot: &Snapshot,
    providers: &[Provider],
    cursor: usize,
    selected: &[bool],
) {
    let [progress_area, providers_area, charts, latency] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(providers.len() as u16 + 3),
        Constraint::Min(8),
        Constraint::Length(9),
    ])
    .areas(area);
    let [throughput, loaded] =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(charts);
    let speed = &snapshot.speed;
    let elapsed = speed
        .stage_started
        .map_or(0.0, |started| started.elapsed().as_secs_f64());
    let (ratio, label) = progress(speed, elapsed);
    frame.render_widget(
        Gauge::default()
            .block(Block::bordered().title(" Speed test "))
            .gauge_style(Style::default().fg(Color::Cyan))
            .ratio(ratio)
            .label(label),
        progress_area,
    );
    let rows = providers.iter().enumerate().map(|(index, provider)| {
        let result = speed
            .results
            .iter()
            .find(|result| result.provider == provider.name);
        provider_row(provider, result, index == cursor, selected[index])
    });
    frame.render_widget(
        Table::new(
            rows,
            [
                Constraint::Length(4),
                Constraint::Length(18),
                Constraint::Length(10),
                Constraint::Length(10),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Min(10),
            ],
        )
        .header(
            Row::new([
                "", "provider", "down Mbps", "up Mbps", "idle ms", "dl ms", "ul ms", "dl", "ul",
                "status",
            ])
            .style(bold()),
        )
        .block(
            Block::bordered()
                .title(" Providers, p50 latency under load ")
                .title_bottom(
                    " grades by added p50 latency: A+ <5, A <30, B <60, C <200, D <400 ms, F above ",
                ),
        ),
        providers_area,
    );
    let datasets = vec![
        line("download", Color::Cyan, &speed.download_live),
        line("upload", Color::Magenta, &speed.upload_live),
    ];
    let points = [speed.download_live.as_slice(), &speed.upload_live];
    frame.render_widget(
        chart(" Throughput ", "Mbit/s", datasets, &points),
        throughput,
    );
    let datasets = speed
        .rtt_live
        .iter()
        .zip([Color::Yellow, Color::Green])
        .map(|((target, points), color)| line(target, color, points))
        .collect();
    let points: Vec<&[(f64, f64)]> = speed
        .rtt_live
        .iter()
        .map(|(_, points)| points.as_slice())
        .collect();
    frame.render_widget(chart(" Latency ", "ms", datasets, &points), loaded);

    let rows = speed.latency.iter().flat_map(|entry| {
        [
            row(&entry.target, "idle", &entry.idle, &entry.idle),
            row(&entry.target, "download", &entry.download, &entry.idle),
            row(&entry.target, "upload", &entry.upload, &entry.idle),
        ]
    });
    frame.render_widget(
        Table::new(
            rows,
            [
                Constraint::Length(12),
                Constraint::Length(10),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(9),
                Constraint::Length(8),
            ],
        )
        .header(Row::new(["target", "stage", "p50", "p95", "max", "vs idle", "loss"]).style(bold()))
        .block(Block::bordered().title(format!(
            " Latency under load, {} (ms, 10 Hz) ",
            speed
                .results
                .get(speed.current)
                .map_or("-", |result| result.provider.as_str())
        ))),
        latency,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probes::speed::PROVIDERS;
    use std::time::Duration;

    #[test]
    fn cursor_and_selection() {
        let (mut cursor, mut selected) = (0, [true, false, false]);
        key(KeyCode::Up, &mut cursor, &mut selected);
        assert_eq!(cursor, 0);
        for code in [KeyCode::Down, KeyCode::Char('j'), KeyCode::Char('j')] {
            key(code, &mut cursor, &mut selected);
        }
        assert_eq!(cursor, 2);
        key(KeyCode::Char(' '), &mut cursor, &mut selected);
        key(KeyCode::Char('k'), &mut cursor, &mut selected);
        key(KeyCode::Enter, &mut cursor, &mut selected);
        assert_eq!(selected, [true, true, true]);
        key(KeyCode::Char('a'), &mut cursor, &mut selected);
        assert_eq!(selected, [false, false, false]);
        key(KeyCode::Char('a'), &mut cursor, &mut selected);
        assert_eq!(selected, [true, true, true]);
    }

    #[test]
    fn chosen_providers() {
        let selected = [false, true, false, true];
        assert_eq!(
            chosen(&PROVIDERS, 0, &selected),
            [PROVIDERS[1], PROVIDERS[3]]
        );
        assert_eq!(chosen(&PROVIDERS, 2, &[false; 4]), [PROVIDERS[2]]);
    }

    #[test]
    fn progress_label() {
        let mut speed = Speed::default();
        assert_eq!(progress(&speed, 0.0), (0.0, "not run, press s".into()));

        speed.running = true;
        speed.stage = "Download".into();
        speed.stage_length = Duration::from_secs(10);
        speed.results = vec![SpeedResult {
            provider: "cloudflare".into(),
            ..Default::default()
        }];
        assert_eq!(progress(&speed, 4.0), (0.4, "Download 4/10 s 40%".into()));

        speed.results.push(SpeedResult {
            provider: "hetzner-ashburn".into(),
            ..Default::default()
        });
        speed.current = 1;
        assert_eq!(
            progress(&speed, 12.0),
            (1.0, "2/2 hetzner-ashburn  Download 10/10 s 100%".into())
        );

        speed.running = false;
        speed.stage = "Done".into();
        assert_eq!(
            progress(&speed, 0.0),
            (1.0, "Done, press s to run again".into())
        );
    }
}
