//! Native desktop dashboard (egui + egui_plot).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use eframe::egui::{
    self, Align, Align2, Button, Color32, ComboBox, Context, CornerRadius, FontFamily, FontId, Frame,
    Layout, Margin, RichText, ScrollArea, Sense, Stroke, TextEdit, TextStyle, Ui, Vec2, Visuals,
};
use egui_plot::{Line, Plot, PlotBounds};

use ebd_usb_studio::session::{
    Event, LoadSession, Mode, Reading, SessionConfig, SessionState, SessionStatus,
};
use ebd_usb_studio::transport::{usb_ports, PortInfo};

// --------------------------------------------------------------------------- theme
const BG: Color32 = Color32::from_rgb(7, 11, 17);
const PANEL: Color32 = Color32::from_rgb(14, 22, 33);
const PANEL_HI: Color32 = Color32::from_rgb(18, 29, 43);
const INPUT_BG: Color32 = Color32::from_rgb(8, 14, 22);
const TEXT: Color32 = Color32::from_rgb(233, 240, 248);
const TEXT_SOFT: Color32 = Color32::from_rgb(197, 209, 223);
const MUTED: Color32 = Color32::from_rgb(139, 155, 176);
const FAINT: Color32 = Color32::from_rgb(100, 116, 139);
const SLATE: Color32 = Color32::from_rgb(148, 163, 184);
const AMBER: Color32 = Color32::from_rgb(245, 185, 66);
const CYAN: Color32 = Color32::from_rgb(34, 211, 238);
const VIOLET: Color32 = Color32::from_rgb(167, 139, 250);
const GREEN: Color32 = Color32::from_rgb(52, 211, 153);
const RED: Color32 = Color32::from_rgb(251, 113, 133);
const BLUE: Color32 = Color32::from_rgb(96, 165, 250);

fn a(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn border(alpha: u8) -> Stroke {
    Stroke::new(1.0, a(SLATE, alpha))
}

fn configure_style(ctx: &Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.all_styles_mut(|style| {
        style.visuals = Visuals::dark();
        let v = &mut style.visuals;
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.window_stroke = border(40);
        v.extreme_bg_color = INPUT_BG;
        v.override_text_color = Some(TEXT_SOFT);
        v.hyperlink_color = CYAN;
        v.selection.bg_fill = a(CYAN, 70);
        v.selection.stroke = Stroke::new(1.0, CYAN);

        let inactive = egui::style::WidgetVisuals {
            bg_fill: PANEL_HI,
            weak_bg_fill: PANEL_HI,
            bg_stroke: border(40),
            corner_radius: CornerRadius::same(8),
            fg_stroke: Stroke::new(1.0, TEXT_SOFT),
            expansion: 0.0,
        };
        v.widgets.inactive = inactive.clone();
        v.widgets.noninteractive = egui::style::WidgetVisuals {
            bg_fill: PANEL,
            weak_bg_fill: PANEL,
            bg_stroke: border(28),
            ..inactive.clone()
        };
        v.widgets.hovered = egui::style::WidgetVisuals {
            bg_fill: Color32::from_rgb(22, 37, 54),
            weak_bg_fill: Color32::from_rgb(22, 37, 54),
            bg_stroke: Stroke::new(1.0, a(CYAN, 120)),
            fg_stroke: Stroke::new(1.0, TEXT),
            expansion: 0.0,
            ..inactive.clone()
        };
        v.widgets.active = egui::style::WidgetVisuals {
            bg_fill: Color32::from_rgb(26, 46, 64),
            weak_bg_fill: Color32::from_rgb(26, 46, 64),
            bg_stroke: Stroke::new(1.0, CYAN),
            fg_stroke: Stroke::new(1.0, TEXT),
            expansion: 0.0,
            ..inactive.clone()
        };
        v.widgets.open = v.widgets.active.clone();

        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(12.0, 7.0);
        style.spacing.interact_size = Vec2::new(36.0, 34.0);
        style.text_styles.insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
        style.text_styles.insert(TextStyle::Button, FontId::new(13.0, FontFamily::Proportional));
        style.text_styles.insert(TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace));
        style.text_styles.insert(TextStyle::Small, FontId::new(11.0, FontFamily::Proportional));
    });
}

fn panel_frame() -> Frame {
    Frame::new()
        .fill(PANEL)
        .stroke(border(34))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(14))
}

fn label_small(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text).size(size).color(color)
}

fn mono(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text).family(FontFamily::Monospace).size(size).color(color)
}

/// Number of newest points shown on the chart when "Keep full history" is unchecked.
const WINDOW_POINTS: usize = 100;

/// Values of both plotted lines at cursor time `x`, linearly interpolated along the drawn
/// segments (the same line the user sees). Clamps to the first/last visible sample outside the data.
/// Both series share the same time positions; voltage drives the interpolation fraction.
fn interpolate_pair(voltage: &[[f64; 2]], current: &[[f64; 2]], x: f64) -> Option<(f64, f64, f64)> {
    let n = voltage.len().min(current.len());
    if n == 0 {
        return None;
    }
    let first = voltage[0];
    let last = voltage[n - 1];
    if n == 1 || x <= first[0] {
        return Some((first[0], first[1], current[0][1]));
    }
    if x >= last[0] {
        return Some((last[0], last[1], current[n - 1][1]));
    }
    let hi = voltage[..n].partition_point(|p| p[0] < x);
    if hi == 0 {
        return Some((first[0], first[1], current[0][1]));
    }
    if hi >= n {
        return Some((last[0], last[1], current[n - 1][1]));
    }
    let lo = hi - 1;
    let (x0, v0) = (voltage[lo][0], voltage[lo][1]);
    let (x1, v1) = (voltage[hi][0], voltage[hi][1]);
    let frac = if x1 > x0 { (x - x0) / (x1 - x0) } else { 0.0 };
    let volts = v0 + (v1 - v0) * frac;
    let amps = current[lo][1] + (current[hi][1] - current[lo][1]) * frac;
    Some((x.clamp(x0, x1), volts, amps))
}

/// Slice of the recorded samples to plot. CSV export always uses the full recordings,
/// independent of this view window.
fn visible_range(total: usize, keep_all: bool) -> std::ops::Range<usize> {
    if keep_all || total <= WINDOW_POINTS {
        0..total
    } else {
        total - WINDOW_POINTS..total
    }
}

/// Fit a live series like a streaming oscilloscope: x spans the visible samples,
/// y fits the visible data with a minimum span so sensor noise isn't magnified.
fn fit_bounds(points: &[[f64; 2]], min_span_y: f64, pad: f64) -> Option<PlotBounds> {
    if points.is_empty() {
        return None;
    }
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in points {
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }
    let mid = (min_y + max_y) / 2.0;
    let half = max_y - min_y;
    let span = half.max(min_span_y);
    let vertical = span * (0.5 + pad);

    let x_first = points[0][0];
    let x_last = points[points.len() - 1][0];
    let x_span = (x_last - x_first).max(0.0);
    let x_pad = (x_span * 0.02).max(0.05);
    let mut x_lo = (x_first - x_pad).max(0.0);
    let mut x_hi = x_last + x_pad;
    if x_hi - x_lo < 2.0 {
        x_lo = x_first.max(0.0);
        x_hi = x_lo + 2.0;
    }
    Some(PlotBounds::from_min_max(
        [x_lo, mid - vertical],
        [x_hi, mid + vertical],
    ))
}

