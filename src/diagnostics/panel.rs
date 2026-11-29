//! The diagnostics menu: CPU, memory, network and IP addresses.
//!
//! Laid out as a single narrow column: width is scarce, height is not.

use eframe::egui::{self, Align, Color32, Label, Layout, Response, RichText, Sense, Ui, vec2};

use super::charts::{self, Line, Segment, Sparkline, StatusShape};
use super::sampler::{
    CpuSample, InterfaceAddrs, MemoryPressure, MemorySample, NetworkSample, Snapshot,
};
use super::{Diagnostics, HISTORY_LEN, History, SAMPLE_INTERVAL};
use crate::format;
use crate::inkling;
use crate::theme::Palette;

/// Narrowest panel width, margins included, at which every row fits.
pub const MIN_WIDTH: f32 = 160.0;

const VALUE_SIZE: f32 = 18.0;
const TEXT_SIZE: f32 = 12.0;
const SMALL_SIZE: f32 = 11.0;
const TREND_HEIGHT: f32 = 28.0;
/// The network chart never zooms in further than this many bytes per second.
const MIN_NETWORK_SCALE: f32 = 10_000.0;

/// `inkling` is the local model's status, when the model is in use.
pub fn show(
    ui: &mut Ui,
    diagnostics: &Diagnostics,
    inkling: Option<&(inkling::Status, inkling::QueueView)>,
) {
    let palette = Palette::for_ui(ui);
    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
    // Rows are as tall as their text rather than as tall as a button.
    ui.spacing_mut().interact_size.y = 14.0;

    if let Some(status) = inkling {
        inkling_section(ui, &palette, status);
        ui.separator();
    }

    if let Some(error) = &diagnostics.error {
        text(ui, &palette, &format!("System diagnostics are unavailable: {error}"));
        return;
    }
    let Some(snapshot) = &diagnostics.latest else {
        small(ui, &palette, "Collecting the first sample");
        return;
    };

    cpu_section(ui, &palette, &snapshot.cpu, &diagnostics.history);
    ui.separator();
    memory_section(ui, &palette, &snapshot.memory, &diagnostics.history);
    ui.separator();
    network_section(ui, &palette, snapshot, &diagnostics.history);
    ui.separator();
    ip_section(ui, &palette, &snapshot.interfaces);
}

/// Whether the local model is in memory and what it is doing.
/// How many waiting requests are listed before the rest are counted.
const QUEUE_ROWS: usize = 12;

/// What the model is doing now and what is lined up behind it, most urgent
/// first, folded away until asked for.
fn queue_dropdown(ui: &mut Ui, palette: &Palette, queue: &inkling::QueueView) {
    let total = queue.waiting.len() + queue.more;
    let title = RichText::new(format!("Queue ({total})"))
        .size(SMALL_SIZE)
        .color(palette.text_secondary);
    egui::CollapsingHeader::new(title)
        .id_salt("inkling_queue")
        .show(ui, |ui| {
            let mut paused = queue.paused.load(std::sync::atomic::Ordering::Relaxed);
            let switch = ui
                .checkbox(
                    &mut paused,
                    RichText::new("Pause background work").size(SMALL_SIZE),
                )
                .on_hover_text(
                    "Holds back file and connection descriptions for the code map. \
                     Terminal summaries and anything you select still run.",
                );
            if switch.changed() {
                queue
                    .paused
                    .store(paused, std::sync::atomic::Ordering::Relaxed);
            }
            match &queue.running {
                Some(running) => {
                    key_row(ui, palette, Some(palette.good), "Now", |_| {});
                    queue_entry(ui, palette, running);
                }
                None if total == 0 => {
                    small(ui, palette, "Nothing waiting");
                }
                None => {}
            }
            // Requests arrive grouped by urgency; name each group once.
            let mut group = None;
            for (priority, label) in queue.waiting.iter().take(QUEUE_ROWS) {
                if group != Some(*priority) {
                    group = Some(*priority);
                    small(ui, palette, priority.name());
                }
                queue_entry(ui, palette, label);
            }
            let hidden = total.saturating_sub(QUEUE_ROWS.min(queue.waiting.len()));
            if hidden > 0 {
                small(ui, palette, &format!("and {hidden} more"));
            }
        });
}

/// One request, indented under its heading and cut short if long.
fn queue_entry(ui: &mut Ui, palette: &Palette, label: &str) {
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        let text = RichText::new(label).size(SMALL_SIZE).color(palette.text);
        ui.add(egui::Label::new(text).truncate())
            .on_hover_text(label);
    });
}

