//! State-machine tests against the built-in simulator (no hardware required).

use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use ebd_usb_studio::session::{
    Event, LoadSession, Reading, SessionConfig, SessionState, SessionStatus, AUTO_OFF_NOTICE,
    STOPPED_NOTICE,
};

fn fast_config() -> SessionConfig {
    SessionConfig {
        sim_tick: Duration::from_millis(10),
        resend_after: Duration::from_millis(30),
        stop_timeout: Duration::from_millis(1000),
        ..SessionConfig::default()
    }
}

fn wait_for<T>(rx: &Receiver<Event>, timeout: Duration, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    let mut recent: Vec<String> = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(event) => {
                recent.push(format!("{event:?}"));
                if recent.len() > 4 {
                    recent.remove(0);
                }
                if let Some(value) = pick(&event) {
                    return value;
                }
            }
            Err(_) => panic!("timed out waiting for event; recent={recent:?}"),
        }
    }
}

fn status_matching(rx: &Receiver<Event>, state: SessionState) -> SessionStatus {
    wait_for(rx, Duration::from_secs(4), |e| match e {
        Event::Status(s) if s.state == state => Some(s.clone()),
        _ => None,
    })
}

fn reading_matching(rx: &Receiver<Event>, mut pred: impl FnMut(&Reading) -> bool) -> Reading {
    wait_for(rx, Duration::from_secs(4), |e| match e {
        Event::Reading(r) if pred(r) => Some(r.clone()),
        _ => None,
    })
}

#[test]
fn start_stop_and_run_scoping() {
    let (mut session, rx) = LoadSession::new(fast_config());
    session.connect(Some("demo")).unwrap();
    let ready = status_matching(&rx, SessionState::Ready);
    assert_eq!(ready.mode, Some(ebd_usb_studio::session::Mode::Simulated));
    assert_eq!(session.snapshot().state, SessionState::Ready);

    session.start_load(1.0, 3.0).unwrap();
    let run = status_matching(&rx, SessionState::Running);
    let run_id = run.run_id;
    let r = reading_matching(&rx, |r| {
        r.run_id == run_id && r.recorded && r.on && r.t > 0.08
    });
    assert!(r.amps > 0.9 && r.amps < 1.1, "amps={}", r.amps);
    assert!(r.volts > 3.8 && r.volts < 4.15, "volts={}", r.volts);
    assert!((r.watts - r.volts * r.amps).abs() < 1e-9);
    assert!(r.mah > 0.0 && r.wh > 0.0);

    session.stop_load().unwrap();
    let stopped = status_matching(&rx, SessionState::Ready);
    assert_eq!(stopped.notice.as_deref(), Some(STOPPED_NOTICE));
    assert!(stopped.target.is_none());

    let final_off = reading_matching(&rx, |r| r.run_id == run_id && !r.on);
    assert!(!final_off.recorded, "off frame that confirms stop must not be charted");
    assert!(final_off.mah > 0.0);
    let idle = reading_matching(&rx, |r| r.run_id == run_id && !r.recorded);
    assert!((idle.t - final_off.t).abs() < 0.05);
    assert!((idle.mah - final_off.mah).abs() < 1e-6);
    assert!((idle.wh - final_off.wh).abs() < 1e-6);

    assert!(session.shutdown());
    assert_eq!(session.snapshot().state, SessionState::Disconnected);
}

#[test]
fn update_setpoints_while_running() {
    let (mut session, rx) = LoadSession::new(fast_config());
    session.connect(Some("demo")).unwrap();
    status_matching(&rx, SessionState::Ready);
    session.start_load(1.0, 3.0).unwrap();
    status_matching(&rx, SessionState::Running);
    reading_matching(&rx, |r| r.recorded && r.on && (r.amps - 1.0).abs() < 0.02);

    let status = session.start_load(0.5, 2.5).unwrap();
    assert_eq!(status.state, SessionState::Running);
    let target = status.target.unwrap();
    assert_eq!((target.current, target.cutoff), (0.5, 2.5));

    let updated = reading_matching(&rx, |r| r.on && (r.amps - 0.5).abs() < 0.02);
    assert_eq!(updated.run_id, status.run_id);
    assert_eq!(session.snapshot().state, SessionState::Running);

    assert!(session.shutdown());
    assert_eq!(session.snapshot().state, SessionState::Disconnected);
}