/// Save-dialog filenames without an extension get `.csv` appended (or replaced when the user
/// typed a trailing dot). An explicit different extension is left as chosen.
fn ensure_csv_extension(mut path: PathBuf) -> PathBuf {
    if path.extension().is_none_or(|ext| ext.is_empty()) {
        path.set_extension("csv");
    }
    path
}

/// Write recorded samples (always the complete run, never the chart's visible window).
fn write_csv(path: &Path, readings: &[Reading]) -> std::io::Result<()> {
    let mut writer = BufWriter::new(File::create(path)?);
    writeln!(writer, "seconds,volts,amps,watts,d_plus,d_minus,mah,wh,load_on")?;
    for r in readings {
        writeln!(
            writer,
            "{:.1},{},{},{:.4},{},{},{:.2},{:.4},{}",
            r.t, r.volts, r.amps, r.watts, r.dp, r.dm, r.mah, r.wh, if r.on { 1 } else { 0 }
        )?;
    }
    writer.flush()
}

/// Dropdown entries are exactly the ports currently reported by the OS, plus the simulator.
/// A previously selected port that disappeared must not be re-added from stale state.
fn port_options(ports: &[PortInfo]) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = ports
        .iter()
        .map(|p| (p.device.clone(), p.device.clone()))
        .collect();
    options.push(("demo".into(), "Demo simulator".into()));
    options
}

/// After a rescan: keep the selection if it is still present (or is the demo), otherwise pick the
/// first visible hardware port, or fall back to the simulator when nothing is plugged in.
fn reconcile_port_selection(selected: &mut String, ports: &[PortInfo]) {
    if selected == "demo" {
        return;
    }
    if !ports.iter().any(|p| p.device == *selected) {
        *selected = ports
            .first()
            .map(|p| p.device.clone())
            .unwrap_or_else(|| "demo".into());
    }
}

fn parse_decimal(text: &str) -> Option<f64> {
    let normalized = text.trim().replace(',', ".");
    if normalized.is_empty() {
        return None;
    }
    normalized.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn format_elapsed(seconds: f64, digits: usize) -> String {
    if !seconds.is_finite() {
        return "—".into();
    }
    let factor = 10f64.powi(digits as i32);
    let total = (seconds.max(0.0) * factor + 1e-6).floor() / factor;
    let h = (total / 3600.0).floor() as i64;
    let m = ((total % 3600.0) / 60.0).floor() as i64;
    let s = total - h as f64 * 3600.0 - m as f64 * 60.0;
    if digits > 0 {
        let secs = format!("{:0width$.digits$}", s, width = 3 + digits, digits = digits);
        if h > 0 { format!("{h}:{m:02}:{secs}") } else { format!("{m:02}:{secs}") }
    } else if h > 0 {
        format!("{h}:{m:02}:{:02}", s.floor() as i64)
    } else {
        format!("{m:02}:{:02}", s.floor() as i64)
    }
}

// --------------------------------------------------------------------------- small widgets
#[derive(Clone, Copy)]
enum BtnKind {
    Primary,
    Outline,
    Danger,
    Ghost,
}

fn styled_button(ui: &mut Ui, text: &str, kind: BtnKind, enabled: bool, size: Vec2) -> egui::Response {
    let (fill, stroke_color, fg) = match kind {
        BtnKind::Primary => (CYAN, Color32::from_rgb(130, 238, 250), Color32::from_rgb(4, 20, 26)),
        BtnKind::Outline => (Color32::from_rgb(19, 29, 42), a(SLATE, 58), TEXT_SOFT),
        BtnKind::Danger => (Color32::from_rgb(42, 25, 33), a(RED, 78), Color32::from_rgb(254, 205, 211)),
        BtnKind::Ghost => (Color32::from_rgb(17, 26, 38), a(SLATE, 38), MUTED),
    };
    let (fill, stroke_color, fg) = if enabled {
        (fill, stroke_color, fg)
    } else {
        match kind {
            BtnKind::Primary => (Color32::from_rgb(22, 76, 90), Color32::from_rgb(34, 100, 116), a(Color32::from_rgb(210, 240, 246), 120)),
            _ => (a(fill, 130), a(stroke_color, 50), a(fg, 80)),
        }
    };
    let button = Button::new(RichText::new(text).size(13.0).strong().color(fg))
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke_color))
        .corner_radius(CornerRadius::same(10))
        .min_size(size)
        .truncate();
    // add_sized constrains the button to exactly the allocated cell. Using only min_size let a
    // longer caption grow past its share of the row and collide with / push the neighbouring button.
    ui.add_enabled_ui(enabled, |ui| ui.add_sized(size, button)).inner
}

fn busy_button(ui: &mut Ui, width: f32, height: f32, text: &str, tone: Color32) -> egui::Response {
    // Reserve the whole cell once. Everything is painted directly on the painter: placing a
    // spinner with `ui.put(...)` would move the parent row cursor back to the spinner's right
    // edge, so the next button (Stop) got drawn on top of this one.
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let time = ui.input(|i| i.time) as f32;
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(10), a(tone, 44));
    painter.rect_stroke(rect, CornerRadius::same(10), Stroke::new(1.0, a(tone, 95)), egui::StrokeKind::Inside);

    let font = FontId::new(13.0, FontFamily::Proportional);
    let text_color = a(tone, 200);
    let galley = painter.layout_no_wrap(text.to_owned(), font, text_color);
    let spinner_d = 14.0;
    let gap = 8.0;
    let total_w = spinner_d + gap + galley.size().x;
    let start_x = rect.center().x - total_w / 2.0;
    let center = egui::pos2(start_x + spinner_d / 2.0, rect.center().y);

    // Lightweight rotating arc, drawn without creating a child Ui.
    let phase = time * 5.5;
    let arc: Vec<egui::Pos2> = (0..=20)
        .map(|i| {
            let angle = phase + (i as f32 / 20.0) * std::f32::consts::TAU * 0.72;
            center + Vec2::new(angle.cos(), angle.sin()) * (spinner_d / 2.0)
        })
        .collect();
    painter.add(egui::Shape::line(arc, Stroke::new(2.0, tone)));

    let text_pos = egui::pos2(start_x + spinner_d + gap, rect.center().y - galley.size().y / 2.0);
    painter.galley(text_pos, galley, text_color);
    response
}

fn chip(ui: &mut Ui, text: &str, color: Color32, filled: bool) -> egui::Response {
    Frame::new()
        .fill(if filled { a(color, 28) } else { a(SLATE, 16) })
        .stroke(Stroke::new(1.0, a(color, if filled { 72 } else { 34 })))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let (dot, _) = ui.allocate_exact_size(Vec2::new(6.0, 6.0), Sense::hover());
                ui.painter().circle_filled(dot.center(), 2.8, if filled { color } else { a(color, 180) });
                ui.label(RichText::new(text).size(9.5).strong().color(if filled { color } else { MUTED }));
            });
        })
        .response
}

fn color_swatch(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(14.0, 3.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(2), color);
}

fn brand_mark(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(40.0, 40.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(11), Color32::from_rgb(15, 32, 47));
    p.rect_stroke(rect, CornerRadius::same(11), Stroke::new(1.0, a(CYAN, 90)), egui::StrokeKind::Inside);
    let o = rect.left_top();
    let pts = vec![
        o + Vec2::new(7.0, 23.0),
        o + Vec2::new(13.0, 23.0),
        o + Vec2::new(16.0, 14.0),
        o + Vec2::new(22.0, 30.0),
        o + Vec2::new(26.0, 19.0),
        o + Vec2::new(29.0, 22.0),
        o + Vec2::new(33.0, 22.0),
    ];
    p.add(egui::Shape::line(pts, Stroke::new(2.2, CYAN)));
}