fn inkling_section(
    ui: &mut Ui,
    palette: &Palette,
    (status, queue): &(inkling::Status, inkling::QueueView),
) {
    use inkling::State;

    header(ui, palette, "Inkling", |ui| {
        // Right-to-left layout: the label is added first so the mark leads it.
        match &status.state {
            State::NotLoaded => {
                small(ui, palette, "Not loaded");
            }
            State::Loading => {
                small(ui, palette, "Loading");
                ui.add(egui::Spinner::new().size(11.0).color(palette.good));
            }
            State::Idle => {
                small(ui, palette, "Loaded");
                charts::status_icon(ui, StatusShape::Circle, palette.good);
            }
            State::Working => {
                small(ui, palette, "Working");
                ui.add(egui::Spinner::new().size(11.0).color(palette.good));
            }
            State::Failed(_) => {
                small(ui, palette, "Error");
                charts::status_icon(ui, StatusShape::Diamond, palette.critical);
            }
        }
    });
    if let State::Failed(error) = &status.state {
        small(ui, palette, error);
    }
    if let Some(model) = &status.model {
        key_row(ui, palette, None, "Model", |ui| {
            small_value(ui, palette, model);
        });
    }
    key_row(ui, palette, None, "Summaries", |ui| {
        small_value(ui, palette, &status.completed.to_string());
    });
    key_row(ui, palette, None, "Waiting", |ui| {
        small_value(ui, palette, &status.queued.to_string());
    });
    if let Some(duration) = status.last_duration {
        key_row(ui, palette, None, "Last took", |ui| {
            small_value(ui, palette, &format!("{:.1} s", duration.as_secs_f32()));
        });
    }
    queue_dropdown(ui, palette, queue);
}

fn cpu_section(ui: &mut Ui, palette: &Palette, cpu: &CpuSample, history: &History) {
    header(ui, palette, "CPU", |_| {});
    value(ui, palette, &format::percent(cpu.total));
    trend(
        ui,
        palette,
        &[("CPU", &history.cpu, palette.series[0])],
        1.0,
        true,
        format::percent,
    );
    charts::usage_columns(ui, palette, &cpu.per_core, 14.0, |index, usage| {
        format!("Core {}: {}", index + 1, format::percent(usage))
    });
    if let Some([one, five, fifteen]) = cpu.load_average {
        key_row(ui, palette, None, "Load", |ui| {
            small_value(ui, palette, &format!("{one:.2} {five:.2} {fifteen:.2}"));
        })
        .on_hover_text("Load average over 1, 5 and 15 minutes");
    }
}

fn memory_section(ui: &mut Ui, palette: &Palette, memory: &MemorySample, history: &History) {
    let (shape, color, label) = match memory.pressure {
        MemoryPressure::Normal => (StatusShape::Circle, palette.good, "Normal"),
        MemoryPressure::Warning => (StatusShape::Triangle, palette.warning, "Warning"),
        MemoryPressure::Critical => (StatusShape::Diamond, palette.critical, "Critical"),
    };
    header(ui, palette, "Memory", |ui| {
        // Right-to-left layout: the label is added first so the icon leads it.
        small(ui, palette, label).on_hover_text(format!("Memory pressure: {label}"));
        charts::status_icon(ui, shape, color);
    });

    // One line of fixed height; the small text sits on the figure's bottom edge.
    let line = vec2(ui.available_width(), VALUE_SIZE + 4.0);
    ui.allocate_ui_with_layout(line, Layout::left_to_right(Align::Max), |ui| {
        value(ui, palette, &format::bytes(memory.used()));
        small(ui, palette, &format!("of {}", format::bytes(memory.total)));
    });
    trend(
        ui,
        palette,
        &[("Used", &history.memory, palette.series[0])],
        1.0,
        true,
        format::percent,
    );

    let parts = [
        ("App", memory.app),
        ("Wired", memory.wired),
        ("Compressed", memory.compressed),
        ("Cached", memory.cached),
    ];
    let segments: Vec<Segment<'_>> = parts
        .iter()
        .zip(palette.series)
        .map(|(&(name, value), color)| Segment { name, value, color })
        .collect();
    charts::segmented_bar(ui, palette, &segments, memory.total, "Free", format::bytes);

    for segment in &segments {
        key_row(ui, palette, Some(segment.color), segment.name, |ui| {
            small_value(ui, palette, &format::bytes(segment.value));
        });
    }
    key_row(ui, palette, Some(palette.grid), "Free", |ui| {
        small_value(ui, palette, &format::bytes(memory.free()));
    });
    // No swatch: swap is not part of the bar.
    key_row(ui, palette, None, "Swap", |ui| {
        small_value(ui, palette, &format::bytes(memory.swap_used));
    })
    .on_hover_text(format!(
        "Swap used: {} of {}",
        format::bytes(memory.swap_used),
        format::bytes(memory.swap_total)
    ));
}

