//! ZKETECH EBD-USB+ wire protocol.
//!
//! 9600 8E1. Frames are `FA <type> <data...> <xor> F8`; two-byte values are
//! little-endian base 240 (`hi * 240 + lo`).
//! Protocol reference: https://sigrok.org/wiki/ZKETECH_EBD-USB

pub const CAL_V: f64 = 1.0; // scale if your unit disagrees with a good multimeter
pub const CAL_I: f64 = 1.0;

pub const START: u8 = 0x01;
pub const TOGGLE: u8 = 0x02;
pub const CONNECT: u8 = 0x05;
pub const DISCONNECT: u8 = 0x06;
pub const UPDATE: u8 = 0x07;

const TYPE_OFF_SETPOINTS: u8 = 0x00;
const TYPE_ON_SETPOINTS: u8 = 0x0A;
const TYPE_OFF_INFO: u8 = 0x64;
const TYPE_ON_INFO: u8 = 0x6E;
const RESERVED_BYTE: u8 = 0x1A;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecodedCommand {
    pub kind: u8,
    pub amps: f64,
    pub cutoff: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub on: bool,
    pub amps: f64,
    pub volts: f64,
    pub dp: f64,
    pub dm: f64,
    /// Device echo of (mA, 10 mV counts) on types 00/0A; None on version frames.
    pub limits: Option<(i64, i64)>,
}

fn xor(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |acc, b| acc ^ b)
}

/// Build a 10-byte command frame. Current rounds to 1 mA, cutoff to 10 mV.
pub fn command(kind: u8, amps: f64, cutoff: f64) -> [u8; 10] {
    let a = (amps * 1000.0).round() as u32;
    let v = (cutoff * 100.0).round() as u32;
    let body = [
        kind,
        (a / 240) as u8,
        (a % 240) as u8,
        (v / 240) as u8,
        (v % 240) as u8,
        0,
        0,
    ];
    let checksum = xor(&body);
    [
        0xFA, body[0], body[1], body[2], body[3], body[4], body[5], body[6], checksum, 0xF8,
    ]
}

/// Decode a host command frame. Returns None for anything malformed.
pub fn decode_command(frame: &[u8]) -> Option<DecodedCommand> {
    if frame.len() != 10 || frame[0] != 0xFA || frame[9] != 0xF8 || xor(&frame[1..9]) != 0 {
        return None;
    }
    let kind = frame[1];
    if !matches!(kind, START | TOGGLE | CONNECT | DISCONNECT | UPDATE) {
        return None;
    }
    let amps = (frame[2] as f64 * 240.0 + frame[3] as f64) / 1000.0;
    let cutoff = (frame[4] as f64 * 240.0 + frame[5] as f64) / 100.0;
    Some(DecodedCommand { kind, amps, cutoff })
}

/// Decode a 19-byte measurement frame; None for anything else or a corrupt one.
pub fn parse(frame: &[u8]) -> Option<Frame> {
    if frame.len() != 19 || frame[0] != 0xFA || frame[18] != 0xF8 || xor(&frame[1..18]) != 0 {
        return None;
    }
    let kind = frame[1];
    if !matches!(
        kind,
        TYPE_OFF_SETPOINTS | TYPE_ON_SETPOINTS | TYPE_OFF_INFO | TYPE_ON_INFO
    ) {
        return None;
    }
    let mut n = [0i64; 7];
    for (i, slot) in n.iter_mut().enumerate() {
        let idx = 2 + i * 2;
        *slot = frame[idx] as i64 * 240 + frame[idx + 1] as i64;
    }
    let limits = if matches!(kind, TYPE_OFF_SETPOINTS | TYPE_ON_SETPOINTS) {
        Some((n[4], n[5]))
    } else {
        None
    };
    Some(Frame {
        on: matches!(kind, TYPE_ON_SETPOINTS | TYPE_ON_INFO),
        amps: n[0] as f64 / 10000.0 * CAL_I,
        volts: n[1] as f64 / 1000.0 * CAL_V,
        dp: n[2] as f64 / 1000.0,
        dm: n[3] as f64 / 1000.0,
        limits,
    })
}

