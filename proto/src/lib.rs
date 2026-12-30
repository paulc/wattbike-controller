//! Wattbike Atom (Next Generation, "ATOM2020") BLE protocol.
//!
//! Pure encode/decode with no allocation and no dependencies, so the same code
//! runs on the host CLI and on an nRF52840. See `SPEC.md` for where each value
//! comes from.
#![cfg_attr(not(test), no_std)]

/// Proprietary Wattbike service.
pub const WB_SERVICE: u128 = 0xB4CC1223_BC02_4CAE_ADB9_1217AD2860D1;
/// Bike -> app notifications.
pub const WB_NOTIFY: u128 = 0xB4CC1224_BC02_4CAE_ADB9_1217AD2860D1;
/// App -> bike commands (write with response).
pub const WB_WRITE: u128 = 0xB4CC1225_BC02_4CAE_ADB9_1217AD2860D1;

/// FTMS Indoor Bike Data characteristic (0x2AD2).
pub const FTMS_INDOOR_BIKE_DATA: u128 = sig_uuid(0x2AD2);

/// Expand a 16-bit Bluetooth SIG UUID to 128 bits.
pub const fn sig_uuid(short: u16) -> u128 {
    0x0000_0000_0000_1000_8000_0080_5F9B_34FB | ((short as u128) << 96)
}

/// Every proprietary BLE packet is this long, zero-padded.
pub const PACKET_LEN: usize = 20;
/// Bytes available for payload after seq, device and command.
pub const MAX_PAYLOAD: usize = PACKET_LEN - 3;
/// Outbound device byte for the Atom Next Generation.
pub const DEVICE_ATOM_2020: u8 = 0x07;
/// Highest gear in the default 22-gear preset.
pub const MAX_GEAR: u8 = 22;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Cmd {
    StartSession = 0x39,
    EndSession = 0x3A,
    GetVersionEx = 0x59,
    GetCrankLength = 0x79,
    StrokePackage0 = 0x9E,
    StrokePackage1 = 0x9F,
    SetGear = 0xB5,
    GetGear = 0xB6,
    SetErgoMode = 0xB9,
    GetErgoMode = 0xBA,
}

impl Cmd {
    pub fn from_u8(b: u8) -> Option<Cmd> {
        use Cmd::*;
        [
            StartSession,
            EndSession,
            GetVersionEx,
            GetCrankLength,
            StrokePackage0,
            StrokePackage1,
            SetGear,
            GetGear,
            SetErgoMode,
            GetErgoMode,
        ]
        .into_iter()
        .find(|c| *c as u8 == b)
    }
}

/// Build a packet. Returns `None` if the payload is longer than [`MAX_PAYLOAD`].
pub fn encode(seq: u8, cmd: Cmd, payload: &[u8]) -> Option<[u8; PACKET_LEN]> {
    if payload.len() > MAX_PAYLOAD {
        return None;
    }
    let mut p = [0u8; PACKET_LEN];
    p[0] = seq;
    p[1] = DEVICE_ATOM_2020;
    p[2] = cmd as u8;
    p[3..3 + payload.len()].copy_from_slice(payload);
    Some(p)
}

/// Turn ergo mode on at `watts`, or off (`on = false`; `watts` is still sent).
pub fn set_ergo(seq: u8, on: bool, watts: u16) -> [u8; PACKET_LEN] {
    let w = watts.to_le_bytes();
    encode(seq, Cmd::SetErgoMode, &[if on { 2 } else { 1 }, w[0], w[1]]).unwrap()
}

/// Select a gear (1-based).
pub fn set_gear(seq: u8, gear: u8) -> [u8; PACKET_LEN] {
    encode(seq, Cmd::SetGear, &[gear]).unwrap()
}

/// Request with no payload (GetGear, GetErgoMode, GetVersionEx, ...).
pub fn get(seq: u8, cmd: Cmd) -> [u8; PACKET_LEN] {
    encode(seq, cmd, &[]).unwrap()
}

/// Start a "Just Ride" session triggered from a mobile app.
pub fn start_session(seq: u8, start_ms: u64) -> [u8; PACKET_LEN] {
    let mut pl = [0u8; 15];
    pl[0] = 3; // TriggerSource::Mobile
    pl[1] = 1; // SessionRideType::JustRide
    pl[2..10].copy_from_slice(&start_ms.to_le_bytes());
    // pl[10] = 0: no workout id; pl[11..15] = 0u32 flag.
    encode(seq, Cmd::StartSession, &pl).unwrap()
}