fn network_section(ui: &mut Ui, palette: &Palette, snapshot: &Snapshot, history: &History) {
    let network: &NetworkSample = &snapshot.network;
    let primary_name = snapshot
        .interfaces
        .iter()
        .find(|interface| interface.primary)
        .map_or("Offline", |interface| interface.name.as_str());
    let (down_color, up_color) = (palette.series[0], palette.series[1]);
    let totals = format!(
        "Total received {}, sent {}\nWi-Fi and Ethernet interfaces only",
        format::bytes(network.total_down),
        format::bytes(network.total_up)
    );

    header(ui, palette, "Network", |ui| {
        small(ui, palette, primary_name);
    });
    for (name, color, rate) in [
        ("Down", down_color, network.down),
        ("Up", up_color, network.up),
    ] {
        key_row(ui, palette, Some(color), name, |ui| {
            text(ui, palette, &format::rate(rate));
        })
        .on_hover_text(&totals);
    }

    let peak = history
        .down
        .iter()
        .chain(&history.up)
        .copied()
        .fold(0.0, f32::max);
    trend(
        ui,
        palette,
        &[
            ("Down", &history.down, down_color),
            ("Up", &history.up, up_color),
        ],
        charts::nice_ceiling(peak, MIN_NETWORK_SCALE),
        false,
        |rate| format::rate(f64::from(rate)),
    );
}

fn ip_section(ui: &mut Ui, palette: &Palette, interfaces: &[InterfaceAddrs]) {
    header(ui, palette, "IP", |_| {});
    if interfaces.is_empty() {
        small(ui, palette, "No interface has an address");
        return;
    }
    for interface in interfaces {
        ui.horizontal(|ui| {
            small(ui, palette, &interface.name);
            if interface.primary {
                small(ui, palette, "default");
            }
        });
        for address in &interface.ipv4 {
            address_label(ui, palette, &address.to_string());
        }
        for address in &interface.ipv6 {
            address_label(ui, palette, &address.to_string());
        }
    }
}

/// An address that copies itself to the clipboard when clicked. Long
/// addresses are cut short; the tooltip has the full text.
fn address_label(ui: &mut Ui, palette: &Palette, address: &str) {
    let text = RichText::new(address)
        .monospace()
        .size(SMALL_SIZE)
        .color(palette.text);
    let response = ui
        .add(Label::new(text).truncate().sense(Sense::click()))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("Copy {address}"));
    if response.clicked() {
        ui.ctx().copy_text(address.to_owned());
    }
}

/// A full-width trend chart over the sample history. Each line is
/// (name, values, color).
fn trend(
    ui: &mut Ui,
    palette: &Palette,
    lines: &[(&str, &Vec<f32>, Color32)],
    y_max: f32,
    fill: bool,
    format_value: impl Fn(f32) -> String,
) {
    let lines: Vec<Line<'_>> = lines
        .iter()
        .map(|&(name, values, color)| Line {
            name,
            values,
            color,
        })
        .collect();
    Sparkline {
        lines: &lines,
        y_max,
        capacity: HISTORY_LEN,
        seconds_per_sample: SAMPLE_INTERVAL.as_secs(),
        height: TREND_HEIGHT,
        fill,
    }
    .show(ui, palette, format_value);
}

/// Section title on the left, optional status on the right.
fn header(ui: &mut Ui, palette: &Palette, title: &str, trailing: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        text(ui, palette, title);
        ui.with_layout(Layout::right_to_left(Align::Center), trailing);
    });
}

/// Optional swatch and name on the left, content on the right.
fn key_row(
    ui: &mut Ui,
    palette: &Palette,
    color: Option<Color32>,
    name: &str,
    trailing: impl FnOnce(&mut Ui),
) -> Response {
    ui.horizontal(|ui| {
        if let Some(color) = color {
            charts::swatch(ui, color);
        }
        small(ui, palette, name);
        ui.with_layout(Layout::right_to_left(Align::Center), trailing);
    })
    .response
}

fn value(ui: &mut Ui, palette: &Palette, content: &str) -> Response {
    ui.label(RichText::new(content).size(VALUE_SIZE).color(palette.text))
}

fn text(ui: &mut Ui, palette: &Palette, content: &str) -> Response {
    ui.label(RichText::new(content).size(TEXT_SIZE).color(palette.text))
}

fn small(ui: &mut Ui, palette: &Palette, content: &str) -> Response {
    ui.label(
        RichText::new(content)
            .size(SMALL_SIZE)
            .color(palette.text_secondary),
    )
}