// --------------------------------------------------------------------------- app state
pub struct StudioApp {
    session: LoadSession,
    events: Receiver<Event>,
    status: SessionStatus,
    latest: Option<Reading>,
    recorded: Vec<Reading>,
    voltage_points: Vec<[f64; 2]>,
    current_points: Vec<[f64; 2]>,
    last_run_id: Option<u64>,
    ports: Vec<PortInfo>,
    selected_port: String,
    current_text: String,
    cutoff_text: String,
    action_error: Option<String>,
    local_notice: Option<String>,
    /// Chart view option: checked shows all recorded points; unchecked shows only the newest 100.
    keep_full_history: bool,
    /// Time coordinate under the mouse cursor while it is over either plot (None when outside).
    hover_x: Option<f64>,
    closing: bool,
    allow_close: bool,
}

enum HeaderAction {
    Connect,
    Disconnect,
}

impl StudioApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_style(&cc.egui_ctx);
        let (session, events) = LoadSession::new(SessionConfig::default());
        let status = session.snapshot();
        let ports = usb_ports();
        let selected_port = ports.first().map(|p| p.device.clone()).unwrap_or_else(|| "demo".to_string());
        Self {
            session,
            events,
            last_run_id: Some(status.run_id),
            status,
            latest: None,
            recorded: Vec::new(),
            voltage_points: Vec::new(),
            current_points: Vec::new(),
            ports,
            selected_port,
            current_text: "1.000".into(),
            cutoff_text: "3.00".into(),
            action_error: None,
            local_notice: None,
            keep_full_history: true,
            hover_x: None,
            closing: false,
            allow_close: false,
        }
    }

    fn drain_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Status(status) => {
                    if self.last_run_id != Some(status.run_id) {
                        self.last_run_id = Some(status.run_id);
                        self.latest = None;
                        self.recorded.clear();
                        self.voltage_points.clear();
                        self.current_points.clear();
                        self.hover_x = None;
                    }
                    self.status = status;
                }
                Event::Reading(reading) => {
                    if Some(reading.run_id) != self.last_run_id {
                        continue;
                    }
                    if reading.recorded {
                        self.voltage_points.push([reading.t, reading.volts]);
                        self.current_points.push([reading.t, reading.amps]);
                        self.recorded.push(reading.clone());
                    }
                    self.latest = Some(reading);
                }
            }
        }
    }

    fn after_action(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.action_error = None;
                self.local_notice = None;
            }
            Err(message) => self.action_error = Some(message),
        }
        self.drain_events();
    }

    fn do_connect(&mut self) {
        let result = self.session.connect(Some(&self.selected_port)).map(|_| ());
        self.after_action(result);
    }

    fn do_disconnect(&mut self) {
        self.session.disconnect();
        self.action_error = None;
        self.local_notice = None;
        self.drain_events();
    }

    fn refresh_ports(&mut self) {
        // Replace the whole list with a fresh OS scan, then make sure the selection points at
        // something that is actually in that list (or the demo simulator).
        self.ports = usb_ports();
        reconcile_port_selection(&mut self.selected_port, &self.ports);
    }

    fn export_csv(&mut self) {
        if self.recorded.is_empty() {
            return;
        }
        let dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join("Downloads"))
            .filter(|p| p.is_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let file_name = format!("ebd-usb-{}.csv", chrono::Local::now().format("%Y%m%d-%H%M%S"));
        let Some(chosen) = rfd::FileDialog::new()
            .set_title("Export EBD-USB readings as CSV")
            .set_directory(&dir)
            .set_file_name(&file_name)
            .add_filter("CSV files", &["csv"])
            .save_file()
        else {
            return; // The user cancelled the native Save dialog: nothing is written.
        };
        let path = ensure_csv_extension(chosen);
        match write_csv(&path, &self.recorded) {
            Ok(()) => {
                self.action_error = None;
                self.local_notice = Some(format!("Saved {} readings to {}", self.recorded.len(), path.display()));
            }
            Err(e) => self.action_error = Some(format!("Could not save CSV: {e}")),
        }
    }

    fn handle_close(&mut self, ctx: &Context) {
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if !self.closing {
                self.closing = true;
                self.session.begin_shutdown();
            }
        }
        if self.closing {
            if self.session.is_finished() {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(40));
            }
        }
    }
}

impl Drop for StudioApp {
    fn drop(&mut self) {
        self.session.shutdown();
    }
}

