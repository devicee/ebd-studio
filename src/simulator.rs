//! Built-in EBD-USB+ simulator used for demos and tests.
//!
//! Speaks the real wire protocol both ways. The electrical model is a tiny
//! Li-ion cell (default 30 mAh, 0.12 ohm internal resistance) so a discharge is
//! visible in a minute or two. Each new START while off puts a freshly charged
//! cell on the bench, so repeated demo runs work in one session.

use std::time::{Duration, Instant};

use crate::protocol::{
    decode_command, encode_measurement, CONNECT, DISCONNECT, START, TOGGLE, UPDATE,
};
use crate::transport::{DeviceError, Transport};

const CAPACITY_MAH: f64 = 30.0;
const INTERNAL_RESISTANCE: f64 = 0.12;

pub struct SimulatedTransport {
    tick: Duration,
    capacity_mah: f64,
    remaining_mah: f64,
    on: bool,
    amps: f64,
    cutoff: f64,
    rng: u32,
    last: Instant,
    closed: bool,
}

impl SimulatedTransport {
    pub fn new() -> Self {
        Self::with_model(Duration::from_millis(100), CAPACITY_MAH)
    }

    pub fn with_model(tick: Duration, capacity_mah: f64) -> Self {
        Self {
            tick,
            capacity_mah,
            remaining_mah: capacity_mah,
            on: false,
            amps: 0.0,
            cutoff: 0.0,
            rng: 0x1234_5678,
            last: Instant::now(),
            closed: false,
        }
    }

    fn noise(&mut self, sigma: f64) -> f64 {
        // Small deterministic LCG; uniform in [-sqrt(3), sqrt(3)] gives std dev ~sigma.
        self.rng = self.rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let unit = ((self.rng >> 8) as f64 / 16_777_216.0) * 2.0 - 1.0;
        unit * 1.732_050_8 * sigma
    }
}

impl Default for SimulatedTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for SimulatedTransport {
    fn send(&mut self, frame: &[u8]) -> Result<(), DeviceError> {
        let Some(cmd) = decode_command(frame) else {
            return Ok(());
        };
        match cmd.kind {
            START => {
                if !self.on {
                    self.remaining_mah = self.capacity_mah;
                    self.last = Instant::now();
                }
                self.amps = cmd.amps;
                self.cutoff = cmd.cutoff;
                self.on = true;
            }
            UPDATE => {
                self.amps = cmd.amps;
                self.cutoff = cmd.cutoff;
            }
            TOGGLE => self.on = !self.on,
            CONNECT => {}
            DISCONNECT => {}
            _ => {}
        }
        Ok(())
    }

    fn read_frame(&mut self) -> Result<Vec<u8>, DeviceError> {
        if self.closed {
            return Err(DeviceError::new("simulator is closed"));
        }
        std::thread::sleep(self.tick);
        if self.closed {
            return Err(DeviceError::new("simulator is closed"));
        }

        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64().max(0.0);
        self.last = now;

        if self.on {
            self.remaining_mah = (self.remaining_mah - self.amps * dt / 3.6).max(0.0);
        }
        let soc = if self.capacity_mah > 0.0 {
            self.remaining_mah / self.capacity_mah
        } else {
            0.0
        };
        let ocv = 3.05 + 1.15 * soc;

        let (amps, volts);
        if self.on {
            let a = (self.amps + self.noise(0.0004)).max(0.0);
            let v = ocv - a * INTERNAL_RESISTANCE + self.noise(0.0012);
            if self.cutoff > 0.0 && v < self.cutoff {
                // Cutoff reached: the load releases and VBUS recovers toward open circuit.
                self.on = false;
                amps = self.noise(0.00003).abs();
                volts = ocv + self.noise(0.0008);
            } else {
                amps = a;
                volts = v;
            }
        } else {
            amps = self.noise(0.00003).abs();
            volts = ocv + self.noise(0.0008);
        }

        let limits = (
            (self.amps * 1000.0).round().max(0.0) as u32,
            (self.cutoff * 100.0).round().max(0.0) as u32,
        );
        let kind = if self.on { 0x0A } else { 0x00 };
        Ok(encode_measurement(kind, amps, volts, 2.0, 2.0, limits).to_vec())
    }

    fn close(&mut self) {
        self.closed = true;
    }
}
