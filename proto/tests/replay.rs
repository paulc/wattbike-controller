//! Replays `wattbike probe` captures from the real bike through the protocol code.

use wattbike_proto::*;

const LOG: &str = include_str!("fixtures/probe-2026-12-30.log");

struct Line<'a> {
    section: &'a str,
    ms: u64,
    sent: bool,
    tag: &'a str,
    bytes: Vec<u8>,
}

fn lines() -> Vec<Line<'static>> {
    let mut section = "";
    let mut out = Vec::new();
    for raw in LOG.lines() {
        let raw = raw.trim();
        if let Some(s) = raw.strip_prefix("# == ") {
            section = s;
        }
        if raw.is_empty() || raw.starts_with('#') {
            continue;
        }
        let data = raw.split('|').next().unwrap();
        let mut f = data.split_whitespace();
        let ms = f.next().unwrap().trim_end_matches("ms").parse().unwrap();
        let sent = f.next().unwrap() == ">";
        let tag = f.next().unwrap();
        let bytes = f.map(|h| u8::from_str_radix(h, 16).unwrap()).collect();
        out.push(Line { section, ms, sent, tag, bytes });
    }
    out
}

#[test]
fn sent_packets_match_encoders() {
    let sent: Vec<_> = lines().into_iter().filter(|l| l.sent).collect();
    assert!(sent.len() >= 8);
    for l in sent {
        let (seq, pl) = (l.bytes[0], &l.bytes[3..]);
        let built = match l.bytes[2] {
            0xB5 => set_gear(seq, pl[0]),
            0xB9 => set_ergo(seq, pl[0] == 2, u16::from_le_bytes([pl[1], pl[2]])),
            c => get(seq, Cmd::from_u8(c).unwrap()),
        };
        assert_eq!(built.to_vec(), l.bytes);
    }
}

#[test]
fn bike_packets_decode() {
    let mut events = Vec::new();
    for l in lines().into_iter().filter(|l| !l.sent && l.tag == "WB") {
        assert_eq!(l.bytes.len(), PACKET_LEN);
        let p = decode(&l.bytes).unwrap();
        assert_eq!(p.device, 0x03, "inbound device byte");
        assert!(!matches!(p.event, Event::Other { .. }), "undecoded: {:?}", l.bytes);
        events.push(p.event);
    }
    assert_eq!(events[0], Event::Version { raw: 1_035_100 });
    for e in [
        Event::Gear(13),
        Event::Gear(6),
        Event::Gear(16),
        Event::Ergo { on: false, watts: 100 },
        Event::Ergo { on: true, watts: 150 },
        Event::Ergo { on: false, watts: 150 },
    ] {
        assert!(events.contains(&e), "missing {e:?}");
    }
}

#[test]
fn ftms_frames_parse() {
    for l in lines().into_iter().filter(|l| l.tag == "FTMS") {
        let d = parse_indoor_bike_data(&l.bytes).unwrap();
        assert_eq!(u16::from_le_bytes([l.bytes[0], l.bytes[1]]), 0x0044);
        assert!(d.speed_kmh.is_some() && d.cadence_rpm.is_some() && d.power_w.is_some());
        assert_eq!(d.distance_m, None);
    }
}

#[test]
fn odometer_over_gear16_stream() {
    let mut odo = Odometer::default();
    let mut n = 0;
    for l in lines().into_iter().filter(|l| l.tag == "FTMS" && l.section.starts_with("probe --gear 16")) {
        odo.update(l.ms, parse_indoor_bike_data(&l.bytes).unwrap().speed_kmh.unwrap());
        n += 1;
    }
    assert!(n > 40);
    // About 21.5 s at an average of roughly 29 km/h (8 m/s), so about 170 m.
    let m = odo.metres();
    assert!((160.0..185.0).contains(&m), "{m} m");
}