/// Encode a measurement frame. Used by tests and by the built-in simulator.
pub fn encode_measurement(
    kind: u8,
    amps: f64,
    volts: f64,
    dp: f64,
    dm: f64,
    limits: (u32, u32),
) -> [u8; 19] {
    let values = [
        (amps * 10000.0).round() as u32,
        (volts * 1000.0).round() as u32,
        (dp * 1000.0).round() as u32,
        (dm * 1000.0).round() as u32,
        limits.0,
        limits.1,
        0,
    ];
    let mut body = [0u8; 16];
    body[0] = kind;
    for (i, value) in values.iter().enumerate() {
        body[1 + i * 2] = (value / 240) as u8;
        body[2 + i * 2] = (value % 240) as u8;
    }
    body[15] = RESERVED_BYTE;
    let checksum = xor(&body);
    let mut frame = [0u8; 19];
    frame[0] = 0xFA;
    frame[1..17].copy_from_slice(&body);
    frame[17] = checksum;
    frame[18] = 0xF8;
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> Vec<u8> {
        bytes.to_vec()
    }

    #[test]
    fn command_frames_match_original() {
        assert_eq!(command(CONNECT, 0.0, 0.0).as_slice(), hex(&[0xfa, 0x05, 0, 0, 0, 0, 0, 0, 0x05, 0xf8]));
        assert_eq!(command(START, 0.1, 0.1).as_slice(), hex(&[0xfa, 0x01, 0, 0x64, 0, 0x0a, 0, 0, 0x6f, 0xf8]));
        assert_eq!(command(UPDATE, 0.1, 0.1).as_slice(), hex(&[0xfa, 0x07, 0, 0x64, 0, 0x0a, 0, 0, 0x69, 0xf8]));
    }

    #[test]
    fn parses_real_off_frame() {
        let r = parse(&hex(&[0xfa, 0x00, 0x00, 0x00, 0x14, 0xc5, 0x07, 0xa9, 0x07, 0xad, 0x00, 0x64, 0x00, 0x0a, 0x00, 0x00, 0x1a, 0xa1, 0xf8])).unwrap();
        assert!(!r.on);
        assert_eq!(r.volts, 4.997);
        assert_eq!(r.dp, 1.849);
        assert_eq!(r.dm, 1.853);
        assert_eq!(r.limits, Some((100, 10)));
    }

    #[test]
    fn parses_real_on_version_frame() {
        let r = parse(&hex(&[0xfa, 0x6e, 0x08, 0x52, 0x14, 0x67, 0x07, 0x95, 0x07, 0x9c, 0x01, 0x50, 0x09, 0x6f, 0x10, 0xa0, 0x1a, 0xd3, 0xf8])).unwrap();
        assert!(r.on);
        assert_eq!(r.amps, 0.2002);
        assert_eq!(r.volts, 4.903);
        assert_eq!(r.limits, None);
    }

    #[test]
    fn rejects_bad_frames() {
        assert!(parse(&hex(&[0xfa, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf8])).is_none());
        let mut bad = hex(&[0xfa, 0x00, 0x00, 0x00, 0x14, 0xc5, 0x07, 0xa9, 0x07, 0xad, 0x00, 0x64, 0x00, 0x0a, 0x00, 0x00, 0x1a, 0xa1, 0xf8]);
        bad[17] = 0xa2;
        assert!(parse(&bad).is_none());
        assert!(parse(&[]).is_none());
    }

    #[test]
    fn decode_command_round_trip() {
        let cmd = decode_command(&command(START, 1.0, 3.0)).unwrap();
        assert_eq!(cmd, DecodedCommand { kind: START, amps: 1.0, cutoff: 3.0 });
        let mut bad = command(START, 1.0, 3.0);
        bad[9] = 0;
        assert!(decode_command(&bad).is_none());
    }

    #[test]
    fn encode_measurement_matches_real_frame() {
        let off = encode_measurement(0x00, 0.0, 4.997, 1.849, 1.853, (100, 10));
        assert_eq!(off.as_slice(), hex(&[0xfa, 0x00, 0x00, 0x00, 0x14, 0xc5, 0x07, 0xa9, 0x07, 0xad, 0x00, 0x64, 0x00, 0x0a, 0x00, 0x00, 0x1a, 0xa1, 0xf8]));
        let on = encode_measurement(0x6E, 0.2002, 4.903, 1.833, 1.820, (0x150, 0x96F));
        let parsed = parse(&on).unwrap();
        assert!(parsed.on);
        assert_eq!(parsed.amps, 0.2002);
        assert_eq!(parsed.volts, 4.903);
    }
}