fn small_value(ui: &mut Ui, palette: &Palette, content: &str) -> Response {
    ui.label(RichText::new(content).size(SMALL_SIZE).color(palette.text))
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::path::PathBuf;
    use std::time::Instant;

    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable as _;

    use super::*;

    /// A fixed, plausible state so renders are reproducible.
    fn fixture() -> Diagnostics {
        const GB: u64 = 1024 * 1024 * 1024;
        let wave = |i: usize, period: f32| (i as f32 / period).sin() * 0.5 + 0.5;
        let history = History {
            cpu: (0..HISTORY_LEN)
                .map(|i| 0.12 + 0.25 * wave(i, 4.0) * wave(i, 11.0))
                .collect(),
            memory: (0..HISTORY_LEN)
                .map(|i| 0.52 + 0.09 * i as f32 / HISTORY_LEN as f32)
                .collect(),
            down: (0..HISTORY_LEN)
                .map(|i| 3_200_000.0 * wave(i, 5.0).powi(4))
                .collect(),
            up: (0..HISTORY_LEN)
                .map(|i| 120_000.0 + 300_000.0 * wave(i, 7.0))
                .collect(),
        };
        let snapshot = Snapshot {
            cpu: CpuSample {
                total: 0.23,
                per_core: vec![
                    0.62, 0.48, 0.31, 0.22, 0.91, 0.40, 0.12, 0.05, 0.0, 0.03, 0.18, 0.27, 0.02,
                    0.01,
                ],
                load_average: Some([2.31, 1.90, 1.72]),
            },
            memory: MemorySample {
                total: 24 * GB,
                app: 9 * GB,
                wired: 3 * GB,
                compressed: 2 * GB + GB / 2,
                cached: 6 * GB,
                swap_used: GB + GB / 4,
                swap_total: 2 * GB,
                pressure: MemoryPressure::Warning,
            },
            network: NetworkSample {
                down: 1_240_000.0,
                up: 86_000.0,
                total_down: 28 * GB,
                total_up: 273 * GB,
            },
            interfaces: vec![
                InterfaceAddrs {
                    name: "en0".to_owned(),
                    primary: true,
                    ipv4: vec![Ipv4Addr::new(192, 168, 1, 160)],
                    ipv6: vec![Ipv6Addr::new(
                        0x2001, 0x0db8, 0x85a3, 0x1f2e, 0x8a2e, 0x0370, 0x7334, 0x9c1d,
                    )],
                },
                InterfaceAddrs {
                    name: "utun4".to_owned(),
                    primary: false,
                    ipv4: vec![Ipv4Addr::new(10, 8, 0, 6)],
                    ipv6: Vec::new(),
                },
            ],
        };
        Diagnostics {
            sampler: None,
            error: None,
            latest: Some(snapshot),
            history,
            last_sample: Instant::now(),
        }
    }

    #[test]
    fn shows_every_section() {
        let diagnostics = fixture();
        let mut harness = Harness::builder()
            .with_size(vec2(MIN_WIDTH, 700.0))
            .build_ui(|ui| show(ui, &diagnostics, None));
        harness.run();
        for title in ["CPU", "Memory", "Network", "IP"] {
            harness.get_by_label(title);
        }
        harness.get_by_label("192.168.1.160");
        harness.get_by_label("Warning");
    }

    #[test]
    fn explains_a_sampler_failure() {
        let mut diagnostics = fixture();
        diagnostics.error = Some("not supported".to_owned());
        let mut harness = Harness::builder().build_ui(|ui| show(ui, &diagnostics, None));
        harness.run();
        harness.get_by_label("System diagnostics are unavailable: not supported");
    }

    /// Renders the panel to PNG files, one per theme, for visual review:
    /// `CAMUX_PREVIEW_DIR=/some/dir cargo test render_preview -- --ignored`
    #[test]
    #[ignore]
    fn render_preview() {
        let dir = std::env::var_os("CAMUX_PREVIEW_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("camux-preview"));
        std::fs::create_dir_all(&dir).expect("preview directory is writable");
        let diagnostics = fixture();

        for theme in crate::theme::Theme::ALL {
            let mut harness = Harness::builder()
                .with_size(vec2(MIN_WIDTH, 540.0))
                .with_pixels_per_point(2.0)
                .wgpu()
                .build_ui(|ui| {
                    crate::theme::apply(ui.ctx(), theme);
                    // Same frame as the app's side panel, edge to edge.
                    let frame = crate::theme::menu_frame(ui);
                    egui::Frame::new()
                        .outer_margin(-8.0)
                        .show(ui, |ui| frame.show(ui, |ui| show(ui, &diagnostics, None)));
                });
            harness.run();
            harness
                .render()
                .expect("panel renders")
                .save(dir.join(format!("diagnostics-{}.png", theme.key())))
                .expect("preview image is saved");
        }
    }
}
