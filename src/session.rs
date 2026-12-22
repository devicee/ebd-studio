//! Thread-owned load session: one worker thread owns the transport and runs the
//! device state machine; the UI sends intents through `LoadSession` methods and
//! receives status/reading events on a channel.

use std::fmt;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::protocol::{command, parse, CONNECT, DISCONNECT, START, TOGGLE, UPDATE};
use crate::simulator::SimulatedTransport;
use crate::transport::{find_port, DeviceError, SerialTransport, Transport};

pub const RESEND_AFTER_SECS: f64 = 2.0;
pub const STOP_TIMEOUT_SECS: f64 = 15.0;
pub const MAX_START_ATTEMPTS: u32 = 5;
pub const AUTO_OFF_NOTICE: &str =
    "Load switched itself off (cutoff voltage reached, or it's the button).";
pub const STOPPED_NOTICE: &str = "Load switched off.";
pub const NO_DATA_MESSAGE: &str =
    "No data from the load. It may still be on: disconnect the source under test, then re-plug the load (it can hang).";
pub const WONT_START_MESSAGE: &str =
    "The load won't switch on. Is VBUS above the cutoff voltage?";
pub const STOP_FAILED_MESSAGE: &str = "Could not confirm the load is off. Disconnect the source under test.";
pub const ALREADY_ON_NOTICE: &str = "The load is already on. Press Stop load to switch it off.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Disconnected,
    Connecting,
    Ready,
    Starting,
    Running,
    Stopping,
    Disconnecting,
    Error,
}

