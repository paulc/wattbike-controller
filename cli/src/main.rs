//! Offline CLI for the Wattbike Atom. See SPEC.md.
//!
//!   wattbike scan  [--secs N]
//!   wattbike probe [--device NAME] [--secs N] [--session] [--gear N] [--erg W]

use std::error::Error;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use btleplug::api::{Central, Characteristic, Manager as _, Peripheral as _, ScanFilter, WriteType};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use proto::{Cmd, Event, PACKET_LEN};
use tokio::time::sleep;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const NAME_PREFIX: &str = "WattbikeAtom";
const USAGE: &str = "usage:
  wattbike scan  [--secs N]
  wattbike probe [--device NAME] [--secs N] [--session] [--gear N] [--erg W]

probe connects, sends GetVersionEx/GetGear/GetErgoMode, optionally starts a
session and sets a gear or ergo target, then prints every notification from the
Wattbike and FTMS Indoor Bike Data characteristics for --secs (default 30).";

#[derive(Debug, Default, PartialEq)]
struct Args {
    cmd: String,
    device: Option<String>,
    secs: Option<u64>,
    session: bool,
    gear: Option<u8>,
    erg: Option<u16>,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> std::result::Result<Args, String> {
    let mut a = Args { cmd: it.next().ok_or("missing command")?, ..Default::default() };
    if a.cmd != "scan" && a.cmd != "probe" {
        return Err(format!("unknown command '{}'", a.cmd));
    }
    while let Some(flag) = it.next() {
        let mut val = || it.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--device" => a.device = Some(val()?),
            "--secs" => a.secs = Some(val()?.parse().map_err(|_| "--secs: not a number")?),
            "--session" => a.session = true,
            "--gear" => {
                let g: u8 = val()?.parse().map_err(|_| "--gear: not a number")?;
                if !(1..=proto::MAX_GEAR).contains(&g) {
                    return Err(format!("--gear must be 1..={}", proto::MAX_GEAR));
                }
                a.gear = Some(g);
            }
            "--erg" => {
                let w: u16 = val()?.parse().map_err(|_| "--erg: not a number")?;
                if w > 2000 {
                    return Err("--erg must be 0..=2000".into());
                }
                a.erg = Some(w);
            }
            _ => return Err(format!("unknown option '{flag}'")),
        }
    }
    if a.gear.is_some() && a.erg.is_some() {
        return Err("use either --gear or --erg, not both".into());
    }
    Ok(a)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

#[tokio::main]
async fn main() {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    let res = match args.cmd.as_str() {
        "scan" => scan(args.secs.unwrap_or(5)).await,
        _ => probe(&args).await,
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn adapter() -> Result<Adapter> {
    let manager = Manager::new().await?;
    let adapter = manager.adapters().await?.into_iter().next().ok_or("no Bluetooth adapter found")?;
    adapter.start_scan(ScanFilter::default()).await?;
    Ok(adapter)
}

async fn name_of(p: &Peripheral) -> Option<String> {
    p.properties().await.ok().flatten().and_then(|pr| pr.local_name)
}

async fn scan(secs: u64) -> Result<()> {
    let adapter = adapter().await?;
    println!("scanning for {secs}s...");
    sleep(Duration::from_secs(secs)).await;
    for p in adapter.peripherals().await? {
        let Some(props) = p.properties().await? else { continue };
        let Some(name) = props.local_name else { continue };
        if name.starts_with(NAME_PREFIX) {
            println!("{name}  id={}  rssi={:?}", p.id(), props.rssi);
        }
    }
    Ok(())
}

/// Scan until a bike whose name matches `device` (or starts with NAME_PREFIX) appears.
async fn find_bike(adapter: &Adapter, device: Option<&str>) -> Result<(Peripheral, String)> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        for p in adapter.peripherals().await? {
            if let Some(name) = name_of(&p).await {
                let hit = match device {
                    Some(d) => name.contains(d) || p.id().to_string().eq_ignore_ascii_case(d),
                    None => name.starts_with(NAME_PREFIX),
                };
                if hit {
                    return Ok((p, name));
                }
            }
        }
        sleep(Duration::from_millis(500)).await;
    }
    Err("bike not found (is the Hub app disconnected?)".into())
}

/// Sends proprietary packets with an incrementing sequence number and logs them.
struct Link {
    bike: Peripheral,
    write: Characteristic,
    seq: u8,
    t0: Instant,
}

impl Link {
    async fn send(&mut self, pkt: [u8; PACKET_LEN]) -> Result<()> {
        // The builders take seq as an argument; stamp ours over it here.
        let mut pkt = pkt;
        pkt[0] = self.seq;
        self.seq = self.seq.wrapping_add(1);
        println!("{} > WB   {}", stamp(self.t0), hex(&pkt));
        self.bike.write(&self.write, &pkt, WriteType::WithResponse).await?;
        // The app keeps one command in flight; give the bike time to answer.
        sleep(Duration::from_millis(300)).await;
        Ok(())
    }
}

fn stamp(t0: Instant) -> String {
    format!("{:>7}ms", t0.elapsed().as_millis())
}

fn describe_wb(v: &[u8]) -> String {
    let Some(p) = proto::decode(v) else { return "short packet".into() };
    let name = Cmd::from_u8(v[2])
        .map(|c| format!("{c:?}"))
    .unwrap_or_else(|| format!("cmd 0x{:02X}", v[2]));
    let detail = match p.event {
        Event::Stroke0 { force_sum, time, .. } => match proto::stroke_power(force_sum, time, 0.17) {
            Some((w, rpm)) => format!("{:?} => {w:.0} W, {rpm:.0} rpm", p.event),
            None => format!("{:?}", p.event),
        },
        Event::Other { .. } => "(not decoded)".into(),
        e => format!("{e:?}"),
    };
    format!("seq={} dev=0x{:02X} {name}: {detail}", p.seq, p.device)
}

async fn probe(args: &Args) -> Result<()> {
    let adapter = adapter().await?;
    println!("looking for {}...", args.device.as_deref().unwrap_or(NAME_PREFIX));
    let (bike, name) = find_bike(&adapter, args.device.as_deref()).await?;
    adapter.stop_scan().await.ok();
    println!("connecting to {name} ({})", bike.id());
    bike.connect().await?;
    bike.discover_services().await?;

    let chars = bike.characteristics();
    let find = |u: u128| chars.iter().find(|c| c.uuid == Uuid::from_u128(u)).cloned();
    let wb_notify = find(proto::WB_NOTIFY).ok_or("Wattbike notify characteristic not found")?;
    let wb_write = find(proto::WB_WRITE).ok_or("Wattbike write characteristic not found")?;
    let ftms = find(proto::FTMS_INDOOR_BIKE_DATA);
    if ftms.is_none() {
        println!("warning: FTMS Indoor Bike Data not found");
    }

    let t0 = Instant::now();
    let mut notifications = bike.notifications().await?;
    bike.subscribe(&wb_notify).await?;
    if let Some(c) = &ftms {
        bike.subscribe(c).await?;
    }
    println!("subscribed; '>' = sent, '<' = received\n");

    let (notify_uuid, ftms_uuid) = (wb_notify.uuid, Uuid::from_u128(proto::FTMS_INDOOR_BIKE_DATA));
    let printer = tokio::spawn(async move {
        while let Some(n) = notifications.next().await {
            let (tag, detail) = if n.uuid == notify_uuid {
                ("WB  ", describe_wb(&n.value))
            } else if n.uuid == ftms_uuid {
                ("FTMS", format!("{:?}", proto::parse_indoor_bike_data(&n.value)))
            } else {
                ("????", n.uuid.to_string())
            };
            println!("{} < {tag} {}  | {detail}", stamp(t0), hex(&n.value));
        }
        println!("{} notification stream ended (disconnected?)", stamp(t0));
    });

    let mut link = Link { bike, write: wb_write, seq: 0, t0 };
    let res = probe_steps(&mut link, args).await;

    // Always try to leave the bike as we found it, even after an error or Ctrl-C.
    if let Some(w) = args.erg {
        println!("\nturning ergo off");
        link.send(proto::set_ergo(0, false, w)).await.ok();
        link.send(proto::get(0, Cmd::GetErgoMode)).await.ok();
    }
    if args.session {
        link.send(proto::end_session(0)).await.ok();
    }
    sleep(Duration::from_millis(500)).await;
    printer.abort();
    link.bike.disconnect().await.ok();
    res
}

async fn probe_steps(link: &mut Link, args: &Args) -> Result<()> {
    for cmd in [Cmd::GetVersionEx, Cmd::GetGear, Cmd::GetErgoMode] {
        link.send(proto::get(0, cmd)).await?;
    }
    if args.session {
        let ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        link.send(proto::start_session(0, ms)).await?;
    }
    if let Some(w) = args.erg {
        link.send(proto::set_ergo(0, true, w)).await?;
        link.send(proto::get(0, Cmd::GetErgoMode)).await?;
    }
    if let Some(g) = args.gear {
        link.send(proto::set_gear(0, g)).await?;
        link.send(proto::get(0, Cmd::GetGear)).await?;
    }

    let secs = args.secs.unwrap_or(30);
    println!("\nlistening for {secs}s: pedal now (Ctrl-C to stop early)\n");
    tokio::select! {
        _ = sleep(Duration::from_secs(secs)) => {}
        _ = tokio::signal::ctrl_c() => println!("\ninterrupted"),
    }
    // Read back the final state so the log shows whether settings stuck.
    link.send(proto::get(0, Cmd::GetGear)).await?;
    link.send(proto::get(0, Cmd::GetErgoMode)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> std::result::Result<Args, String> {
        parse_args(s.split_whitespace().map(String::from))
    }

    #[test]
    fn parses_probe_options() {
        let a = args("probe --device 26113232 --secs 10 --session --gear 8").unwrap();
        assert_eq!(a.device.as_deref(), Some("26113232"));
        assert_eq!((a.secs, a.session, a.gear, a.erg), (Some(10), true, Some(8), None));
        assert_eq!(args("probe --erg 150").unwrap().erg, Some(150));
    }

    #[test]
    fn rejects_bad_input() {
        for bad in [
            "",
            "ride",
            "probe --gear 0",
            "probe --gear 23",
            "probe --erg -5",
            "probe --erg 2001",
            "probe --gear 5 --erg 100",
            "probe --secs",
            "probe --bogus",
        ] {
            assert!(args(bad).is_err(), "accepted: {bad:?}");
        }
    }

    #[test]
    fn describes_packets() {
        let mut v = [0u8; PACKET_LEN];
        v[..4].copy_from_slice(&[9, 3, 0xB6, 6]);
        assert_eq!(describe_wb(&v), "seq=9 dev=0x03 GetGear: Gear(6)");
        v[2] = 0xEB;
        assert_eq!(describe_wb(&v), "seq=9 dev=0x03 cmd 0xEB: (not decoded)");
        assert_eq!(describe_wb(&[1]), "short packet");
    }
}