// --------------------------------------------------------------------------- drawing
impl StudioApp {
    fn draw(&mut self, ui: &mut Ui) {
        let banner = if let Some(error) = &self.action_error {
            Some(("error".to_string(), error.clone(), true))
        } else if let Some(error) = &self.status.error {
            Some(("error".to_string(), error.clone(), false))
        } else if let Some(notice) = &self.status.notice {
            Some(("info".to_string(), notice.clone(), false))
        } else {
            self.local_notice.as_ref().map(|n| ("info".to_string(), n.clone(), true))
        };
        let banner_dismissed = self.draw_banner(ui, banner);
        if banner_dismissed {
            self.action_error = None;
            self.local_notice = None;
        }

        let avail = ui.available_width();
        let gap = 18.0;
        if avail >= 1060.0 {
            let right_w = 340.0;
            let left_w = avail - right_w - gap;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.allocate_ui_with_layout(Vec2::new(left_w, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(left_w);
                    self.draw_left(ui, left_w);
                });
                ui.add_space(gap);
                ui.allocate_ui_with_layout(Vec2::new(right_w, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(right_w);
                    self.draw_controls(ui, right_w);
                    ui.add_space(13.0);
                    self.draw_summary(ui, right_w);
                });
            });
        } else {
            self.draw_left(ui, avail);
            ui.add_space(16.0);
            if avail >= 780.0 {
                let col_w = (avail - gap) / 2.0;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.allocate_ui_with_layout(Vec2::new(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(col_w);
                        self.draw_controls(ui, col_w);
                    });
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(Vec2::new(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(col_w);
                        self.draw_summary(ui, col_w);
                    });
                });
            } else {
                self.draw_controls(ui, avail);
                ui.add_space(16.0);
                self.draw_summary(ui, avail);
            }
        }

    }

    fn draw_banner(&mut self, ui: &mut Ui, banner: Option<(String, String, bool)>) -> bool {
        let Some((tone, text, dismissable)) = banner else { return false };
        let (color, icon) = if tone == "error" { (RED, "!") } else { (CYAN, "i") };
        let mut dismissed = false;
        Frame::new()
            .fill(a(color, 22))
            .stroke(Stroke::new(1.0, a(color, 58)))
            .corner_radius(CornerRadius::same(11))
            .inner_margin(Margin::symmetric(13, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon).size(14.0).color(color));
                    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(if tone == "error" { Color32::from_rgb(254, 205, 211) } else { Color32::from_rgb(165, 243, 252) })).wrap());
                    if dismissable {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(Button::new(RichText::new("x").size(11.0).color(MUTED)).fill(Color32::TRANSPARENT).stroke(Stroke::NONE)).clicked() {
                                dismissed = true;
                            }
                        });
                    }
                });
            });
        ui.add_space(14.0);
        dismissed
    }

    fn draw_header(&mut self, ui: &mut Ui) {
        let mut action: Option<HeaderAction> = None;
        let mut rescan = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            brand_mark(ui);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.label(RichText::new("EBD").size(21.0).strong().color(TEXT));
                    ui.label(RichText::new("·").size(21.0).color(CYAN));
                    ui.label(RichText::new("USB ").size(21.0).strong().color(TEXT));
                    ui.label(RichText::new("Studio").size(21.0).color(MUTED));
                });
                ui.label(label_small(format!("Real-time telemetry for your programmable load  ·  v{}", env!("CARGO_PKG_VERSION")), 11.5, MUTED));
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 9.0;
                let state = self.status.state;
                match state {
                    SessionState::Disconnected => {
                        if styled_button(ui, "Connect", BtnKind::Primary, true, Vec2::new(112.0, 40.0)).clicked() {
                            action = Some(HeaderAction::Connect);
                        }
                    }
                    SessionState::Error => {
                        if styled_button(ui, "Reset", BtnKind::Outline, true, Vec2::new(112.0, 40.0)).clicked() {
                            action = Some(HeaderAction::Disconnect);
                        }
                    }
                    SessionState::Connecting => {
                        styled_button(ui, "Connecting...", BtnKind::Outline, false, Vec2::new(132.0, 40.0));
                    }
                    SessionState::Stopping => {
                        styled_button(ui, "Stopping...", BtnKind::Outline, false, Vec2::new(112.0, 40.0));
                    }
                    SessionState::Disconnecting => {
                        styled_button(ui, "Disconnecting...", BtnKind::Outline, false, Vec2::new(142.0, 40.0));
                    }
                    _ => {
                        if styled_button(ui, "Disconnect", BtnKind::Outline, true, Vec2::new(118.0, 40.0)).clicked() {
                            action = Some(HeaderAction::Disconnect);
                        }
                    }
                }

                // status pill
                let (tone, pulse) = match state {
                    SessionState::Disconnected => (Color32::from_rgb(169, 183, 201), false),
                    SessionState::Connecting => (AMBER, true),
                    SessionState::Ready => (BLUE, false),
                    SessionState::Starting => (AMBER, true),
                    SessionState::Running => (GREEN, true),
                    SessionState::Stopping => (AMBER, true),
                    SessionState::Disconnecting => (Color32::from_rgb(169, 183, 201), true),
                    SessionState::Error => (RED, false),
                };
                let time = ui.input(|i| i.time);
                let dot_alpha = if pulse { (150.0 + 90.0 * (time * 4.0).sin()) as u8 } else { 255 };
                Frame::new()
                    .fill(a(tone, 24))
                    .stroke(Stroke::new(1.0, a(tone, 58)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 9))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;
                            let (dot, _) = ui.allocate_exact_size(Vec2::new(7.0, 7.0), Sense::hover());
                            ui.painter().circle_filled(dot.center(), 3.4, a(tone, dot_alpha));
                            ui.label(RichText::new(state.as_str()).size(12.5).strong().color(tone));
                        });
                    });

                // port picker
                let can_pick = matches!(state, SessionState::Disconnected | SessionState::Error);
                let current_port = if can_pick { self.selected_port.clone() } else { self.status.port.clone().unwrap_or_else(|| self.selected_port.clone()) };
                let mut chosen = current_port.clone();
                // Only currently visible ports + the simulator are offered. While connected the
                // picker is disabled and shows the active port name even if it was just unplugged.
                let labels = port_options(&self.ports);
                let selected_label = labels
                    .iter()
                    .find(|(id, _)| *id == current_port)
                    .map(|(_, label)| label.clone())
                    .unwrap_or_else(|| {
                        if current_port == "demo" {
                            "Demo simulator".into()
                        } else {
                            current_port.clone()
                        }
                    });
                ui.add_enabled_ui(can_pick, |ui| {
                    ui.scope(|ui| {
                        ui.visuals_mut().widgets.inactive.bg_fill = Color32::from_rgb(13, 21, 32);
                        ui.visuals_mut().widgets.hovered.bg_fill = Color32::from_rgb(18, 30, 45);
                        ui.visuals_mut().widgets.active.bg_fill = Color32::from_rgb(18, 30, 45);
                        ui.visuals_mut().widgets.inactive.bg_stroke = border(44);
                        ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::new(1.0, a(CYAN, 120));
                        ui.visuals_mut().widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_SOFT);
                        ui.spacing_mut().interact_size.y = 40.0;
                        ui.spacing_mut().button_padding = Vec2::new(10.0, 8.0);
                        ComboBox::from_id_salt("port_picker")
                            .width(180.0)
                            .selected_text(RichText::new(selected_label).size(12.5).color(TEXT_SOFT))
                            .show_ui(ui, |ui| {
                                for (id, label) in &labels {
                                    if ui.selectable_value(&mut chosen, id.clone(), label).changed() {
                                        // selection applied below
                                    }
                                }
                            });
                    });
                });
                if can_pick && chosen != current_port {
                    self.selected_port = chosen;
                }
                if can_pick {
                    let refresh = Button::new(RichText::new("Rescan").size(12.0).color(MUTED))
                        .fill(Color32::from_rgb(13, 21, 32))
                        .stroke(border(36))
                        .corner_radius(CornerRadius::same(9))
                        .min_size(Vec2::new(64.0, 40.0));
                    if ui.add(refresh).on_hover_text("Rescan USB serial ports").clicked() {
                        rescan = true;
                    }
                }
                if self.status.mode == Some(Mode::Simulated) {
                    chip(ui, "SIMULATED", VIOLET, true);
                }
            });
        });
        if rescan {
            self.refresh_ports();
        }
        match action {
            Some(HeaderAction::Connect) => self.do_connect(),
            Some(HeaderAction::Disconnect) => self.do_disconnect(),
            None => {}
        }
    }

    fn draw_left(&mut self, ui: &mut Ui, width: f32) {
        let gap = 14.0;
        let card_w = ((width - 2.0 * gap) / 3.0).floor().max(160.0);
        let volts = self.latest.as_ref().map(|r| format!("{:.3}", r.volts)).unwrap_or_else(|| "—".into());
        let amps = self.latest.as_ref().map(|r| format!("{:.4}", r.amps)).unwrap_or_else(|| "—".into());
        let watts = self.latest.as_ref().map(|r| format!("{:.3}", r.watts)).unwrap_or_else(|| "—".into());
        let live = self.latest.is_some() && self.status.state.is_connected();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            metric_card(ui, card_w, "VOLTAGE", &volts, "V", "VBUS at the load", AMBER, live);
            metric_card(ui, card_w, "CURRENT", &amps, "A", "Measured current draw", CYAN, live);
            metric_card(ui, card_w, "POWER", &watts, "W", "Voltage × current", VIOLET, live);
        });
        ui.add_space(16.0);
        self.draw_chart_panel(ui, width);
    }

    fn draw_chart_panel(&mut self, ui: &mut Ui, width: f32) {
        let content_w = (width - 32.0).max(200.0);
        let mut export_clicked = false;
        let has_history = !self.recorded.is_empty();
        let state = self.status.state;
        let latest_recorded = self.recorded.last().cloned();
        let link_live = state.is_connected();
        let pointer_pos = ui.input(|i| i.pointer.hover_pos());
        let mut next_hover_x: Option<f64> = None;

        panel_frame().show(ui, |ui| {
            ui.set_width(content_w);
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("Live telemetry").size(14.5).strong().color(TEXT));
                    ui.label(label_small("Voltage and current over the recorded run", 11.5, FAINT));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let export = styled_button(ui, "Export CSV", BtnKind::Ghost, has_history, Vec2::new(104.0, 32.0));
                    if export.on_hover_text("Save recorded readings to ~/Downloads").clicked() {
                        export_clicked = true;
                    }
                    chip(ui, if link_live { "LIVE" } else { "IDLE" }, if link_live { GREEN } else { FAINT }, link_live);
                    ui.add_space(4.0);
                    ui.add(
                        egui::Checkbox::new(
                            &mut self.keep_full_history,
                            RichText::new("Keep full history").size(11.5).color(TEXT_SOFT),
                        ),
                    )
                    .on_hover_text(
                        "Checked: plot every recorded point of the run (compressed to fit).\n\
                         Unchecked: plot only the newest 100 points, moving in real time.\n\
                         CSV export always includes every recorded point.",
                    );
                });
            });
            ui.add_space(8.0);

            // The chart view is the only thing the checkbox changes: recordings stay complete.
            let total_points = self.voltage_points.len();
            let range = visible_range(total_points, self.keep_full_history);
            let visible_count = range.len();
            let voltage_view = &self.voltage_points[range.clone()];
            let current_view = &self.current_points[range];

            // Legend: while the mouse is over either plot, show the values of both lines at that
            // x position (interpolated along the drawn segments). Otherwise show the newest sample.
            if let Some(r) = &latest_recorded {
                let cursor_values = self
                    .hover_x
                    .and_then(|x| interpolate_pair(voltage_view, current_view, x));
                let (shown_t, shown_volts, shown_amps, on_cursor) = match cursor_values {
                    Some((t, volts, amps)) => (t, volts, amps, true),
                    None => (r.t, r.volts, r.amps, false),
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if on_cursor {
                        ui.label(RichText::new("CURSOR").size(9.5).strong().color(CYAN));
                        ui.add_space(2.0);
                    }
                    ui.label(label_small("Elapsed", 11.5, MUTED));
                    ui.label(mono(format_elapsed(shown_t, 1), 11.5, TEXT_SOFT));
                    ui.add_space(12.0);
                    color_swatch(ui, AMBER);
                    ui.label(label_small("Voltage", 11.5, MUTED));
                    ui.label(mono(format!("{shown_volts:.3} V"), 11.5, TEXT));
                    ui.add_space(12.0);
                    color_swatch(ui, CYAN);
                    ui.label(label_small("Current", 11.5, MUTED));
                    ui.label(mono(format!("{shown_amps:.4} A"), 11.5, TEXT));
                });
            } else {
                ui.add_space(21.0);
            }
            ui.add_space(2.0);

            let link_id = egui::Id::unique("telemetry-stack-link");
            let plot_height = if content_w < 620.0 { 158.0 } else { 190.0 };
            let voltage_bounds = fit_bounds(voltage_view, 0.25, 0.08)
                .unwrap_or_else(|| PlotBounds::from_min_max([0.0, 3.0], [10.0, 4.3]));
            let current_bounds = fit_bounds(current_view, 0.12, 0.10)
                .unwrap_or_else(|| PlotBounds::from_min_max([0.0, -0.05], [10.0, 1.2]));
            let chart_rect = ui
                .scope(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let voltage_response = Plot::new("voltage_plot")
                        .height(plot_height)
                        .show_background(false)
                        .link_axis(link_id, [true, false])
                        .link_cursor(link_id, [true, false])
                        .show_axes([false, true])
                        .show_grid([false, true])
                        .allow_zoom(false)
                        .allow_scroll(false)
                        .allow_drag(false)
                        .allow_boxed_zoom(false)
                        .allow_double_click_reset(false)
                        .y_axis_label(RichText::new("Voltage (V)").size(11.0).color(AMBER))
                        .y_axis_min_width(58.0)
                        .y_axis_formatter(|mark, _| format!("{:.2}", mark.value))
                        .grid_color(a(SLATE, 22))
                        .cursor_color(a(SLATE, 130))
                        .show(ui, |plot_ui| {
                            plot_ui.set_plot_bounds(voltage_bounds);
                            if !voltage_view.is_empty() {
                                plot_ui.line(Line::new("Voltage", voltage_view.to_vec()).color(AMBER).width(2.0));
                            }
                        });
                    if let Some(pos) = pointer_pos {
                        if voltage_response.response.rect.contains(pos) {
                            next_hover_x = Some(voltage_response.transform.value_from_position(pos).x);
                        }
                    }
                    let current_response = Plot::new("current_plot")
                        .height(plot_height)
                        .show_background(false)
                        .link_axis(link_id, [true, false])
                        .link_cursor(link_id, [true, false])
                        .show_grid([true, true])
                        .allow_zoom(false)
                        .allow_scroll(false)
                        .allow_drag(false)
                        .allow_boxed_zoom(false)
                        .allow_double_click_reset(false)
                        .y_axis_label(RichText::new("Current (A)").size(11.0).color(CYAN))
                        .y_axis_min_width(58.0)
                        .y_axis_formatter(|mark, _| format!("{:.3}", mark.value))
                        .x_axis_formatter(|mark, _| {
                            let step = mark.step_size.abs();
                            let digits = if step >= 1.0 - 1e-9 { 0 } else if step >= 0.1 - 1e-9 { 1 } else { 2 };
                            format_elapsed(mark.value, digits)
                        })
                        .grid_color(a(SLATE, 22))
                        .cursor_color(a(SLATE, 130))
                        .show(ui, |plot_ui| {
                            plot_ui.set_plot_bounds(current_bounds);
                            if !current_view.is_empty() {
                                plot_ui.line(Line::new("Current", current_view.to_vec()).color(CYAN).width(2.0));
                            }
                        });
                    if next_hover_x.is_none() {
                        if let Some(pos) = pointer_pos {
                            if current_response.response.rect.contains(pos) {
                                next_hover_x = Some(current_response.transform.value_from_position(pos).x);
                            }
                        }
                    }
                })
                .response
                .rect;

            if self.recorded.is_empty() {
                let (title, hint) = match state {
                    SessionState::Disconnected => ("No device connected", "Pick a USB port or the Demo simulator above, then press Connect."),
                    SessionState::Connecting => ("Establishing link", "Opening the port and waiting for the first valid frame..."),
                    SessionState::Ready => ("Load is off", "Set a current and start the load to record a discharge curve."),
                    SessionState::Error => ("No telemetry to plot", "Reset the connection after checking the message above."),
                    _ => ("Waiting for readings", "The chart starts drawing as soon as the load is on."),
                };
                let center = chart_rect.center();
                let painter = ui.painter();
                let bg_rect = egui::Rect::from_center_size(center, Vec2::new(390.0, 74.0));
                painter.rect_filled(bg_rect, CornerRadius::same(12), PANEL);
                painter.text(center - Vec2::new(0.0, 10.0), Align2::CENTER_CENTER, title, FontId::new(14.0, FontFamily::Proportional), TEXT_SOFT);
                painter.text(center + Vec2::new(0.0, 12.0), Align2::CENTER_CENTER, hint, FontId::new(11.5, FontFamily::Proportional), FAINT);
            }

            ui.add_space(2.0);
            let view_note = if total_points == 0 {
                "Live auto-scaling view · hover for cursor values".to_string()
            } else if self.keep_full_history {
                format!("Showing all {total_points} recorded points · hover the chart for cursor values")
            } else {
                format!("Showing newest {visible_count} of {total_points} points · CSV keeps all · hover for cursor values")
            };
            ui.horizontal(|ui| {
                ui.label(label_small(view_note, 10.5, FAINT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let recording = matches!(state, SessionState::Starting | SessionState::Running | SessionState::Stopping);
                    ui.label(label_small(if recording { "Recording" } else { "Idle readings update the cards only" }, 10.5, FAINT));
                });
            });
        });
        if next_hover_x != self.hover_x {
            self.hover_x = next_hover_x;
            // The legend is drawn before the plots, so refresh once to show the cursor values
            // immediately even when the session is idle and not otherwise repainting.
            ui.ctx().request_repaint();
        }
        if export_clicked {
            self.export_csv();
        }
    }

    fn draw_controls(&mut self, ui: &mut Ui, width: f32) {
        let content_w = (width - 32.0).max(200.0);
        let state = self.status.state;
        let parsed_current = parse_decimal(&self.current_text);
        let parsed_cutoff = parse_decimal(&self.cutoff_text);
        let current_valid = parsed_current.is_some_and(|v| (0.001..=4.0).contains(&v));
        let cutoff_valid = parsed_cutoff.is_some_and(|v| (0.0..=21.0).contains(&v));
        let current_value = parsed_current.unwrap_or(f64::NAN);
        let cutoff_value = parsed_cutoff.unwrap_or(f64::NAN);
        let dirty = match &self.status.target {
            None => true,
            Some(t) => {
                !current_valid
                    || !cutoff_valid
                    || (current_value * 1000.0).round() != (t.current * 1000.0).round()
                    || (cutoff_value * 100.0).round() != (t.cutoff * 100.0).round()
            }
        };
        let input_locked = matches!(state, SessionState::Starting | SessionState::Stopping | SessionState::Disconnecting);
        let mut start_clicked = false;
        let mut stop_clicked = false;

        panel_frame().show(ui, |ui| {
            ui.set_width(content_w);
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("Load control").size(14.5).strong().color(TEXT));
                    ui.label(label_small("Constant-current discharge", 11.5, FAINT));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if state == SessionState::Running {
                        chip(ui, "LOAD ON", GREEN, true);
                    } else {
                        chip(ui, "CC MODE", FAINT, false);
                    }
                });
            });
            ui.add_space(6.0);

            // Current setpoint
            ui.horizontal(|ui| {
                ui.label(label_small("Current setpoint", 12.0, TEXT_SOFT).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(mono("0.001 – 4.000 A", 10.5, FAINT));
                });
            });
            let cur_resp = decimal_field(ui, "current_input", &mut self.current_text, "A", content_w, current_valid, !input_locked);
            if cur_resp.lost_focus() && current_valid {
                self.current_text = format!("{:.3}", current_value);
            }
            let mut slider_value = if current_valid { current_value.clamp(0.001, 4.0) } else { 1.0 };
            ui.scope(|ui| {
                ui.spacing_mut().slider_width = (content_w - 12.0).max(80.0);
                ui.visuals_mut().selection.bg_fill = CYAN;
                ui.visuals_mut().widgets.inactive.bg_fill = a(SLATE, 40);
                let resp = ui.add_enabled(
                    !input_locked,
                    egui::Slider::new(&mut slider_value, 0.001..=4.0)
                        .show_value(false)
                        .trailing_fill(true)
                        .step_by(0.001),
                );
                if resp.changed() {
                    self.current_text = format!("{:.3}", slider_value);
                }
            });
            ui.horizontal(|ui| {
                ui.label(mono("1 mA", 10.0, FAINT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(mono("4 A", 10.0, FAINT));
                });
            });
            if !current_valid {
                ui.label(label_small("Enter a current between 0.001 A and 4 A.", 11.0, Color32::from_rgb(253, 164, 175)));
            }
            ui.add_space(4.0);

            // Cutoff voltage
            ui.horizontal(|ui| {
                ui.label(label_small("Cutoff voltage", 12.0, TEXT_SOFT).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(mono("0 – 21 V", 10.5, FAINT));
                });
            });
            let cutoff_resp = decimal_field(ui, "cutoff_input", &mut self.cutoff_text, "V", content_w, cutoff_valid, !input_locked);
            if cutoff_resp.lost_focus() && cutoff_valid {
                self.cutoff_text = format!("{:.2}", cutoff_value);
            }
            ui.add(egui::Label::new(label_small("The load switches itself off when VBUS drops below this. Use 0 to disable the cutoff.", 11.0, FAINT)).wrap());
            if !cutoff_valid {
                ui.label(label_small("Enter a cutoff between 0 V and 21 V.", 11.0, Color32::from_rgb(253, 164, 175)));
            }

            if state == SessionState::Running {
                if let Some(t) = &self.status.target {
                    ui.add_space(6.0);
                    let target_text = format!("On device: {:.3} A · cutoff {:.2} V", t.current, t.cutoff);
                    Frame::new()
                        .fill(a(GREEN, 16))
                        .stroke(Stroke::new(1.0, a(GREEN, 42)))
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(Margin::symmetric(11, 6))
                        .show(ui, |ui| {
                            ui.set_width((content_w - 24.0).max(100.0));
                            ui.horizontal(|ui| {
                                let (dot, _) = ui.allocate_exact_size(Vec2::new(7.0, 7.0), Sense::hover());
                                ui.painter().circle_filled(dot.center(), 3.0, GREEN);
                                ui.label(RichText::new(target_text).size(11.5).color(Color32::from_rgb(134, 239, 172)));
                            });
                        });
                }
            }

            ui.add_space(6.0);
            let gap = 9.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                let avail = content_w.max(120.0);
                let btn_h = 42.0;
                match state {
                    SessionState::Running => {
                        // Give the changing caption ("Update setpoints" / "Setpoints applied")
                        // a fixed, roomy cell; the Stop button gets the rest of the row.
                        let w1 = ((avail - gap) * 0.60).floor();
                        let w2 = avail - gap - w1;
                        if styled_button(ui, if dirty { "Update setpoints" } else { "Setpoints applied" }, BtnKind::Primary, dirty && current_valid && cutoff_valid, Vec2::new(w1, btn_h)).clicked() {
                            start_clicked = true;
                        }
                        if styled_button(ui, "Stop load", BtnKind::Danger, true, Vec2::new(w2, btn_h)).clicked() {
                            stop_clicked = true;
                        }
                    }
                    SessionState::Starting => {
                        let w1 = ((avail - gap) * 0.60).floor();
                        let w2 = avail - gap - w1;
                        busy_button(ui, w1, btn_h, "Starting...", CYAN);
                        if styled_button(ui, "Stop", BtnKind::Danger, true, Vec2::new(w2, btn_h)).clicked() {
                            stop_clicked = true;
                        }
                    }
                    SessionState::Stopping => {
                        busy_button(ui, avail, btn_h, "Switching off...", CYAN);
                    }
                    SessionState::Disconnecting => {
                        busy_button(ui, avail, btn_h, "Disconnecting...", CYAN);
                    }
                    _ => {
                        let enabled = state == SessionState::Ready && current_valid && cutoff_valid;
                        if styled_button(ui, "Start load", BtnKind::Primary, enabled, Vec2::new(avail, btn_h)).clicked() {
                            start_clicked = true;
                        }
                    }
                }
            });
            ui.add_space(6.0);
            ui.add(egui::Label::new(label_small("Disconnect and quit switch the load off first. After an error, check the load itself.", 11.0, FAINT)).wrap());
        });

        if start_clicked {
            if let (Some(current), Some(cutoff)) = (parsed_current, parsed_cutoff) {
                let result = self.session.start_load(current, cutoff).map(|_| ());
                self.after_action(result);
            }
        }
        if stop_clicked {
            let result = self.session.stop_load().map(|_| ());
            self.after_action(result);
        }
    }

    fn draw_summary(&mut self, ui: &mut Ui, width: f32) {
        let content_w = (width - 32.0).max(200.0);
        let state = self.status.state;
        let latest = self.latest.as_ref();
        let run_label = if matches!(state, SessionState::Starting | SessionState::Running | SessionState::Stopping) {
            "RUNNING"
        } else if latest.is_some_and(|r| r.recorded || r.mah > 0.0 || r.wh > 0.0) {
            "LAST RUN"
        } else {
            "IDLE"
        };
        panel_frame().show(ui, |ui| {
            ui.set_width(content_w);
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("Run summary").size(14.5).strong().color(TEXT));
                    ui.label(label_small("Charge, energy and elapsed time", 11.5, FAINT));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    chip(ui, run_label, if run_label == "RUNNING" { GREEN } else { FAINT }, run_label == "RUNNING");
                });
            });
            ui.add_space(6.0);
            egui::Grid::new("summary_grid")
                .num_columns(2)
                .spacing(Vec2::new(24.0, 8.0))
                .min_col_width((content_w - 24.0) / 2.0)
                .show(ui, |ui| {
                    summary_item(ui, "Charge", latest.map(|r| format!("{:.1}", r.mah)).unwrap_or_else(|| "—".into()), Some("mAh"));
                    summary_item(ui, "Energy", latest.map(|r| format!("{:.3}", r.wh)).unwrap_or_else(|| "—".into()), Some("Wh"));
                    ui.end_row();
                    summary_item(ui, "Elapsed", latest.map(|r| format_elapsed(r.t, 0)).unwrap_or_else(|| "—".into()), None);
                    summary_item(ui, "Load state", latest.map(|r| if r.on { "ON" } else { "OFF" }.to_string()).unwrap_or_else(|| "—".into()), None);
                    ui.end_row();
                });
            ui.add_space(9.0);
            ui.separator();
            ui.add_space(6.0);
            ui.label(RichText::new("USB DATA LINES").size(9.5).strong().color(FAINT));
            ui.add_space(2.0);
            let cell_w = ((content_w - 9.0) / 2.0).floor();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 9.0;
                usb_cell(ui, cell_w, "D+", latest.map(|r| format!("{:.3} V", r.dp)).unwrap_or_else(|| "— V".into()));
                usb_cell(ui, cell_w, "D-", latest.map(|r| format!("{:.3} V", r.dm)).unwrap_or_else(|| "— V".into()));
            });
        });
    }
}

