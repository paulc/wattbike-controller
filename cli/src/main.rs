//! Offline CLI for the Wattbike Atom. See SPEC.md.
//!
//!   wattbike scan  [--secs N]
//!   wattbike probe [--device NAME] [--secs N] [--session] [--gear N | --erg W]
//!   wattbike ride  [--device NAME] [--gear N | --erg W] [--raw]

use std::error::Error;
use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use btleplug::api::{Central, Characteristic, Manager as _, Peripheral as _, ScanFilter, ValueNotification, WriteType};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::{Stream, StreamExt};
use proto::{BikeData, Cmd, Event, Odometer, PACKET_LEN};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Packet = [u8; PACKET_LEN];

const NAME_PREFIX: &str = "WattbikeAtom";
const MAX_WATTS: u16 = 2000;
/// How long the bike gets to echo a Set command before it is resent once.
const ECHO_TIMEOUT_MS: u64 = 2000;
/// With no FTMS frame for this long, check whether the bike is still connected.
const STALE_MS: u128 = 5000;

const USAGE: &str = "usage:
  wattbike scan  [--secs N]
  wattbike probe [--device NAME] [--secs N] [--session] [--gear N | --erg W]
  wattbike ride  [--device NAME] [--gear N | --erg W] [--raw]

probe connects, sends GetVersionEx/GetGear/GetErgoMode, optionally starts a
session and sets a gear or ergo target, then prints every notification from the
Wattbike and FTMS Indoor Bike Data characteristics for --secs (default 30).

ride shows power, cadence and distance once a second. While riding, type:
  e <watts>   ergo mode at <watts> (0-2000)
  g <gear>    gear mode in <gear> (1-22)
  q           quit (also Ctrl-C or Ctrl-D); ergo is turned off on exit
--raw prints every Wattbike packet sent and received.";

const RIDE_HELP: &str = "commands: e <watts> | g <gear> | q";

#[derive(Debug, Default, PartialEq)]
struct Args {
    cmd: String,
    device: Option<String>,
    secs: Option<u64>,
    session: bool,
    raw: bool,
    gear: Option<u8>,
    erg: Option<u16>,
}

impl Args {
    fn mode(&self) -> Option<Mode> {
        self.erg.map(Mode::Erg).or(self.gear.map(Mode::Gear))
    }
}

fn parse_gear(s: &str) -> std::result::Result<u8, String> {
    match s.parse() {
        Ok(g) if (1..=proto::MAX_GEAR).contains(&g) => Ok(g),
        _ => Err(format!("gear must be 1..={}", proto::MAX_GEAR)),
    }
}

fn parse_watts(s: &str) -> std::result::Result<u16, String> {
    match s.parse() {
        Ok(w) if w <= MAX_WATTS => Ok(w),
        _ => Err(format!("watts must be 0..={MAX_WATTS}")),
    }
}