impl SessionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Connecting => "Connecting",
            Self::Ready => "Ready",
            Self::Starting => "Starting load",
            Self::Running => "Load active",
            Self::Stopping => "Switching off",
            Self::Disconnecting => "Disconnecting",
            Self::Error => "Device error",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }

    pub fn is_connected(self) -> bool {
        matches!(
            self,
            Self::Connecting | Self::Ready | Self::Starting | Self::Running | Self::Stopping | Self::Disconnecting
        )
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Hardware,
    Simulated,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Setpoints {
    pub current: f64,
    pub cutoff: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionStatus {
    pub state: SessionState,
    pub port: Option<String>,
    pub mode: Option<Mode>,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub target: Option<Setpoints>,
    pub run_id: u64,
}

impl Default for SessionStatus {
    fn default() -> Self {
        Self {
            state: SessionState::Disconnected,
            port: None,
            mode: None,
            error: None,
            notice: None,
            target: None,
            run_id: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Reading {
    pub run_id: u64,
    /// Seconds since the current run started; frozen once the run ends.
    pub t: f64,
    pub ts: f64,
    pub volts: f64,
    pub amps: f64,
    pub watts: f64,
    pub dp: f64,
    pub dm: f64,
    pub mah: f64,
    pub wh: f64,
    pub on: bool,
    /// True only for samples taken with the load on during an active run.
    pub recorded: bool,
}

#[derive(Debug, Clone)]
pub enum Event {
    Status(SessionStatus),
    Reading(Reading),
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub sim_tick: Duration,
    pub sim_capacity_mah: f64,
    pub resend_after: Duration,
    pub stop_timeout: Duration,
    pub max_start_attempts: u32,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            sim_tick: Duration::from_millis(100),
            sim_capacity_mah: 30.0,
            resend_after: Duration::from_secs_f64(RESEND_AFTER_SECS),
            stop_timeout: Duration::from_secs_f64(STOP_TIMEOUT_SECS),
            max_start_attempts: MAX_START_ATTEMPTS,
        }
    }
}

enum WorkerCmd {
    Connect { port: String, mode: Mode },
    Shutdown,
}

struct Core {
    status: SessionStatus,
    target_counts: Option<(i64, i64)>,
    wants_shutdown: bool,
    last_write: Option<Instant>,
    stop_deadline: Option<Instant>,
    disconnect_after: bool,
    start_attempts: u32,
}

impl Core {
    fn new() -> Self {
        Self {
            status: SessionStatus::default(),
            target_counts: None,
            wants_shutdown: false,
            last_write: None,
            stop_deadline: None,
            disconnect_after: false,
            start_attempts: 0,
        }
    }
}

pub struct LoadSession {
    core: Arc<Mutex<Core>>,
    commands: Sender<WorkerCmd>,
    events: Sender<Event>,
    worker: Option<JoinHandle<()>>,
    stop_timeout: Duration,
}

impl LoadSession {
    /// Create a session and return it with the event receiver the UI/CLI drains.
    pub fn new(config: SessionConfig) -> (Self, Receiver<Event>) {
        let (event_tx, event_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let core = Arc::new(Mutex::new(Core::new()));
        let worker_core = Arc::clone(&core);
        let worker_events = event_tx.clone();
        let stop_timeout = config.stop_timeout;
        let worker = thread::Builder::new()
            .name("ebd-load-session".into())
            .spawn(move || worker_main(worker_core, worker_events, cmd_rx, config))
            .expect("spawn load session worker");
        (
            Self { core, commands: cmd_tx, events: event_tx, worker: Some(worker), stop_timeout },
            event_rx,
        )
    }

    pub fn snapshot(&self) -> SessionStatus {
        self.core.lock().unwrap().status.clone()
    }

    /// Open a hardware port, or use "demo" for the built-in simulator.
    pub fn connect(&self, port: Option<&str>) -> Result<SessionStatus, String> {
        let resolved = match port {
            None | Some("") | Some("auto") => {
                find_port().map_err(|e: DeviceError| e.to_string())?
            }
            Some(p) => p.to_string(),
        };
        let mode = if resolved == "demo" { Mode::Simulated } else { Mode::Hardware };
        {
            let mut core = self.core.lock().unwrap();
            let state = core.status.state;
            if !matches!(state, SessionState::Disconnected | SessionState::Error) {
                return Err(format!("Cannot connect while {state}."));
            }
            core.status = SessionStatus {
                state: SessionState::Connecting,
                port: Some(resolved.clone()),
                mode: Some(mode),
                error: None,
                notice: None,
                target: None,
                run_id: core.status.run_id + 1,
            };
            core.target_counts = None;
            core.last_write = None;
            core.disconnect_after = false;
            core.start_attempts = 0;
            emit_status(&core, &self.events);
        }
        let _ = self.commands.send(WorkerCmd::Connect { port: resolved, mode });
        Ok(self.snapshot())
    }

    /// Start a new constant-current discharge, or update setpoints while running.
    pub fn start_load(&self, current: f64, cutoff: f64) -> Result<SessionStatus, String> {
        if !current.is_finite() || !(0.001..=4.0).contains(&current) {
            return Err("Current must be between 0.001 A and 4 A.".into());
        }
        if !cutoff.is_finite() || !(0.0..=21.0).contains(&cutoff) {
            return Err("Cutoff must be between 0 V and 21 V.".into());
        }
        let counts = ((current * 1000.0).round() as i64, (cutoff * 100.0).round() as i64);
        let target = Setpoints { current: counts.0 as f64 / 1000.0, cutoff: counts.1 as f64 / 100.0 };
        {
            let mut core = self.core.lock().unwrap();
            match core.status.state {
                SessionState::Ready => {
                    core.status.run_id += 1;
                    core.status.state = SessionState::Starting;
                    core.status.target = Some(target);
                    core.status.error = None;
                    core.status.notice = None;
                    core.target_counts = Some(counts);
                    core.last_write = None;
                    core.disconnect_after = false;
                    core.start_attempts = 0;
                    emit_status(&core, &self.events);
                }
                SessionState::Running => {
                    core.status.target = Some(target);
                    core.status.error = None;
                    core.status.notice = None;
                    core.target_counts = Some(counts);
                    core.last_write = None; // send UPDATE on the next tick
                    emit_status(&core, &self.events);
                }
                state => return Err(format!("Cannot start the load while {state}.")),
            }
        }
        Ok(self.snapshot())
    }

    /// Switch the load off (confirmed by a reading) and stay connected.
    pub fn stop_load(&self) -> Result<SessionStatus, String> {
        {
            let mut core = self.core.lock().unwrap();
            if !matches!(core.status.state, SessionState::Starting | SessionState::Running) {
                return Err("The load is not running.".into());
            }
            core.status.state = SessionState::Stopping;
            core.status.error = None;
            core.status.notice = None;
            core.disconnect_after = false;
            core.stop_deadline = Some(Instant::now() + self.stop_timeout);
            core.last_write = None;
            emit_status(&core, &self.events);
        }
        Ok(self.snapshot())
    }

    /// Safely end the session. If the load may be on, it is switched off first.
    pub fn disconnect(&self) -> SessionStatus {
        {
            let mut core = self.core.lock().unwrap();
            let timeout = self.stop_timeout;
            match core.status.state {
                SessionState::Disconnected => {}
                SessionState::Error => set_disconnected_locked(&mut core, &self.events),
                SessionState::Connecting | SessionState::Ready => {
                    core.status.state = SessionState::Disconnecting;
                    core.status.error = None;
                    core.status.notice = None;
                    emit_status(&core, &self.events);
                }
                SessionState::Starting | SessionState::Running => {
                    core.status.state = SessionState::Stopping;
                    core.status.error = None;
                    core.status.notice = None;
                    core.disconnect_after = true;
                    core.stop_deadline = Some(Instant::now() + timeout);
                    core.last_write = None;
                    emit_status(&core, &self.events);
                }
                SessionState::Stopping => core.disconnect_after = true,
                SessionState::Disconnecting => {}
            }
        }
        self.snapshot()
    }

    /// Ask the worker to switch the load off (if needed), disconnect and exit. Non-blocking.
    pub fn begin_shutdown(&self) {
        let mut core = self.core.lock().unwrap();
        core.wants_shutdown = true;
        drop(core);
        let _ = self.commands.send(WorkerCmd::Shutdown);
    }

    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().map_or(true, |handle| handle.is_finished())
    }

    /// Blocking shutdown used by tests and as a safety net on app drop.
    pub fn shutdown(&mut self) -> bool {
        self.begin_shutdown();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        true
    }
}

impl Drop for LoadSession {
    fn drop(&mut self) {
        self.begin_shutdown();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

// --------------------------------------------------------------------------- event helpers
fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn emit_status(core: &Core, events: &Sender<Event>) {
    let _ = events.send(Event::Status(core.status.clone()));
}

fn set_disconnected_locked(core: &mut Core, events: &Sender<Event>) {
    core.status.state = SessionState::Disconnected;
    core.status.port = None;
    core.status.mode = None;
    core.status.error = None;
    core.status.notice = None;
    core.status.target = None;
    core.status.run_id += 1;
    core.target_counts = None;
    core.disconnect_after = false;
    emit_status(core, events);
}

fn set_error(core: &Arc<Mutex<Core>>, events: &Sender<Event>, message: impl Into<String>) {
    let mut core = core.lock().unwrap();
    core.status.state = SessionState::Error;
    core.status.error = Some(message.into());
    core.status.notice = None;
    core.status.target = None;
    core.target_counts = None;
    emit_status(&core, events);
}

fn auto_off_locked(core: &mut Core, events: &Sender<Event>) {
    if matches!(core.status.state, SessionState::Starting | SessionState::Running) {
        core.status.state = SessionState::Ready;
        core.status.target = None;
        core.status.notice = Some(AUTO_OFF_NOTICE.into());
        core.status.error = None;
        core.target_counts = None;
        emit_status(core, events);
    }
}

fn stop_ready_locked(core: &mut Core, events: &Sender<Event>) {
    if core.status.state == SessionState::Stopping {
        core.status.state = SessionState::Ready;
        core.status.target = None;
        core.status.notice = Some(STOPPED_NOTICE.into());
        core.status.error = None;
        core.target_counts = None;
        core.disconnect_after = false;
        emit_status(core, events);
    }
}

fn on_shutdown_locked(core: &mut Core, events: &Sender<Event>, stop_timeout: Duration) {
    match core.status.state {
        SessionState::Connecting | SessionState::Ready => {
            core.status.state = SessionState::Disconnecting;
            core.status.notice = None;
            emit_status(core, events);
        }
        SessionState::Starting | SessionState::Running => {
            core.status.state = SessionState::Stopping;
            core.status.notice = None;
            core.disconnect_after = true;
            core.stop_deadline = Some(Instant::now() + stop_timeout);
            core.last_write = None;
            emit_status(core, events);
        }
        SessionState::Stopping => core.disconnect_after = true,
        _ => {}
    }
}

fn since(write: Option<Instant>, now: Instant) -> f64 {
    match write {
        Some(t) => now.saturating_duration_since(t).as_secs_f64(),
        None => f64::INFINITY,
    }
}

// --------------------------------------------------------------------------- worker
/// The protocol has no absolute "off", only TOGGLE, which could switch an idle load on. When the
/// load's state is unknown, send the lowest current and highest cutoff instead: that makes the
/// load trip its own cutoff, and is harmless to repeat or to send while it is already off.
/// Sent twice because the link is known to drop bytes. Best effort: the port may be gone.
fn send_failsafe(transport: &mut dyn Transport) {
    for _ in 0..2 {
        let _ = transport.send(&command(UPDATE, 0.001, 21.0));
    }
}

fn device_error(e: DeviceError) -> String {
    format!("Device error: {e}. The load may still be on: disconnect the source under test.")
}

fn worker_main(core: Arc<Mutex<Core>>, events: Sender<Event>, commands: Receiver<WorkerCmd>, cfg: SessionConfig) {
    loop {
        let Ok(cmd) = commands.recv() else { return };
        let WorkerCmd::Connect { port, mode } = cmd else { return };
        {
            let core = core.lock().unwrap();
            if core.wants_shutdown {
                return;
            }
        }
        let transport_result: Result<Box<dyn Transport>, DeviceError> = match mode {
            Mode::Simulated => Ok(Box::new(SimulatedTransport::with_model(
                cfg.sim_tick,
                cfg.sim_capacity_mah,
            ))),
            Mode::Hardware => SerialTransport::open(&port).map(|t| Box::new(t) as Box<dyn Transport>),
        };
        let mut transport = match transport_result {
            Ok(t) => t,
            Err(e) => {
                set_error(&core, &events, e.to_string());
                continue;
            }
        };
        run_connection(&core, &events, &cfg, transport.as_mut());
        transport.close();
        let wants_shutdown = {
            let mut core = core.lock().unwrap();
            if core.status.state == SessionState::Disconnecting {
                set_disconnected_locked(&mut core, &events);
            }
            core.wants_shutdown
        };
        if wants_shutdown {
            return;
        }
    }
}

fn run_connection(core: &Arc<Mutex<Core>>, events: &Sender<Event>, cfg: &SessionConfig, transport: &mut dyn Transport) {
    if let Err(e) = transport.send(&command(CONNECT, 0.0, 0.0)) {
        set_error(core, events, e.to_string());
        return;
    }
    connected_loop(core, events, cfg, transport);
    if core.lock().unwrap().status.state == SessionState::Error {
        send_failsafe(transport);
        let _ = transport.send(&command(DISCONNECT, 0.0, 0.0));
    }
}

fn connected_loop(core: &Arc<Mutex<Core>>, events: &Sender<Event>, cfg: &SessionConfig, transport: &mut dyn Transport) {
    let mut last = Instant::now();
    let mut t0 = last;
    let mut elapsed = 0.0f64;
    let mut mah = 0.0f64;
    let mut wh = 0.0f64;
    let mut misses = 0u32;
    let mut last_probe: Option<Instant> = None;
    let mut seen_on = false;
    let mut last_on: Option<bool> = None; // None until the first valid frame
    let mut last_start: Option<Instant> = None;
    let mut last_toggle: Option<Instant> = None;
    let mut last_limits: Option<(i64, i64)> = None;
    let mut local_rid = core.lock().unwrap().status.run_id;

    loop {
        let now = Instant::now();
        let (state, target, last_write, deadline, attempts) = {
            let mut c = core.lock().unwrap();
            if c.wants_shutdown {
                on_shutdown_locked(&mut c, events, cfg.stop_timeout);
            }
            (
                c.status.state,
                c.target_counts,
                c.last_write,
                c.stop_deadline,
                c.start_attempts,
            )
        };

        if state == SessionState::Error {
            return;
        }
        if state == SessionState::Disconnecting {
            if last_on != Some(false) {
                send_failsafe(transport);
            }
            if let Err(e) = transport.send(&command(DISCONNECT, 0.0, 0.0)) {
                set_error(core, events, format!("Could not send DISCONNECT: {e}"));
                return;
            }
            let mut c = core.lock().unwrap();
            set_disconnected_locked(&mut c, events);
            return;
        }

        let io_result: Result<Option<Vec<u8>>, String> = (|| {
            if state == SessionState::Stopping && deadline.is_some_and(|d| now > d) {
                return Err(STOP_FAILED_MESSAGE.to_string());
            }
            if state == SessionState::Starting && since(last_write, now) > cfg.resend_after.as_secs_f64() {
                if attempts >= cfg.max_start_attempts {
                    return Err(WONT_START_MESSAGE.to_string());
                }
                let Some((a, v)) = target else { return Err(WONT_START_MESSAGE.to_string()) };
                transport
                    .send(&command(START, a as f64 / 1000.0, v as f64 / 100.0))
                    .map_err(device_error)?;
                last_start = Some(Instant::now());
                last_toggle = None;
                let mut c = core.lock().unwrap();
                c.last_write = last_start;
                c.start_attempts += 1;
            } else if state == SessionState::Running
                && last_on == Some(true)
                && last_limits.is_some_and(|l| Some(l) != target)
                && since(last_write, now) > cfg.resend_after.as_secs_f64()
            {
                if let Some((a, v)) = target {
                    transport
                        .send(&command(UPDATE, a as f64 / 1000.0, v as f64 / 100.0))
                        .map_err(device_error)?;
                    let mut c = core.lock().unwrap();
                    c.last_write = Some(Instant::now());
                }
            } else if state == SessionState::Stopping
                && last_on == Some(true)
                && since(last_toggle, last) > cfg.resend_after.as_secs_f64()
            {
                // Only toggle on evidence: the newest valid frame (received at `last`) says the
                // load is on, and it is too recent to predate the previous toggle.
                transport
                    .send(&command(TOGGLE, 0.0, 0.0))
                    .map_err(device_error)?;
                last_toggle = Some(Instant::now());
            }
            transport.read_frame().map(Some).map_err(device_error)
        })();
        let chunk = match io_result {
            Ok(Some(chunk)) => chunk,
            Ok(None) => continue,
            Err(message) => {
                set_error(core, events, message);
                return;
            }
        };

        if !chunk.ends_with(&[0xF8]) {
            misses += 1;
            if misses > 3 {
                set_error(core, events, NO_DATA_MESSAGE);
                return;
            }
            if since(last_probe, Instant::now()) > cfg.resend_after.as_secs_f64() {
                if let Err(e) = transport.send(&command(CONNECT, 0.0, 0.0)) {
                    set_error(core, events, device_error(e));
                    return;
                }
                last_probe = Some(Instant::now());
            }
            continue;
        }
        misses = 0;
        let Some(start) = chunk.iter().rposition(|&b| b == 0xFA) else { continue };
        let Some(frame) = parse(&chunk[start..]) else { continue };

        let now = Instant::now();
        let dt = now.saturating_duration_since(last).as_secs_f64().max(0.0);
        last = now;
        let watts = frame.volts * frame.amps;

        let mut c = core.lock().unwrap();
        if frame.on && matches!(c.status.state, SessionState::Connecting | SessionState::Ready) {
            // On without us starting it: adopt it as a run so Stop and Disconnect switch it off.
            c.status.run_id += 1;
            c.status.state = SessionState::Running;
            c.status.target = None;
            c.status.error = None;
            c.status.notice = Some(ALREADY_ON_NOTICE.into());
            c.target_counts = None;
            last_toggle = None;
            emit_status(&c, events);
        }
        let rid = c.status.run_id;
        if rid != local_rid {
            local_rid = rid;
            mah = 0.0;
            wh = 0.0;
            elapsed = 0.0;
            t0 = now;
            seen_on = false;
        }
        let state = c.status.state;
        let active = state.is_active();
        // Only frames taken with the load actually on belong to the plotted run.
        let mut recorded = active && frame.on;

        if state == SessionState::Starting && !seen_on {
            if frame.on {
                // First on-frame: start the run clock and totals here.
                t0 = now;
                mah = 0.0;
                wh = 0.0;
                elapsed = 0.0;
                seen_on = true;
                recorded = true;
                if c.status.state == SessionState::Starting {
                    c.status.state = SessionState::Running;
                    emit_status(&c, events);
                }
            } else {
                // START hasn't taken effect yet: waiting frames are not part of the run.
                elapsed = 0.0;
                recorded = false;
            }
        } else if active {
            mah += frame.amps * dt / 3.6;
            wh += watts * dt / 3600.0;
            elapsed = now.saturating_duration_since(t0).as_secs_f64().max(0.0);
            if state == SessionState::Starting && frame.on {
                seen_on = true;
            }
        }
        last_on = Some(frame.on);
        last_limits = frame.limits;

        match state {
            SessionState::Connecting => {
                if c.status.state == SessionState::Connecting {
                    c.status.state = SessionState::Ready;
                    emit_status(&c, events);
                }
            }
            SessionState::Starting => {
                if !frame.on && seen_on {
                    seen_on = false;
                    auto_off_locked(&mut c, events);
                }
            }
            SessionState::Running => {
                if !frame.on {
                    auto_off_locked(&mut c, events);
                }
            }
            SessionState::Stopping => {
                // An off frame just after START or TOGGLE may predate that command.
                let settled = since(last_start.max(last_toggle), now) > cfg.resend_after.as_secs_f64() / 2.0;
                if !frame.on && settled {
                    if c.disconnect_after || c.wants_shutdown {
                        if c.status.state == SessionState::Stopping {
                            c.status.state = SessionState::Disconnecting;
                            emit_status(&c, events);
                        }
                    } else {
                        stop_ready_locked(&mut c, events);
                    }
                }
            }
            _ => {}
        }

        let reading = Reading {
            run_id: local_rid,
            t: elapsed,
            ts: unix_now(),
            volts: frame.volts,
            amps: frame.amps,
            watts,
            dp: frame.dp,
            dm: frame.dm,
            mah,
            wh,
            on: frame.on,
            recorded,
        };
        let _ = events.send(Event::Reading(reading));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{decode_command, encode_measurement};

    /// A load that misbehaves on request. Clones share state, so tests can inspect it live.
    #[derive(Default)]
    struct Device {
        on: bool,
        amps: f64,
        cutoff: f64,
        silent: bool,
        ignore_toggles: u32,
        corrupt_after_toggle: u32,
        corrupt: u32,
        stale_off_after_start: u32,
        stale_off: u32,
        toggles: u32,
        disconnected_while_on: bool,
    }

    #[derive(Clone, Default)]
    struct FakeLoad(Arc<Mutex<Device>>);

    impl Transport for FakeLoad {
        fn send(&mut self, frame: &[u8]) -> Result<(), DeviceError> {
            let cmd = decode_command(frame).expect("valid command");
            let mut d = self.0.lock().unwrap();
            match cmd.kind {
                START => {
                    d.on = true;
                    d.stale_off = d.stale_off_after_start;
                }
                TOGGLE => {
                    d.toggles += 1;
                    d.corrupt = d.corrupt_after_toggle;
                    if d.ignore_toggles > 0 {
                        d.ignore_toggles -= 1;
                    } else {
                        d.on = !d.on;
                    }
                }
                DISCONNECT => d.disconnected_while_on |= d.on,
                _ => {}
            }
            if matches!(cmd.kind, START | UPDATE) {
                (d.amps, d.cutoff) = (cmd.amps, cmd.cutoff);
            }
            if d.cutoff > 5.0 {
                d.on = false; // the fake source is a 5 V supply
            }
            Ok(())
        }

        fn read_frame(&mut self) -> Result<Vec<u8>, DeviceError> {
            thread::sleep(Duration::from_millis(10));
            let mut d = self.0.lock().unwrap();
            if d.silent {
                return Ok(Vec::new());
            }
            let mut on = d.on;
            if d.stale_off > 0 {
                d.stale_off -= 1;
                on = false;
            }
            let limits = ((d.amps * 1000.0).round() as u32, (d.cutoff * 100.0).round() as u32);
            let kind = if on { 0x0A } else { 0x00 };
            let mut f = encode_measurement(kind, if on { d.amps } else { 0.0 }, 5.0, 2.0, 2.0, limits).to_vec();
            if d.corrupt > 0 {
                d.corrupt -= 1;
                f[17] ^= 1;
            }
            Ok(f)
        }

        fn close(&mut self) {}
    }

    struct Rig {
        load: FakeLoad,
        session: LoadSession,
        _events: Receiver<Event>,
    }

    /// Drives the real state machine over a fake load instead of a serial port.
    fn rig(device: Device) -> Rig {
        let cfg = SessionConfig {
            resend_after: Duration::from_millis(60),
            stop_timeout: Duration::from_millis(1500),
            ..SessionConfig::default()
        };
        let load = FakeLoad(Arc::new(Mutex::new(device)));
        let (events, rx) = mpsc::channel();
        let (commands, _) = mpsc::channel();
        let mut core = Core::new();
        core.status.state = SessionState::Connecting;
        let core = Arc::new(Mutex::new(core));
        let worker = {
            let (core, events, mut load) = (Arc::clone(&core), events.clone(), load.clone());
            thread::spawn(move || run_connection(&core, &events, &cfg, &mut load))
        };
        let stop_timeout = Duration::from_millis(1500);
        Rig { load, session: LoadSession { core, commands, events, worker: Some(worker), stop_timeout }, _events: rx }
    }

    impl Rig {
        fn wait(&self, state: SessionState) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.session.snapshot().state != state {
                assert!(Instant::now() < deadline, "wanted {state}, got {:?}", self.session.snapshot());
                thread::sleep(Duration::from_millis(1));
            }
        }
        fn is_on(&self) -> bool {
            self.load.0.lock().unwrap().on
        }
        fn run(&self) {
            self.wait(SessionState::Ready);
            self.session.start_load(1.0, 3.0).unwrap();
            self.wait(SessionState::Running);
        }
    }

    #[test]
    fn corrupt_frames_after_stop_do_not_toggle_the_load_back_on() {
        // Corruption outlasts resend_after, so a timer-based resend would toggle it on again.
        let r = rig(Device { corrupt_after_toggle: 15, ..Device::default() });
        r.run();
        r.session.stop_load().unwrap();
        r.wait(SessionState::Ready);
        assert!(!r.is_on());
        assert_eq!(r.load.0.lock().unwrap().toggles, 1);
    }

    #[test]
    fn lost_toggle_is_resent() {
        let r = rig(Device { ignore_toggles: 1, ..Device::default() });
        r.run();
        r.session.stop_load().unwrap();
        r.wait(SessionState::Ready);
        assert!(!r.is_on());
        assert_eq!(r.load.0.lock().unwrap().toggles, 2);
    }

    #[test]
    fn stop_while_starting_ignores_stale_off_frames() {
        let r = rig(Device { stale_off_after_start: 2, ..Device::default() });
        r.wait(SessionState::Ready);
        r.session.start_load(1.0, 3.0).unwrap();
        while !r.is_on() {
            thread::sleep(Duration::from_millis(1));
        }
        r.session.stop_load().unwrap();
        r.wait(SessionState::Ready);
        assert!(!r.is_on());
    }

    #[test]
    fn load_already_on_can_be_stopped() {
        let r = rig(Device { on: true, amps: 1.0, cutoff: 3.0, ..Device::default() });
        r.wait(SessionState::Running);
        assert_eq!(r.session.snapshot().notice.as_deref(), Some(ALREADY_ON_NOTICE));
        r.session.stop_load().unwrap();
        r.wait(SessionState::Ready);
        assert!(!r.is_on());
    }

    #[test]
    fn disconnect_switches_off_a_load_that_was_already_on() {
        // Straight away, possibly before the first frame has revealed that it is on.
        let r = rig(Device { on: true, amps: 1.0, cutoff: 3.0, ..Device::default() });
        r.session.disconnect();
        r.wait(SessionState::Disconnected);
        assert!(!r.load.0.lock().unwrap().disconnected_while_on);
    }

    #[test]
    fn losing_data_while_running_switches_the_load_off() {
        let mut r = rig(Device::default());
        r.run();
        r.load.0.lock().unwrap().silent = true;
        r.wait(SessionState::Error);
        r.session.worker.take().unwrap().join().unwrap();
        assert!(!r.load.0.lock().unwrap().disconnected_while_on);
        assert_eq!(r.load.0.lock().unwrap().toggles, 0);
        assert!(r.session.snapshot().error.unwrap().contains("may still be on"));
    }

    #[test]
    fn failed_stop_falls_back_to_the_failsafe() {
        let mut r = rig(Device { ignore_toggles: u32::MAX, ..Device::default() });
        r.run();
        r.session.stop_load().unwrap();
        r.wait(SessionState::Error);
        r.session.worker.take().unwrap().join().unwrap();
        assert!(!r.load.0.lock().unwrap().disconnected_while_on);
    }
}