pub fn end_session(seq: u8) -> [u8; PACKET_LEN] {
    encode(seq, Cmd::EndSession, &[3]).unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Gear(u8),
    Ergo { on: bool, watts: u16 },
    /// Firmware version as the bike reports it (the app's value x100).
    Version { raw: u32 },
    /// First half-stroke of a revolution: forces in the bike's units, times in seconds.
    Stroke0 { force_sum: f32, time: f32, force_left_sum: f32, time_half_turn: f32 },
    Stroke1 { force_max: f32, time_left_peak: f32, time_right_peak: f32, heart_rate: f32 },
    /// A packet we don't decode (yet), or one too short for its command.
    Other { cmd: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Packet {
    pub seq: u8,
    pub device: u8,
    pub event: Event,
}

/// Decode a notification from the bike. Returns `None` if it is shorter than a header.
pub fn decode(pkt: &[u8]) -> Option<Packet> {
    let (&[seq, device, cmd], pl) = pkt.split_first_chunk::<3>()?;
    let f = |i: usize| f32::from_le_bytes(pl[i..i + 4].try_into().unwrap());
    let event = match Cmd::from_u8(cmd) {
        Some(Cmd::GetGear) if !pl.is_empty() => Event::Gear(pl[0]),
        Some(Cmd::GetErgoMode) if pl.len() >= 3 => Event::Ergo {
            on: pl[0] == 2,
            watts: u16::from_le_bytes([pl[1], pl[2]]),
        },
        Some(Cmd::GetVersionEx) if pl.len() >= 6 => Event::Version {
            raw: u32::from_le_bytes(pl[2..6].try_into().unwrap()),
        },
        Some(Cmd::StrokePackage0) if pl.len() >= 16 => Event::Stroke0 {
            force_sum: f(0),
            time: f(4),
            force_left_sum: f(8),
            time_half_turn: f(12),
        },
        Some(Cmd::StrokePackage1) if pl.len() >= 16 => Event::Stroke1 {
            force_max: f(0),
            time_left_peak: f(4),
            time_right_peak: f(8),
            heart_rate: f(12),
        },
        _ => Event::Other { cmd },
    };
    Some(Packet { seq, device, event })
}

/// Power (W) and cadence (rpm) for one revolution, as computed by the Hub app.
/// `crank_m` is the crank length in metres (the app's default is 0.17).
pub fn stroke_power(force_sum: f32, time: f32, crank_m: f32) -> Option<(f32, f32)> {
    if time.is_nan() || time <= 0.0 || !force_sum.is_finite() {
        return None;
    }
    let force = force_sum / (100.0 * time);
    let work = 2.0 * core::f32::consts::PI * force * crank_m;
    Some((work / time, 60.0 / time))
}

/// The FTMS Indoor Bike Data fields we use. A field is `None` when its flag is clear.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BikeData {
    pub speed_kmh: Option<f32>,
    pub cadence_rpm: Option<f32>,
    pub distance_m: Option<u32>,
    pub power_w: Option<i16>,
}

/// Parse FTMS Indoor Bike Data (0x2AD2). Returns `None` if the buffer is shorter
/// than its flags say.
pub fn parse_indoor_bike_data(b: &[u8]) -> Option<BikeData> {
    let mut r = Reader(b);
    let flags = r.u16()?;
    let has = |bit: u16| flags & (1 << bit) != 0;
    let mut d = BikeData::default();
    // Bit 0 is "More Data": instantaneous speed is present when it is clear.
    if !has(0) {
        d.speed_kmh = Some(r.u16()? as f32 / 100.0);
    }
    if has(1) {
        r.skip(2)?; // average speed
    }
    if has(2) {
        d.cadence_rpm = Some(r.u16()? as f32 / 2.0);
    }
    if has(3) {
        r.skip(2)?; // average cadence
    }
    if has(4) {
        d.distance_m = Some(r.u24()?);
    }
    if has(5) {
        r.skip(2)?; // resistance level
    }
    if has(6) {
        d.power_w = Some(r.u16()? as i16);
    }
    Some(d)
}

/// Longest gap between speed samples that is integrated; anything longer
/// (e.g. a dropped connection) counts as this long.
pub const MAX_GAP_MS: u64 = 2000;

/// Distance from integrating speed over time, because the Atom's FTMS data has
/// no distance field. Each sample's speed is held until the next sample.
#[derive(Clone, Copy, Debug, Default)]
pub struct Odometer {
    metres: f32,
    last: Option<(u64, f32)>,
}

impl Odometer {
    pub fn update(&mut self, now_ms: u64, speed_kmh: f32) {
        if let Some((t, v)) = self.last {
            let dt_ms = now_ms.saturating_sub(t).min(MAX_GAP_MS);
            self.metres += v / 3.6 * dt_ms as f32 / 1000.0;
        }
        self.last = Some((now_ms, speed_kmh));
    }

    pub fn metres(&self) -> f32 {
        self.metres
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        if self.0.len() < n {
            return None;
        }
        let (h, t) = self.0.split_at(n);
        self.0 = t;
        Some(h)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        self.take(n).map(|_| ())
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }
    fn u24(&mut self) -> Option<u32> {
        self.take(3).map(|b| u32::from_le_bytes([b[0], b[1], b[2], 0]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn padded(prefix: &str) -> Vec<u8> {
        let mut v = hex(prefix);
        v.resize(PACKET_LEN, 0);
        v
    }

    #[test]
    fn uuids() {
        assert_eq!(FTMS_INDOOR_BIKE_DATA, 0x00002AD2_0000_1000_8000_00805F9B34FB);
    }

    #[test]
    fn encode_set_ergo() {
        assert_eq!(set_ergo(5, true, 200).to_vec(), padded("05 07 B9 02 C8 00"));
        assert_eq!(set_ergo(6, false, 300).to_vec(), padded("06 07 B9 01 2C 01"));
    }

    #[test]
    fn encode_set_gear_and_get() {
        assert_eq!(set_gear(6, 12).to_vec(), padded("06 07 B5 0C"));
        assert_eq!(get(255, Cmd::GetGear).to_vec(), padded("FF 07 B6"));
    }

    #[test]
    fn encode_payload_limit() {
        assert!(encode(0, Cmd::StartSession, &[0; MAX_PAYLOAD]).is_some());
        assert!(encode(0, Cmd::StartSession, &[0; MAX_PAYLOAD + 1]).is_none());
    }

    #[test]
    fn encode_start_session() {
        let p = start_session(1, 0x0102_0304_0506_0708);
        assert_eq!(p.to_vec(), padded("01 07 39 03 01 08 07 06 05 04 03 02 01 00 00 00 00 00"));
    }

    // Response layouts as produced by the app's TestCommunicationManager.
    #[test]
    fn decode_gear() {
        let p = decode(&padded("09 07 B6 06")).unwrap();
        assert_eq!(p, Packet { seq: 9, device: 7, event: Event::Gear(6) });
    }

    #[test]
    fn decode_ergo_any_device_byte() {
        let p = decode(&padded("0D 03 BA 02 C8 00")).unwrap();
        assert_eq!(p.device, 3);
        assert_eq!(p.event, Event::Ergo { on: true, watts: 200 });
        let p = decode(&padded("0D 03 BA 01 C8 00")).unwrap();
        assert_eq!(p.event, Event::Ergo { on: false, watts: 200 });
    }

    #[test]
    fn decode_version() {
        // 10517 * 100 = 1051700 = 0x100C34
        let p = decode(&padded("00 07 59 00 00 34 0C 10 00 00 00 00")).unwrap();
        assert_eq!(p.event, Event::Version { raw: 1_051_700 });
    }

    #[test]
    fn decode_stroke0() {
        let mut v = hex("00 07 9E");
        for x in [1500.0f32, 0.7, 700.0, 0.35] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.push(0);
        let Event::Stroke0 { force_sum, time, .. } = decode(&v).unwrap().event else {
            panic!()
        };
        assert_eq!((force_sum, time), (1500.0, 0.7));
    }

    #[test]
    fn decode_unknown_and_short() {
        assert_eq!(decode(&padded("00 07 EB")).unwrap().event, Event::Other { cmd: 0xEB });
        // Known command but truncated payload: reported, not panicked on.
        assert_eq!(decode(&hex("00 07 BA 02")).unwrap().event, Event::Other { cmd: 0xBA });
        assert_eq!(decode(&hex("00 07 9E 00 00")).unwrap().event, Event::Other { cmd: 0x9E });
        assert_eq!(decode(&hex("00 07")), None);
        assert_eq!(decode(&[]), None);
    }

    #[test]
    fn power_from_stroke() {
        // F = 150 N at t = 0.7 s means force_sum = 150 * 100 * 0.7.
        let (p, cad) = stroke_power(150.0 * 100.0 * 0.7, 0.7, 0.17).unwrap();
        assert!((p - 228.9).abs() < 0.1, "{p}");
        assert!((cad - 85.71).abs() < 0.01, "{cad}");
        assert_eq!(stroke_power(1.0, 0.0, 0.17), None);
        assert_eq!(stroke_power(1.0, f32::NAN, 0.17), None);
    }

    #[test]
    fn ftms_speed_only() {
        // flags 0x0000: speed present (bit 0 clear). 2500 = 25.00 km/h
        let d = parse_indoor_bike_data(&hex("00 00 C4 09")).unwrap();
        assert_eq!(d, BikeData { speed_kmh: Some(25.0), ..Default::default() });
    }

    #[test]
    fn ftms_distance_power_no_speed() {
        // flags: bit0 (no speed) | bit4 | bit6 = 0x0051
        let d = parse_indoor_bike_data(&hex("51 00 10 27 00 FA 00")).unwrap();
        assert_eq!(d.speed_kmh, None);
        assert_eq!(d.distance_m, Some(10_000));
        assert_eq!(d.power_w, Some(250));
    }

    #[test]
    fn ftms_typical_atom() {
        // speed, cadence, distance, resistance, power: flags 0x0074
        let d = parse_indoor_bike_data(&hex("74 00 C4 09 AC 00 39 30 00 05 00 B4 00")).unwrap();
        assert_eq!(d.speed_kmh, Some(25.0));
        assert_eq!(d.cadence_rpm, Some(86.0));
        assert_eq!(d.distance_m, Some(12_345));
        assert_eq!(d.power_w, Some(180));
    }

    #[test]
    fn ftms_all_optional_before_power() {
        // bits 1..6 plus speed: flags 0x007E
        let d = parse_indoor_bike_data(&hex(
            "7E 00  C4 09  B8 0B  AC 00  A0 00  01 00 00  05 00  64 00  00",
        ))
        .unwrap();
        assert_eq!(d.cadence_rpm, Some(86.0));
        assert_eq!(d.distance_m, Some(1));
        assert_eq!(d.power_w, Some(100));
    }

    #[test]
    fn ftms_real_atom_frame() {
        // Captured 2026-12-30: flags 0x0044 (speed, cadence, power; no distance).
        let d = parse_indoor_bike_data(&hex("44 00 AE 0C 85 00 E7 00")).unwrap();
        assert_eq!(
            d,
            BikeData { speed_kmh: Some(32.46), cadence_rpm: Some(66.5), distance_m: None, power_w: Some(231) }
        );
    }

    #[test]
    fn odometer() {
        let mut o = Odometer::default();
        o.update(1000, 36.0); // 10 m/s
        assert_eq!(o.metres(), 0.0);
        o.update(1500, 36.0);
        assert!((o.metres() - 5.0).abs() < 1e-4);
        o.update(2000, 0.0);
        assert!((o.metres() - 10.0).abs() < 1e-4);
        o.update(60_000, 36.0); // stopped: adds nothing
        assert!((o.metres() - 10.0).abs() < 1e-4);
        o.update(70_000, 36.0); // 10 s gap is capped at MAX_GAP_MS
        assert!((o.metres() - 30.0).abs() < 1e-4);
        o.update(69_000, 36.0); // clock going backwards adds nothing
        assert!((o.metres() - 30.0).abs() < 1e-4);
    }

    #[test]
    fn ftms_truncated() {
        assert_eq!(parse_indoor_bike_data(&hex("51 00 10 27 00 FA")), None);
        assert_eq!(parse_indoor_bike_data(&hex("00")), None);
        assert_eq!(parse_indoor_bike_data(&[]), None);
    }
}
