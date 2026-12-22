//! Device transport abstraction and the blocking serial-port implementation.

use std::fmt;
use std::io::{self, Read, Write};
use std::time::Duration;

use serialport::{ClearBuffer, DataBits, FlowControl, Parity, SerialPort, StopBits};

pub const BYTE_DELAY: Duration = Duration::from_millis(10);

#[derive(Debug, Clone)]
pub struct DeviceError(pub String);

impl DeviceError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DeviceError {}

pub trait Transport {
    fn send(&mut self, frame: &[u8]) -> Result<(), DeviceError>;
    /// Returns bytes up to and including 0xF8, or a (possibly empty) chunk on timeout.
    fn read_frame(&mut self) -> Result<Vec<u8>, DeviceError>;
    fn close(&mut self);
}

#[derive(Debug, Clone)]
pub struct PortInfo {
    pub device: String,
    pub description: String,
}

/// Serial ports that look like USB devices.
pub fn usb_ports() -> Vec<PortInfo> {
    let Ok(ports) = serialport::available_ports() else {
        return Vec::new();
    };
    ports
        .into_iter()
        .filter_map(|p| match p.port_type {
            serialport::SerialPortType::UsbPort(info) => {
                let description = info
                    .product
                    .or(info.manufacturer)
                    .unwrap_or_else(|| p.port_name.clone());
                Some(PortInfo { device: p.port_name, description })
            }
            _ => None,
        })
        .collect()
}

/// Return the only USB serial port, or a helpful error.
pub fn find_port() -> Result<String, DeviceError> {
    let ports: Vec<String> = usb_ports().into_iter().map(|p| p.device).collect();
    if ports.len() != 1 {
        return Err(DeviceError::new(format!(
            "Auto-detect needs exactly one USB serial port; found: {}",
            if ports.is_empty() { "none".to_string() } else { ports.join(", ") }
        )));
    }
    Ok(ports.into_iter().next().unwrap())
}

pub struct SerialTransport {
    port: Box<dyn SerialPort>,
    byte_delay: Duration,
}

impl SerialTransport {
    pub fn open(port_name: &str) -> Result<Self, DeviceError> {
        let port = serialport::new(port_name, 9600)
            .data_bits(DataBits::Eight)
            .parity(Parity::Even)
            .stop_bits(StopBits::One)
            .flow_control(FlowControl::None)
            .timeout(Duration::from_secs(3))
            .open()
            .map_err(|e| DeviceError::new(format!("Could not open {port_name}: {e}")))?;
        Ok(Self { port, byte_delay: BYTE_DELAY })
    }
}

impl Transport for SerialTransport {
    fn send(&mut self, frame: &[u8]) -> Result<(), DeviceError> {
        for &byte in frame {
            self.port
                .write_all(&[byte])
                .map_err(|e| DeviceError::new(format!("Serial write failed: {e}")))?;
            if !self.byte_delay.is_zero() {
                std::thread::sleep(self.byte_delay);
            }
        }
        Ok(())
    }

    fn read_frame(&mut self) -> Result<Vec<u8>, DeviceError> {
        let mut chunk = Vec::with_capacity(24);
        let mut byte = [0u8; 1];
        loop {
            match self.port.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    chunk.push(byte[0]);
                    if byte[0] == 0xF8 {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::TimedOut => break,
                Err(e) => return Err(DeviceError::new(format!("Serial read failed: {e}"))),
            }
        }
        Ok(chunk)
    }

    fn close(&mut self) {
        let _ = self.port.clear(ClearBuffer::All);
    }
}