impl eframe::App for StudioApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events();
        self.handle_close(&ctx);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(28, 18)))
            .show(ui, |ui| {
                ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                    ui.set_width(ui.available_width());
                    self.draw_header(ui);
                    ui.add_space(16.0);
                    self.draw(ui);
                });
            });
        if self.closing || self.status.state.is_connected() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}

// --------------------------------------------------------------------------- widgets
fn metric_card(ui: &mut Ui, width: f32, label: &str, value: &str, unit: &str, hint: &str, accent: Color32, live: bool) {
    Frame::new()
        .fill(PANEL)
        .stroke(border(32))
        .corner_radius(CornerRadius::same(15))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.set_width((width - 38.0).max(80.0));
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(label).size(10.5).strong().color(MUTED));
                    if live {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let (dot, _) = ui.allocate_exact_size(Vec2::new(7.0, 7.0), Sense::hover());
                            ui.painter().circle_filled(dot.center(), 3.0, GREEN);
                        });
                    }
                });
                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 7.0;
                    let empty = value == "—";
                    ui.label(RichText::new(value).family(FontFamily::Monospace).size(34.0).strong().color(if empty { MUTED } else { Color32::from_rgb(246, 249, 253) }));
                    ui.label(RichText::new(unit).family(FontFamily::Monospace).size(15.0).color(a(accent, 235)));
                });
                ui.add_space(2.0);
                ui.label(label_small(hint, 11.0, FAINT));
            });
        });
}