fn parse_args(mut it: impl Iterator<Item = String>) -> std::result::Result<Args, String> {
    let mut a = Args { cmd: it.next().ok_or("missing command")?, ..Default::default() };
    if !["scan", "probe", "ride"].contains(&a.cmd.as_str()) {
        return Err(format!("unknown command '{}'", a.cmd));
    }
    while let Some(flag) = it.next() {
        let mut val = || it.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--device" => a.device = Some(val()?),
            "--secs" => a.secs = Some(val()?.parse().map_err(|_| "--secs: not a number")?),
            "--session" if a.cmd == "probe" => a.session = true,
            "--raw" if a.cmd == "ride" => a.raw = true,
            "--gear" => a.gear = Some(parse_gear(&val()?).map_err(|e| format!("--gear: {e}"))?),
            "--erg" => a.erg = Some(parse_watts(&val()?).map_err(|e| format!("--erg: {e}"))?),
            _ => return Err(format!("unknown option '{flag}' for {}", a.cmd)),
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
        "probe" => probe(&args).await,
        _ => ride(&args).await,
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

type Notifications = std::pin::Pin<Box<dyn Stream<Item = ValueNotification> + Send>>;

/// A connected bike with Wattbike notifications and FTMS Indoor Bike Data subscribed.
struct Connection {
    link: Link,
    notifications: Notifications,
    wb_notify: Uuid,
}

async fn connect(device: Option<&str>, log: bool) -> Result<Connection> {
    let adapter = adapter().await?;
    println!("looking for {}...", device.unwrap_or(NAME_PREFIX));
    let (bike, name) = find_bike(&adapter, device).await?;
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
    let notifications = bike.notifications().await?;
    bike.subscribe(&wb_notify).await?;
    if let Some(c) = &ftms {
        bike.subscribe(c).await?;
    }
    let link = Link { bike, write: wb_write, seq: 0, t0, log };
    Ok(Connection { link, notifications, wb_notify: wb_notify.uuid })
}

/// Sends proprietary packets with an incrementing sequence number.
struct Link {
    bike: Peripheral,
    write: Characteristic,
    seq: u8,
    t0: Instant,
    log: bool,
}

impl Link {
    async fn send(&mut self, pkt: Packet) -> Result<()> {
        // The builders take seq as an argument; stamp ours over it here.
        let mut pkt = pkt;
        pkt[0] = self.seq;
        self.seq = self.seq.wrapping_add(1);
        if self.log {
            println!("{} > WB   {}", stamp(self.t0), hex(&pkt));
        }
        self.bike.write(&self.write, &pkt, WriteType::WithResponse).await?;
        Ok(())
    }

    fn now_ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    async fn close(self) {
        self.bike.disconnect().await.ok();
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

// ---------------------------------------------------------------- probe

async fn probe(args: &Args) -> Result<()> {
    let Connection { mut link, mut notifications, wb_notify } = connect(args.device.as_deref(), true).await?;
    println!("subscribed; '>' = sent, '<' = received\n");

    let (t0, ftms_uuid) = (link.t0, Uuid::from_u128(proto::FTMS_INDOOR_BIKE_DATA));
    let printer = tokio::spawn(async move {
        while let Some(n) = notifications.next().await {
            let (tag, detail) = if n.uuid == wb_notify {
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

    let res = probe_steps(&mut link, args).await;

    // Always try to leave the bike as we found it, even after an error or Ctrl-C.
    if let Some(w) = args.erg {
        println!("\nturning ergo off");
        step(&mut link, proto::set_ergo(0, false, w)).await.ok();
        step(&mut link, proto::get(0, Cmd::GetErgoMode)).await.ok();
    }
    if args.session {
        step(&mut link, proto::end_session(0)).await.ok();
    }
    sleep(Duration::from_millis(500)).await;
    printer.abort();
    link.close().await;
    res
}

/// Send one packet, then give the bike time to answer before the next.
async fn step(link: &mut Link, pkt: Packet) -> Result<()> {
    link.send(pkt).await?;
    sleep(Duration::from_millis(300)).await;
    Ok(())
}

async fn probe_steps(link: &mut Link, args: &Args) -> Result<()> {
    for cmd in [Cmd::GetVersionEx, Cmd::GetGear, Cmd::GetErgoMode] {
        step(link, proto::get(0, cmd)).await?;
    }
    if args.session {
        let ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        step(link, proto::start_session(0, ms)).await?;
    }
    if let Some(w) = args.erg {
        step(link, proto::set_ergo(0, true, w)).await?;
        step(link, proto::get(0, Cmd::GetErgoMode)).await?;
    }
    if let Some(g) = args.gear {
        step(link, proto::set_gear(0, g)).await?;
        step(link, proto::get(0, Cmd::GetGear)).await?;
    }

    let secs = args.secs.unwrap_or(30);
    println!("\nlistening for {secs}s: pedal now (Ctrl-C to stop early)\n");
    tokio::select! {
        _ = sleep(Duration::from_secs(secs)) => {}
        _ = tokio::signal::ctrl_c() => println!("\ninterrupted"),
    }
    // Read back the final state so the log shows whether settings stuck.
    step(link, proto::get(0, Cmd::GetGear)).await?;
    step(link, proto::get(0, Cmd::GetErgoMode)).await?;
    Ok(())
}

// ---------------------------------------------------------------- ride

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Erg(u16),
    Gear(u8),
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Mode::Erg(w) => write!(f, "ERG {w}W"),
            Mode::Gear(g) => write!(f, "GEAR {g}"),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Input {
    Set(Mode),
    Quit,
}

/// Parse a line typed during a ride. `Ok(None)` for a blank line.
fn parse_input(line: &str) -> std::result::Result<Option<Input>, String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    match words.as_slice() {
        [] => Ok(None),
        ["q" | "quit"] => Ok(Some(Input::Quit)),
        ["e", w] => Ok(Some(Input::Set(Mode::Erg(parse_watts(w)?)))),
        ["g", g] => Ok(Some(Input::Set(Mode::Gear(parse_gear(g)?)))),
        _ => Err(RIDE_HELP.into()),
    }
}

/// A Set request waiting for the bike to echo the new state.
#[derive(Debug, PartialEq)]
struct Pending {
    want: Mode,
    deadline_ms: u64,
    retried: bool,
}

/// What we know about the bike during a ride. No I/O, so it can be unit tested:
/// methods return the packets to send, with seq 0 (Link stamps the real one).
#[derive(Debug, Default)]
struct RideState {
    gear: Option<u8>,
    /// (on, watts), as last reported by the bike.
    ergo: Option<(bool, u16)>,
    pending: Option<Pending>,
    data: BikeData,
    odo: Odometer,
}

impl RideState {
    fn ergo_on(&self) -> Option<bool> {
        self.ergo.map(|(on, _)| on)
    }

    /// The mode the bike is in, as far as it has told us.
    fn mode(&self) -> Option<Mode> {
        match (self.ergo, self.gear) {
            (Some((true, w)), _) => Some(Mode::Erg(w)),
            (Some((false, _)), Some(g)) => Some(Mode::Gear(g)),
            _ => None,
        }
    }

    fn request(&mut self, want: Mode, now_ms: u64) -> Vec<Packet> {
        self.pending = Some(Pending { want, deadline_ms: now_ms + ECHO_TIMEOUT_MS, retried: false });
        self.packets(want)
    }

    fn packets(&self, want: Mode) -> Vec<Packet> {
        match want {
            Mode::Erg(w) => vec![proto::set_ergo(0, true, w)],
            Mode::Gear(g) => {
                let mut v = Vec::new();
                // Gear mode means ergo off; turn it off unless the bike says it already is.
                if self.ergo_on() != Some(false) {
                    v.push(proto::set_ergo(0, false, self.ergo.map_or(0, |(_, w)| w)));
                }
                v.push(proto::set_gear(0, g));
                v
            }
        }
    }

    /// Apply a decoded Wattbike packet. Returns the mode if it completes the pending request.
    fn on_wb(&mut self, ev: Event) -> Option<Mode> {
        match ev {
            Event::Gear(g) => self.gear = Some(g),
            Event::Ergo { on, watts } => self.ergo = Some((on, watts)),
            _ => return None,
        }
        let want = self.pending.as_ref()?.want;
        (self.mode() == Some(want)).then(|| {
            self.pending = None;
            want
        })
    }

    fn on_ftms(&mut self, d: BikeData, now_ms: u64) {
        if let Some(v) = d.speed_kmh {
            self.odo.update(now_ms, v);
        }
        self.data = d;
    }

    /// Call periodically. Resends a request once if it was not echoed in time,
    /// and gives up (Err) after the second timeout.
    fn check_timeout(&mut self, now_ms: u64) -> std::result::Result<Vec<Packet>, String> {
        let Some(p) = self.pending.as_mut() else { return Ok(vec![]) };
        if now_ms < p.deadline_ms {
            return Ok(vec![]);
        }
        let want = p.want;
        if p.retried {
            self.pending = None;
            return Err(format!("bike did not confirm {want}"));
        }
        p.retried = true;
        p.deadline_ms = now_ms + ECHO_TIMEOUT_MS;
        Ok(self.packets(want))
    }

    fn status(&self) -> String {
        let opt = |v: Option<String>| v.unwrap_or_else(|| "--".into());
        let mut mode = opt(self.mode().map(|m| m.to_string()));
        if let Some(p) = &self.pending {
            mode += &format!(" (setting {})", p.want);
        }
        format!(
            "{mode} | power {} W | cad {} rpm | dist {:.2} km",
            opt(self.data.power_w.map(|w| w.to_string())),
            opt(self.data.cadence_rpm.map(|c| format!("{c:.0}"))),
            self.odo.metres() / 1000.0,
        )
    }
}

async fn send_all(link: &mut Link, pkts: Vec<Packet>) -> Result<()> {
    for p in pkts {
        link.send(p).await?;
    }
    Ok(())
}

async fn ride(args: &Args) -> Result<()> {
    let Connection { mut link, mut notifications, wb_notify } = connect(args.device.as_deref(), args.raw).await?;
    let ftms_uuid = Uuid::from_u128(proto::FTMS_INDOOR_BIKE_DATA);
    let mut st = RideState::default();

    let res = async {
        link.send(proto::get(0, Cmd::GetGear)).await?;
        link.send(proto::get(0, Cmd::GetErgoMode)).await?;
        if let Some(m) = args.mode() {
            let pkts = st.request(m, link.now_ms());
            send_all(&mut link, pkts).await?;
        }
        println!("{RIDE_HELP}");

        let mut stdin = BufReader::new(tokio::io::stdin()).lines();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut last_frame = Instant::now();
        loop {
            tokio::select! {
                n = notifications.next() => {
                    let Some(n) = n else { return Err("bike disconnected".into()) };
                    if n.uuid == wb_notify {
                        if args.raw {
                            println!("{} < WB   {}  | {}", stamp(link.t0), hex(&n.value), describe_wb(&n.value));
                        }
                        if let Some(p) = proto::decode(&n.value)
                            && let Some(m) = st.on_wb(p.event)
                        {
                            println!("bike set to {m}");
                        }
                    } else if n.uuid == ftms_uuid
                        && let Some(d) = proto::parse_indoor_bike_data(&n.value)
                    {
                        st.on_ftms(d, link.now_ms());
                        last_frame = Instant::now();
                    }
                }
                line = stdin.next_line() => {
                    // EOF (Ctrl-D) or a read error quits like 'q'.
                    let Ok(Some(line)) = line else { return Ok(()) };
                    match parse_input(&line) {
                        Ok(Some(Input::Quit)) => return Ok(()),
                        Ok(Some(Input::Set(m))) => {
                            let pkts = st.request(m, link.now_ms());
                            send_all(&mut link, pkts).await?;
                        }
                        Ok(None) => {}
                        Err(e) => println!("{e}"),
                    }
                }
                _ = tick.tick() => {
                    match st.check_timeout(link.now_ms()) {
                        Ok(pkts) => send_all(&mut link, pkts).await?,
                        Err(e) => println!("warning: {e}"),
                    }
                    if last_frame.elapsed().as_millis() > STALE_MS && !link.bike.is_connected().await.unwrap_or(false) {
                        return Err("bike disconnected".into());
                    }
                    println!("{}", st.status());
                }
                _ = tokio::signal::ctrl_c() => return Ok(()),
            }
        }
    }
    .await;

    // Don't leave the bike holding a fixed load. Bounded, in case the link is gone.
    if st.ergo_on() != Some(false) {
        let w = st.ergo.map_or(0, |(_, w)| w);
        match timeout(Duration::from_secs(2), link.send(proto::set_ergo(0, false, w))).await {
            Ok(Ok(())) => println!("ergo off"),
            _ => println!("warning: could not turn ergo off"),
        }
    }
    println!("distance {:.2} km", st.odo.metres() / 1000.0);
    link.close().await;
    res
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
    fn parses_ride_options() {
        let a = args("ride --erg 150 --raw").unwrap();
        assert_eq!((a.raw, a.mode()), (true, Some(Mode::Erg(150))));
        assert_eq!(args("ride --gear 12").unwrap().mode(), Some(Mode::Gear(12)));
        assert_eq!(args("ride").unwrap().mode(), None);
    }

    #[test]
    fn rejects_bad_args() {
        for bad in [
            "",
            "fly",
            "probe --gear 0",
            "probe --gear 23",
            "probe --erg -5",
            "probe --erg 2001",
            "probe --gear 5 --erg 100",
            "probe --secs",
            "probe --raw",
            "ride --session",
            "ride --bogus",
        ] {
            assert!(args(bad).is_err(), "accepted: {bad:?}");
        }
    }

    #[test]
    fn parses_ride_input() {
        assert_eq!(parse_input(""), Ok(None));
        assert_eq!(parse_input("  q "), Ok(Some(Input::Quit)));
        assert_eq!(parse_input("e 200"), Ok(Some(Input::Set(Mode::Erg(200)))));
        assert_eq!(parse_input("g 1"), Ok(Some(Input::Set(Mode::Gear(1)))));
        for bad in ["e -5", "e 2001", "g 0", "g 30", "g", "e x", "x 1", "e 1 2"] {
            assert!(parse_input(bad).is_err(), "accepted: {bad:?}");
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

    fn known(ergo: (bool, u16), gear: u8) -> RideState {
        RideState { ergo: Some(ergo), gear: Some(gear), ..Default::default() }
    }

    #[test]
    fn erg_request_confirmed_by_echo() {
        let mut st = known((false, 100), 13);
        assert_eq!(st.mode(), Some(Mode::Gear(13)));
        assert_eq!(st.request(Mode::Erg(150), 0), vec![proto::set_ergo(0, true, 150)]);
        assert!(st.status().starts_with("GEAR 13 (setting ERG 150W)"));
        assert_eq!(st.on_wb(Event::Ergo { on: true, watts: 150 }), Some(Mode::Erg(150)));
        assert_eq!((st.pending.as_ref(), st.mode()), (None, Some(Mode::Erg(150))));
    }

    #[test]
    fn gear_from_ergo_turns_ergo_off_first() {
        let mut st = known((true, 150), 16);
        let pkts = st.request(Mode::Gear(8), 0);
        assert_eq!(pkts, vec![proto::set_ergo(0, false, 150), proto::set_gear(0, 8)]);
        // Echo order as captured: ergo off, then the two gear packets.
        assert_eq!(st.on_wb(Event::Ergo { on: false, watts: 150 }), None);
        assert_eq!(st.on_wb(Event::Gear(8)), Some(Mode::Gear(8)));
        assert_eq!(st.on_wb(Event::Gear(8)), None); // second echo: nothing pending
    }

    #[test]
    fn gear_in_gear_mode_sends_only_set_gear() {
        let mut st = known((false, 100), 13);
        assert_eq!(st.request(Mode::Gear(6), 0), vec![proto::set_gear(0, 6)]);
        // State not yet known: ergo off is sent to be safe.
        let mut st = RideState::default();
        assert_eq!(st.request(Mode::Gear(6), 0), vec![proto::set_ergo(0, false, 0), proto::set_gear(0, 6)]);
    }

    #[test]
    fn unrelated_echo_does_not_confirm() {
        let mut st = known((false, 100), 13);
        st.request(Mode::Gear(6), 0);
        assert_eq!(st.on_wb(Event::Gear(13)), None);
        assert!(st.pending.is_some());
    }

    #[test]
    fn timeout_retries_once_then_gives_up() {
        let mut st = known((false, 100), 13);
        st.request(Mode::Erg(200), 1000);
        assert_eq!(st.check_timeout(2999), Ok(vec![]));
        assert_eq!(st.check_timeout(3000), Ok(vec![proto::set_ergo(0, true, 200)]));
        assert_eq!(st.check_timeout(4999), Ok(vec![]));
        assert_eq!(st.check_timeout(5000), Err("bike did not confirm ERG 200W".into()));
        assert_eq!(st.pending, None);
        assert_eq!(st.check_timeout(9000), Ok(vec![]));
    }

    #[test]
    fn status_line() {
        let mut st = RideState::default();
        assert_eq!(st.status(), "-- | power -- W | cad -- rpm | dist 0.00 km");
        st.on_wb(Event::Gear(16));
        st.on_wb(Event::Ergo { on: false, watts: 100 });
        let frame = |v| BikeData { speed_kmh: Some(v), cadence_rpm: Some(66.5), distance_m: None, power_w: Some(231) };
        st.on_ftms(frame(36.0), 0);
        st.on_ftms(frame(36.0), 1000); // 10 m/s for 1 s
        assert_eq!(st.status(), "GEAR 16 | power 231 W | cad 66 rpm | dist 0.01 km");
    }
}