#[test]
fn auto_cutoff_then_fresh_cell_restart() {
    let cfg = SessionConfig { sim_capacity_mah: 0.05, ..fast_config() };
    let (session, rx) = LoadSession::new(cfg);
    session.connect(Some("demo")).unwrap();
    status_matching(&rx, SessionState::Ready);
    session.start_load(1.0, 3.0).unwrap();
    let run = wait_for(&rx, Duration::from_secs(5), |e| match e {
        Event::Status(s) if s.state == SessionState::Running => Some(s.clone()),
        _ => None,
    });
    let rid = run.run_id;
    let off = wait_for(&rx, Duration::from_secs(8), |e| match e {
        Event::Status(s) if s.state == SessionState::Ready && s.notice.as_deref() == Some(AUTO_OFF_NOTICE) => {
            Some(s.clone())
        }
        _ => None,
    });
    assert!(off.target.is_none());
    let final_off = reading_matching(&rx, |r| r.run_id == rid && !r.recorded && !r.on);
    assert!(final_off.volts > 3.0);
    assert!(final_off.mah > 0.0);
    let idle = reading_matching(&rx, |r| r.run_id == rid && !r.recorded);
    assert!((idle.t - final_off.t).abs() < 0.05);
    assert!((idle.mah - final_off.mah).abs() < 1e-6);

    // Pressing Start again after auto-cutoff uses a freshly charged simulated cell.
    session.start_load(1.0, 3.0).unwrap();
    let again = wait_for(&rx, Duration::from_secs(5), |e| match e {
        Event::Status(s) if s.state == SessionState::Running => Some(s.clone()),
        _ => None,
    });
    assert_ne!(again.run_id, rid);
    let second = reading_matching(&rx, |r| {
        r.run_id == again.run_id && r.recorded && r.on && r.amps > 0.9
    });
    assert!(second.volts > 3.5, "fresh loaded cell should be comfortably above cutoff: {}", second.volts);
    drop(off);
}

#[test]
fn invalid_actions_are_rejected() {
    let (mut session, rx) = LoadSession::new(fast_config());
    assert!(session.start_load(1.0, 3.0).is_err());
    assert!(session.stop_load().is_err());
    session.connect(Some("demo")).unwrap();
    status_matching(&rx, SessionState::Ready);
    assert!(session.connect(Some("demo")).is_err());
    assert!(session.stop_load().is_err());
    assert!(session.start_load(5.0, 3.0).is_err());
    assert!(session.start_load(1.0, 22.0).is_err());
    assert!(session.start_load(f64::NAN, 3.0).is_err());
    assert_eq!(session.snapshot().state, SessionState::Ready);
    assert!(session.shutdown());
}

#[test]
fn disconnect_while_running_switches_off_first() {
    let (mut session, rx) = LoadSession::new(fast_config());
    session.connect(Some("demo")).unwrap();
    status_matching(&rx, SessionState::Ready);
    session.start_load(1.0, 3.0).unwrap();
    status_matching(&rx, SessionState::Running);
    let status = session.disconnect();
    assert_eq!(status.state, SessionState::Stopping);

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if session.snapshot().state == SessionState::Disconnected {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(session.snapshot().state, SessionState::Disconnected);
    // The final status event should also report the disconnected state.
    let disconnected = wait_for(&rx, Duration::from_secs(1), |e| match e {
        Event::Status(s) if s.state == SessionState::Disconnected => Some(s.state),
        _ => None,
    });
    assert_eq!(disconnected, SessionState::Disconnected);
    assert!(session.shutdown());
}

#[test]
fn shutdown_while_running_turns_load_off_and_disconnects() {
    let (mut session, rx) = LoadSession::new(fast_config());
    session.connect(Some("demo")).unwrap();
    status_matching(&rx, SessionState::Ready);
    session.start_load(1.0, 3.0).unwrap();
    status_matching(&rx, SessionState::Running);
    assert!(session.shutdown());
    assert_eq!(session.snapshot().state, SessionState::Disconnected);
}

#[test]
fn scan_ports_does_not_panic() {
    let ports = ebd_usb_studio::transport::usb_ports();
    for port in ports {
        assert!(!port.device.is_empty());
    }
}