fn decimal_field(ui: &mut Ui, id: &str, text: &mut String, unit: &str, width: f32, valid: bool, enabled: bool) -> egui::Response {
    let stroke_color = if valid { a(SLATE, 58) } else { a(RED, 180) };
    let frame = Frame::new()
        .fill(INPUT_BG)
        .stroke(Stroke::new(1.0, stroke_color))
        .corner_radius(CornerRadius::same(11))
        .inner_margin(Margin::symmetric(13, 7));
    let inner_w = (width - 28.0).max(100.0);
    frame
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.horizontal(|ui| {
                let edit = ui.add_enabled(
                    enabled,
                    TextEdit::singleline(text)
                        .id_salt(id)
                        .frame(Frame::NONE)
                        .font(FontId::monospace(20.0))
                        .text_color(if enabled { TEXT } else { MUTED })
                        .desired_width((inner_w - 34.0).max(40.0)),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(unit).family(FontFamily::Monospace).size(13.0).color(MUTED));
                });
                edit
            })
            .inner
        })
        .inner
}

fn summary_item(ui: &mut Ui, label: &str, value: String, unit: Option<&str>) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(RichText::new(label.to_uppercase()).size(9.5).strong().color(FAINT));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let empty = value == "—";
            ui.label(RichText::new(value).family(FontFamily::Monospace).size(21.0).strong().color(if empty { MUTED } else { TEXT }));
            if let Some(unit) = unit {
                ui.label(RichText::new(unit).family(FontFamily::Monospace).size(11.0).color(MUTED));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_formatting_handles_subsecond_and_hours() {
        assert_eq!(format_elapsed(0.0, 1), "00:00.0");
        assert_eq!(format_elapsed(6.04, 1), "00:06.0");
        assert_eq!(format_elapsed(65.0, 0), "01:05");
        assert_eq!(format_elapsed(3665.0, 0), "1:01:05");
        assert_eq!(format_elapsed(f64::NAN, 0), "—");
    }

    #[test]
    fn decimal_parser_accepts_dot_and_comma() {
        assert_eq!(parse_decimal("1.000"), Some(1.0));
        assert_eq!(parse_decimal("0,5"), Some(0.5));
        assert_eq!(parse_decimal(" 3.00 "), Some(3.0));
        assert_eq!(parse_decimal(""), None);
        assert_eq!(parse_decimal("abc"), None);
        assert_eq!(parse_decimal("NaN"), None);
    }

    #[test]
    fn fit_bounds_tracks_data_and_keeps_minimum_span() {
        assert!(fit_bounds(&[], 0.25, 0.08).is_none());
        let flat = fit_bounds(&[[0.0, 1.0], [2.0, 1.0]], 0.2, 0.1).unwrap();
        assert_eq!(flat.min()[0], 0.0);
        assert!((flat.max()[0] - 2.05).abs() < 1e-9);
        assert!((flat.max()[1] - flat.min()[1]) - 0.24 < 1e-9);
        let rising = fit_bounds(&[[0.0, 4.0], [1.0, 4.4]], 0.2, 0.1).unwrap();
        assert!(rising.min()[1] < 4.0 && rising.max()[1] > 4.4);
        // a single point still gets a readable minimum-width viewport
        let first = fit_bounds(&[[0.0, 4.1]], 0.2, 0.1).unwrap();
        assert_eq!(first.min()[0], 0.0);
        assert_eq!(first.max()[0], 2.0);
    }

    #[test]
    fn cursor_values_interpolate_both_lines_at_cursor_position() {
        let voltage = [[0.0, 4.0], [2.0, 4.2], [4.0, 4.0]];
        let current = [[0.0, 1.0], [2.0, 0.8], [4.0, 1.0]];

        // Exactly on a sample.
        let (t, v, a) = interpolate_pair(&voltage, &current, 2.0).unwrap();
        assert_eq!(t, 2.0);
        assert!((v - 4.2).abs() < 1e-9 && (a - 0.8).abs() < 1e-9);

        // Midway along each drawn line segment: both values follow their own line.
        let (t, v, a) = interpolate_pair(&voltage, &current, 1.0).unwrap();
        assert_eq!(t, 1.0);
        assert!((v - 4.1).abs() < 1e-9, "voltage at cursor {v}");
        assert!((a - 0.9).abs() < 1e-9, "current at cursor {a}");

        let (t, v, a) = interpolate_pair(&voltage, &current, 3.5).unwrap();
        assert_eq!(t, 3.5);
        assert!((v - 4.05).abs() < 1e-9, "voltage at cursor {v}");
        assert!((a - 0.95).abs() < 1e-9, "current at cursor {a}");

        // Padding before/after the samples clamps to the first/last point.
        assert_eq!(interpolate_pair(&voltage, &current, -5.0), Some((0.0, 4.0, 1.0)));
        assert_eq!(interpolate_pair(&voltage, &current, 99.0), Some((4.0, 4.0, 1.0)));
        assert_eq!(interpolate_pair(&voltage[..1], &current[..1], 50.0), Some((0.0, 4.0, 1.0)));
        assert!(interpolate_pair(&[], &[], 1.0).is_none());
    }

    #[test]
    fn rescan_drops_ports_that_are_no_longer_visible() {
        let port = |name: &str| PortInfo { device: name.into(), description: name.into() };
        let both = vec![port("/dev/cu.ebd-a"), port("/dev/cu.ebd-b")];
        let only_b = vec![port("/dev/cu.ebd-b")];

        // Dropdown is built only from the fresh scan + simulator; no stale insertion.
        assert_eq!(
            port_options(&only_b),
            vec![
                ("/dev/cu.ebd-b".to_string(), "/dev/cu.ebd-b".to_string()),
                ("demo".to_string(), "Demo simulator".to_string()),
            ]
        );
        assert!(!port_options(&only_b).iter().any(|(id, _)| id == "/dev/cu.ebd-a"));

        // Selection that is still visible is kept.
        let mut selected = "/dev/cu.ebd-a".to_string();
        reconcile_port_selection(&mut selected, &both);
        assert_eq!(selected, "/dev/cu.ebd-a");

        // Selection unplugged: moves to the first remaining visible port.
        reconcile_port_selection(&mut selected, &only_b);
        assert_eq!(selected, "/dev/cu.ebd-b");

        // Nothing visible: falls back to the simulator.
        let none: Vec<PortInfo> = Vec::new();
        reconcile_port_selection(&mut selected, &none);
        assert_eq!(selected, "demo");
        assert_eq!(port_options(&none), vec![("demo".to_string(), "Demo simulator".to_string())]);

        // An explicitly chosen simulator selection stays on the simulator.
        let mut demo = "demo".to_string();
        reconcile_port_selection(&mut demo, &both);
        assert_eq!(demo, "demo");
    }

    #[test]
    fn save_dialog_filename_gets_csv_extension_when_missing() {
        assert_eq!(ensure_csv_extension(PathBuf::from("/tmp/run")), PathBuf::from("/tmp/run.csv"));
        assert_eq!(ensure_csv_extension(PathBuf::from("/tmp/run.csv")), PathBuf::from("/tmp/run.csv"));
        assert_eq!(ensure_csv_extension(PathBuf::from("/tmp/run.")), PathBuf::from("/tmp/run.csv"));
        assert_eq!(ensure_csv_extension(PathBuf::from("/tmp/run.txt")), PathBuf::from("/tmp/run.txt"));
    }

    #[test]
    fn csv_export_writes_every_recorded_point() {
        let sample = |i: usize, on: bool| Reading {
            run_id: 1,
            t: i as f64 * 0.1,
            ts: 0.0,
            volts: 4.0,
            amps: 1.0,
            watts: 4.0,
            dp: 2.0,
            dm: 2.0,
            mah: 0.1 * i as f64,
            wh: 0.4 * i as f64,
            on,
            recorded: on,
        };
        // Two plotted points plus an off/idle sample: export takes the recordings slice as-is,
        // independent of the chart's visible window.
        let readings = vec![sample(0, true), sample(1, true), sample(2, false)];
        let path = std::env::temp_dir().join(format!("ebd-usb-csv-test-{}.csv", std::process::id()));
        write_csv(&path, &readings).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "seconds,volts,amps,watts,d_plus,d_minus,mah,wh,load_on");
        assert_eq!(lines[1], "0.0,4,1,4.0000,2,2,0.00,0.0000,1");
        assert_eq!(lines[3], "0.2,4,1,4.0000,2,2,0.20,0.8000,0");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn starting_spinner_button_does_not_overlap_stop_button() {
        let mut rects = None;
        egui::__run_test_ui(|ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 9.0;
                let busy = busy_button(ui, 179.0, 42.0, "Starting...", CYAN);
                let stop = styled_button(ui, "Stop", BtnKind::Danger, true, Vec2::new(120.0, 42.0));
                rects = Some((busy.rect, stop.rect));
            });
        });
        let (busy, stop) = rects.expect("buttons were drawn");
        assert!(
            stop.min.x >= busy.max.x + 8.5,
            "Stop button must start after the busy button plus spacing: busy={busy:?} stop={stop:?}"
        );
        assert!((busy.width() - 179.0).abs() < 0.5, "busy width {}", busy.width());
        assert!((stop.width() - 120.0).abs() < 0.5, "stop width {}", stop.width());
    }

    #[test]
    fn history_checkbox_only_changes_the_visible_window() {
        assert_eq!(visible_range(0, true), 0..0);
        assert_eq!(visible_range(0, false), 0..0);
        assert_eq!(visible_range(40, true), 0..40);
        assert_eq!(visible_range(40, false), 0..40); // fewer than 100: show all available
        assert_eq!(visible_range(100, false), 0..100);
        assert_eq!(visible_range(101, false), 1..101);
        assert_eq!(visible_range(250, false), 150..250); // newest 100 in real time
        assert_eq!(visible_range(250, true), 0..250); // full compressed history
        // Full-window bounds span the whole run; windowed bounds follow the newest samples.
        let all: Vec<[f64; 2]> = (0..250).map(|i| [i as f64, 4.0]).collect();
        let full = fit_bounds(&all[visible_range(all.len(), true)], 0.2, 0.1).unwrap();
        let tail = fit_bounds(&all[visible_range(all.len(), false)], 0.2, 0.1).unwrap();
        assert_eq!(full.min()[0], 0.0);
        assert!((full.max()[0] - 253.98).abs() < 0.02);
        assert!(tail.min()[0] > 147.0 && tail.min()[0] < 150.0);
        assert!(tail.max()[0] > 250.0 && tail.max()[0] < 251.2);
    }
}

fn usb_cell(ui: &mut Ui, width: f32, name: &str, reading: String) {
    Frame::new()
        .fill(INPUT_BG)
        .stroke(border(30))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width((width - 22.0).max(60.0));
            ui.horizontal(|ui| {
                ui.label(label_small(name, 11.0, MUTED).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(reading).family(FontFamily::Monospace).size(11.5).color(TEXT_SOFT));
                });
            });
        });
}
