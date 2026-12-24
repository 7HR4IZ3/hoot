//! `owly bridge`: one process that runs the radio, the receiver, discovery
//! and sending for a desktop app, which only draws. Commands come in as JSON
//! Lines on stdin, events go out the same way on stdout. When stdin closes,
//! everything is given back.
//!
//! The radio is held only while something needs it: being visible, looking
//! for devices, or a transfer.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use futures_util::StreamExt;
use owly_airdrop::driver::mdns::{Mdns, Registration};
use owly_airdrop::driver::receiver::{Cancel, Options, Receiver, ReceiverEvent, Request};
use owly_airdrop::driver::sender::{Event as SendEvent, Payload, Sender};
use owly_airdrop::driver::tls::Identity;
use owly_airdrop::proto::mdns::{RECEIVER_FLAGS, SUPPORTS_DVZIP, Service};
use owly_airdrop::proto::messages::Offer;
use owly_airdrop::proto::receiver::{ASK_TIMEOUT, Config};
use owly_airdrop::proto::sender::{self, Outcome};
use owlyd::api::{self, RadioProxy};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::airdrop::{self, Interface, Lease, Listed, RECEIVE_PORT};
use crate::wifi;

/// How long one round of looking for devices lasts. One that doesn't answer
/// for two rounds is dropped.
const SCAN_ROUND: Duration = Duration::from_secs(8);

#[derive(clap::Args)]
pub struct Args {
    /// Be visible for this many seconds from the start: 0 for until told
    /// otherwise.
    #[arg(long)]
    visible: Option<u64>,
    /// The name others see (default: the host name).
    #[arg(long)]
    name: Option<String>,
    /// Where received files go (default: the user's Downloads folder).
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Use this interface as it is, without owlyd, Bluetooth or
    /// notifications. For tests.
    #[arg(long, hide = true)]
    test_iface: Option<String>,
    /// Files to offer to send at the start.
    files: Vec<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
enum Cmd {
    /// 0 for until told otherwise.
    Visible {
        seconds: u64,
    },
    Hide,
    Answer {
        id: String,
        accept: bool,
    },
    /// Opens the file picker, and adds what's chosen to the files to send.
    Pick,
    /// Adds files to send, chosen by the frontend.
    Add {
        paths: Vec<PathBuf>,
    },
    Remove {
        file: u64,
    },
    /// Opens a file that's going to be sent, in its own app.
    Open {
        file: u64,
    },
    /// Forgets the files and stops looking for devices. What's being sent
    /// goes on.
    Clear,
    Send {
        device: String,
    },
    Cancel {
        id: String,
    },
    OpenFolder,
    /// Opens a link that was received. The user asked.
    OpenLink {
        id: String,
    },
}

/// Every event has every field, so a frontend can decode them all as one
/// type.
#[derive(Debug, Default, Serialize)]
struct Out {
    event: &'static str,
    id: String,
    /// The other device, or this one in `visible`.
    name: String,
    /// The first file's name, or a link.
    title: String,
    text: String,
    count: u64,
    done: u64,
    /// 0 when not known.
    total: u64,
    /// Bytes per second.
    rate: u64,
    seconds: u64,
    on: bool,
    incoming: bool,
    /// The device something is sent to, as `device` events call it.
    device: String,
    files: Vec<FileOut>,
}

#[derive(Debug, Clone, Serialize)]
struct FileOut {
    id: u64,
    name: String,
    /// The folder it's in.
    folder: String,
    size: u64,
}

struct Chosen {
    path: PathBuf,
    out: FileOut,
}

enum In {
    Cmd(Cmd),
    Eof,
    Up(Result<Link, String>),
    Down(String),
    Rx(ReceiverEvent),
    Device(Listed),
    ScanFailed(String),
    Send(u64, SendEvent),
    Sent(u64, io::Result<Outcome>),
    Picked(Result<Vec<PathBuf>, String>),
}

/// The radio, held.
struct Link {
    /// None in tests.
    lease: Option<(RadioProxy<'static>, u64)>,
    wifi: Vec<wifi::Connection>,
}

enum Radio {
    Off,
    Starting,
    Up(Link),
}

struct Listening {
    registration: Registration,
    events: JoinHandle<()>,
}

/// How far a transfer is.
enum Active {
    Asked { request: Request, until: Instant },
    Receiving(Cancel),
    Sending(JoinHandle<()>),
}

/// Bytes per second, smoothed.
struct Meter {
    at: Instant,
    bytes: u64,
    rate: f64,
    shown: Instant,
}

impl Meter {
    fn new() -> Self {
        let now = Instant::now();
        Meter {
            at: now,
            bytes: 0,
            rate: 0.0,
            shown: now - Duration::from_secs(1),
        }
    }

    /// The rate to show, or `None` when it's too soon to show another.
    fn update(&mut self, bytes: u64, now: Instant) -> Option<u64> {
        let span = now.duration_since(self.at).as_secs_f64();
        if span >= 0.25 {
            let rate = bytes.saturating_sub(self.bytes) as f64 / span;
            self.rate = if self.rate == 0.0 {
                rate
            } else {
                self.rate * 0.7 + rate * 0.3
            };
            self.at = now;
            self.bytes = bytes;
        }
        if now.duration_since(self.shown) < Duration::from_millis(80) {
            return None;
        }
        self.shown = now;
        Some(self.rate as u64)
    }
}

/// What a transfer is called: the receiver's number or ours, and which.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    In(u64),
    Out(u64),
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Key::In(n) => write!(f, "in-{n}"),
            Key::Out(n) => write!(f, "out-{n}"),
        }
    }
}

struct Transfer {
    key: Key,
    active: Active,
    device: String,
    peer: String,
    title: String,
    count: u64,
    total: u64,
    meter: Meter,
}

impl Transfer {
    fn out(&self, event: &'static str) -> Out {
        Out {
            event,
            id: self.key.to_string(),
            name: self.peer.clone(),
            title: self.title.clone(),
            count: self.count,
            total: self.total,
            incoming: matches!(self.key, Key::In(_)),
            device: self.device.clone(),
            ..Out::default()
        }
    }

    fn stop(self) {
        match self.active {
            Active::Sending(task) => task.abort(),
            Active::Receiving(cancel) => cancel.cancel(),
            Active::Asked { request, .. } => request.decline(),
        }
    }
}

struct Bridge {
    bus: Option<String>,
    iface: String,
    test: bool,
    name: String,
    dir: PathBuf,
    tx: mpsc::UnboundedSender<In>,
    radio: Radio,
    /// The radio didn't start, and waits for a new command to try again.
    stuck: bool,
    /// `Some(None)` is visible until told otherwise.
    visible: Option<Option<Instant>>,
    listening: Option<Listening>,
    files: Vec<Chosen>,
    /// The last number given to a file or a sending.
    last: u64,
    scan: Option<JoinHandle<()>>,
    devices: HashMap<String, (Listed, Instant)>,
    transfers: HashMap<Key, Transfer>,
    links: HashMap<String, String>,
}

pub async fn run(bus: Option<&str>, args: Args) -> Result<ExitCode, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let name = match args.name {
        Some(name) => name,
        None => nix::unistd::gethostname()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned(),
    };
    let dir = match args.dir {
        Some(dir) => dir,
        None => downloads()?,
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(read_commands(tx.clone()));
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| e.to_string())?;
    let mut bridge = Bridge {
        bus: bus.map(String::from),
        test: args.test_iface.is_some(),
        iface: args.test_iface.unwrap_or_else(|| "awdl0".into()),
        name,
        dir,
        tx,
        radio: Radio::Off,
        stuck: false,
        visible: None,
        listening: None,
        files: Vec::new(),
        last: 0,
        scan: None,
        devices: HashMap::new(),
        transfers: HashMap::new(),
        links: HashMap::new(),
    };
    if let Some(seconds) = args.visible {
        bridge.show(seconds);
    }
    let result: io::Result<()> = async {
        bridge.say(&Out {
            event: "hello",
            name: bridge.name.clone(),
            text: bridge.dir.display().to_string(),
            ..Out::default()
        })?;
        if !args.files.is_empty() {
            bridge.add(args.files)?;
        }
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            bridge.reconcile().await?;
            tokio::select! {
                message = rx.recv() => match message {
                    None | Some(In::Eof) => return Ok(()),
                    Some(message) => bridge.handle(message).await?,
                },
                _ = tick.tick() => bridge.tick()?,
                _ = tokio::signal::ctrl_c() => return Ok(()),
                _ = term.recv() => return Ok(()),
            }
        }
    }
    .await;
    bridge.close().await;
    match result {
        // The app is gone.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(ExitCode::SUCCESS),
        Err(e) => Err(e.to_string()),
        Ok(()) => Ok(ExitCode::SUCCESS),
    }
}

async fn read_commands(tx: mpsc::UnboundedSender<In>) {
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        match serde_json::from_str(&line) {
            Ok(cmd) => {
                let _ = tx.send(In::Cmd(cmd));
            }
            Err(e) => eprintln!("invalid command: {e}"),
        }
    }
    let _ = tx.send(In::Eof);
}

impl Bridge {
    fn say(&self, out: &Out) -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        serde_json::to_writer(&mut stdout, out).map_err(io::Error::from)?;
        stdout.write_all(b"\n")?;
        stdout.flush()
    }

    fn show(&mut self, seconds: u64) {
        self.stuck = false;
        self.visible = Some((seconds > 0).then(|| Instant::now() + Duration::from_secs(seconds)));
    }

    fn say_visible(&self) -> io::Result<()> {
        self.say(&Out {
            event: "visible",
            // Listening, rather than only meant to.
            on: self.visible.is_some() && self.listening.is_some(),
            name: self.name.clone(),
            // Rounded up, so it starts at the whole time and ends at 1.
            seconds: match self.visible {
                Some(Some(until)) => {
                    let left = until.saturating_duration_since(Instant::now());
                    left.as_millis().div_ceil(1000) as u64
                }
                _ => 0,
            },
            ..Out::default()
        })
    }

    fn say_radio(&self, text: &str) -> io::Result<()> {
        self.say(&Out {
            event: "radio",
            on: matches!(self.radio, Radio::Up(_)),
            title: match self.radio {
                Radio::Off if !text.is_empty() => "failed",
                Radio::Off => "off",
                Radio::Starting => "starting",
                Radio::Up(_) => "up",
            }
            .into(),
            text: text.into(),
            ..Out::default()
        })
    }

    /// Moves what's running towards what's wanted.
    async fn reconcile(&mut self) -> io::Result<()> {
        // A transfer in either direction outlives the time it started in.
        let any = |keys: fn(&Key) -> bool| self.transfers.keys().any(keys);
        let listen = self.visible.is_some()
            || (self.listening.is_some() && any(|k| matches!(k, Key::In(_))));
        let sending = any(|k| matches!(k, Key::Out(_)));
        let look = !self.files.is_empty();
        let wanted = listen || look || sending;

        if wanted && !self.stuck && matches!(self.radio, Radio::Off) {
            self.radio = Radio::Starting;
            self.say_radio("")?;
            let (bus, tx, test) = (self.bus.clone(), self.tx.clone(), self.test);
            tokio::spawn(async move {
                let link = if test {
                    Ok(Link {
                        lease: None,
                        wifi: Vec::new(),
                    })
                } else {
                    acquire(bus.as_deref(), tx.clone()).await
                };
                let _ = tx.send(In::Up(link));
            });
        }
        let up = matches!(self.radio, Radio::Up(_));
        if self.scan.is_some() && !(up && look) {
            self.stop_scan();
        }
        if self.listening.is_some() && !(up && listen) {
            self.stop_listening().await;
            self.say_visible()?;
        }
        if up && listen && self.listening.is_none() {
            match self.listen().await {
                Ok(listening) => {
                    self.listening = Some(listening);
                    self.say_visible()?;
                }
                Err(e) => {
                    self.release().await;
                    self.stuck = true;
                    self.visible = None;
                    self.say_radio(&format!("Couldn't listen for transfers: {e}"))?;
                }
            }
        }
        if up && look && self.scan.is_none() {
            self.start_scan();
        }
        if !wanted && matches!(self.radio, Radio::Up(_)) {
            self.release().await;
            self.say_radio("")?;
        }
        Ok(())
    }

    async fn release(&mut self) {
        self.stop_scan();
        self.stop_listening().await;
        if let Radio::Up(link) = std::mem::replace(&mut self.radio, Radio::Off)
            && let Some((radio, lease)) = link.lease
        {
            if let Err(e) = radio.release(lease).await {
                eprintln!("giving the radio back: {e}");
            }
            wifi::restore(link.wifi).await;
        }
    }

    async fn close(&mut self) {
        for (_, t) in self.transfers.drain() {
            t.stop();
        }
        // Started, but nobody's left to use it: the lease ends with this
        // process's connection to the bus.
        self.release().await;
    }

    async fn listen(&self) -> io::Result<Listening> {
        let iface = Interface::lookup(&self.iface)?;
        let burst = if self.test {
            None
        } else {
            match Lease::find(self.bus.as_deref(), &iface.name).await {
                Ok(lease) => airdrop::burst(lease.link.announce),
                Err(e) => {
                    eprintln!("not announcing as the radio asks: {e}");
                    None
                }
            }
        };
        let identity = Identity::load_or_generate(&state_dir()?)?;
        let mut config = Config::new(self.name.clone());
        config.model_name = "Linux".into();
        let addr = std::net::SocketAddrV6::new(iface.addr, RECEIVE_PORT, 0, iface.index);
        let options = Options::new(config, self.dir.clone());
        let (receiver, mut events) = Receiver::bind(addr, &identity, options).await?;
        tokio::spawn(receiver.run());
        let service_id = airdrop::interface_service_id(iface.addr);
        let registration = Mdns::new(iface.index)
            .with_burst(burst)
            .register(Service {
                instance: service_id.clone(),
                host: format!("owly-{service_id}"),
                port: RECEIVE_PORT,
                addr: iface.addr,
                flags: 0x089,
            })
            .await?;
        let tx = self.tx.clone();
        // Aborting this drops the receiver's events, which stops it.
        let events = tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if tx.send(In::Rx(event)).is_err() {
                    return;
                }
            }
        });
        Ok(Listening {
            registration,
            events,
        })
    }

    async fn stop_listening(&mut self) {
        let Some(listening) = self.listening.take() else {
            return;
        };
        let goodbye = listening.registration.withdraw();
        let _ = tokio::time::timeout(Duration::from_secs(2), goodbye).await;
        listening.events.abort();
        // The port is free once the receiver has noticed.
        let _ = listening.events.await;
        tokio::task::yield_now().await;
    }

    fn start_scan(&mut self) {
        let (bus, tx, test) = (self.bus.clone(), self.tx.clone(), self.test);
        let (name, iface) = (self.name.clone(), self.iface.clone());
        self.scan = Some(tokio::spawn(async move {
            if let Err(e) = scan(bus.as_deref(), &iface, name, test, &tx).await {
                let _ = tx.send(In::ScanFailed(e.to_string()));
            }
        }));
    }

    fn stop_scan(&mut self) {
        if let Some(scan) = self.scan.take() {
            scan.abort();
        }
    }

    fn add(&mut self, paths: Vec<PathBuf>) -> io::Result<()> {
        for path in paths {
            let path = std::path::absolute(&path)?;
            if self.files.iter().any(|f| f.path == path) {
                continue;
            }
            // Opened, to know now rather than halfway that it can't be read.
            match std::fs::File::open(&path).and_then(|f| f.metadata()) {
                Ok(m) => {
                    self.last += 1;
                    let out = FileOut {
                        id: self.last,
                        name: file_name(&path),
                        folder: folder(&path),
                        size: if m.is_dir() { 0 } else { m.len() },
                    };
                    self.files.push(Chosen { path, out });
                }
                Err(e) => self.say_notice(format!("Can't read {}: {e}", file_name(&path)))?,
            }
        }
        self.stuck = false;
        self.say_files()
    }

    fn say_files(&self) -> io::Result<()> {
        self.say(&Out {
            event: "files",
            count: self.files.len() as u64,
            total: self.files.iter().map(|f| f.out.size).sum(),
            files: self.files.iter().map(|f| f.out.clone()).collect(),
            ..Out::default()
        })
    }

    fn say_notice(&self, text: String) -> io::Result<()> {
        self.say(&Out {
            event: "notice",
            text,
            ..Out::default()
        })
    }

    /// The transfer to or from here called `id`.
    fn find(&self, id: &str) -> Option<Key> {
        self.transfers.keys().copied().find(|k| k.to_string() == id)
    }

    fn say_device(&self, id: &str, device: &Listed, on: bool) -> io::Result<()> {
        self.say(&Out {
            event: "device",
            id: id.into(),
            name: device.name.clone(),
            on,
            ..Out::default()
        })
    }

    fn tick(&mut self) -> io::Result<()> {
        let now = Instant::now();
        if let Some(Some(until)) = self.visible {
            if until <= now {
                self.visible = None;
            }
            if self.listening.is_some() {
                self.say_visible()?;
            }
        }
        for t in self.transfers.values() {
            if let Active::Asked { until, .. } = &t.active {
                let mut out = t.out("asking");
                out.seconds = until.saturating_duration_since(now).as_secs();
                self.say(&out)?;
            }
        }
        if self.scan.is_some() {
            // One that's busy receiving may not answer anything else.
            for t in self.transfers.values() {
                if let Some((_, seen)) = self.devices.get_mut(&t.device) {
                    *seen = now;
                }
            }
            let old: Vec<_> = self
                .devices
                .iter()
                .filter(|(_, (_, seen))| now.duration_since(*seen) > SCAN_ROUND * 2)
                .map(|(id, _)| id.clone())
                .collect();
            for id in old {
                if let Some((device, _)) = self.devices.remove(&id) {
                    self.say_device(&id, &device, false)?;
                }
            }
        }
        Ok(())
    }

    async fn handle(&mut self, message: In) -> io::Result<()> {
        match message {
            In::Eof => Ok(()),
            In::Cmd(cmd) => self.command(cmd),
            In::Up(Ok(link)) => {
                self.radio = Radio::Up(link);
                self.say_radio("")
            }
            In::Up(Err(e)) => {
                self.radio = Radio::Off;
                self.stuck = true;
                self.visible = None;
                self.say_radio(&e)
            }
            In::Down(reason) => {
                if !matches!(self.radio, Radio::Up(_)) {
                    return Ok(());
                }
                self.fail_all("The radio stopped.")?;
                self.stop_scan();
                self.stop_listening().await;
                if let Radio::Up(link) = std::mem::replace(&mut self.radio, Radio::Off) {
                    wifi::restore(link.wifi).await;
                }
                self.stuck = true;
                self.visible = None;
                self.say_radio(&format!("The radio stopped: {reason}"))
            }
            In::Rx(event) => self.received(event),
            In::Device(device) => {
                let id = device.addr.ip().to_string();
                let new = match self.devices.get(&id) {
                    Some((known, _)) => known.name != device.name,
                    None => true,
                };
                if new {
                    self.say_device(&id, &device, true)?;
                }
                self.devices.insert(id, (device, Instant::now()));
                Ok(())
            }
            In::ScanFailed(e) => self.say_notice(format!("Couldn't look for devices: {e}")),
            In::Send(n, event) => self.sending(Key::Out(n), event),
            In::Sent(n, outcome) => {
                let Some(t) = self.transfers.remove(&Key::Out(n)) else {
                    return Ok(());
                };
                let failed = |reason: String| Out {
                    text: reason,
                    ..t.out("failed")
                };
                let mut out = match outcome {
                    Ok(Outcome::Delivered) => t.out("done"),
                    Ok(Outcome::Declined) => t.out("declined"),
                    Ok(Outcome::Failed(reason)) => failed(reason.to_string()),
                    Err(e) => failed(e.to_string()),
                };
                out.done = out.total;
                self.say(&out)
            }
            In::Picked(Ok(files)) if files.is_empty() => Ok(()),
            In::Picked(Ok(files)) => self.add(files),
            In::Picked(Err(e)) => self.say_notice(e),
        }
    }

    fn command(&mut self, cmd: Cmd) -> io::Result<()> {
        match cmd {
            Cmd::Visible { seconds } => {
                self.show(seconds);
                self.say_visible()
            }
            Cmd::Hide => {
                self.visible = None;
                self.say_visible()
            }
            Cmd::Answer { id, accept } => self.answer(&id, accept),
            Cmd::Pick => {
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(In::Picked(pick().await));
                });
                Ok(())
            }
            Cmd::Add { paths } => self.add(paths),
            Cmd::Remove { file } => {
                self.files.retain(|f| f.out.id != file);
                self.say_files()
            }
            Cmd::Open { file } => {
                if let Some(f) = self.files.iter().find(|f| f.out.id == file) {
                    open(f.path.as_os_str());
                }
                Ok(())
            }
            Cmd::Clear => {
                self.files.clear();
                self.say_files()
            }
            Cmd::Send { device } => self.send(&device),
            Cmd::Cancel { id } => {
                let Some(t) = self.find(&id).and_then(|k| self.transfers.remove(&k)) else {
                    return Ok(());
                };
                let out = t.out("cancelled");
                t.stop();
                self.say(&out)
            }
            Cmd::OpenFolder => {
                open(self.dir.as_os_str());
                Ok(())
            }
            Cmd::OpenLink { id } => {
                if let Some(link) = self.links.get(&id) {
                    open(link.as_ref());
                }
                Ok(())
            }
        }
    }

    fn answer(&mut self, id: &str, accept: bool) -> io::Result<()> {
        let asked = |t: &Transfer| matches!(t.active, Active::Asked { .. });
        let Some(key) = self.find(id).filter(|k| asked(&self.transfers[k])) else {
            return Ok(());
        };
        let Some(mut t) = self.transfers.remove(&key) else {
            return Ok(());
        };
        let Active::Asked { request, .. } = t.active else {
            unreachable!()
        };
        if !accept {
            request.decline();
            return Ok(());
        }
        t.active = Active::Receiving(request.canceller());
        t.meter = Meter::new();
        request.accept();
        self.say(&t.out("progress"))?;
        self.transfers.insert(key, t);
        Ok(())
    }

    fn send(&mut self, to: &str) -> io::Result<()> {
        // Once to each device at a time.
        if self.files.is_empty() || self.transfers.values().any(|t| t.device == to) {
            return Ok(());
        }
        let Some((device, _)) = self.devices.get(to) else {
            return self.say_notice("That device is no longer nearby.".into());
        };
        let device = device.clone();
        let files: Vec<_> = self.files.iter().map(|f| f.path.clone()).collect();
        self.last += 1;
        let n = self.last;
        let (name, tx, test) = (self.name.clone(), self.tx.clone(), self.test);
        let peer = device.name.clone();
        let task = tokio::spawn(async move {
            // Keeps the phone listening until it has the files.
            let _advert = airdrop::advertise(test).await;
            let outcome = async {
                let config = sender::Config::new(name, airdrop::random_service_id()?);
                let (events, mut updates) = mpsc::unbounded_channel();
                let forward = tx.clone();
                tokio::spawn(async move {
                    while let Some(event) = updates.recv().await {
                        let _ = forward.send(In::Send(n, event));
                    }
                });
                let flags = if device.flags == 0 {
                    RECEIVER_FLAGS | SUPPORTS_DVZIP
                } else {
                    device.flags
                };
                Sender::new(config)?
                    .send(device.addr, &Payload::Files(files), flags, Some(events))
                    .await
            }
            .await;
            let _ = tx.send(In::Sent(n, outcome));
        });
        let key = Key::Out(n);
        let t = Transfer {
            key,
            active: Active::Sending(task),
            device: to.into(),
            peer,
            title: self.files[0].out.name.clone(),
            count: self.files.len() as u64,
            total: 0,
            meter: Meter::new(),
        };
        self.say(&t.out("waiting"))?;
        self.transfers.insert(key, t);
        Ok(())
    }

    fn sending(&mut self, key: Key, event: SendEvent) -> io::Result<()> {
        let Some(t) = self.transfers.get_mut(&key) else {
            return Ok(());
        };
        let out = match event {
            SendEvent::Accepted => {
                t.meter = Meter::new();
                t.out("progress")
            }
            SendEvent::Progress(p) => {
                t.total = p.total;
                let Some(rate) = t.meter.update(p.sent, Instant::now()) else {
                    return Ok(());
                };
                Out {
                    done: p.sent,
                    rate,
                    ..t.out("progress")
                }
            }
        };
        self.say(&out)
    }

    fn received(&mut self, event: ReceiverEvent) -> io::Result<()> {
        match event {
            ReceiverEvent::Discovered { .. } => Ok(()),
            ReceiverEvent::Request(request) => {
                let (title, count, total) = match &request.ask.offer {
                    Offer::Files(files) => (
                        files[0].name.clone(),
                        files.len() as u64,
                        // Unless they all have one, the sum means nothing.
                        files
                            .iter()
                            .map(|f| f.size)
                            .sum::<Option<u64>>()
                            .unwrap_or(0),
                    ),
                    Offer::Urls(urls) => (urls[0].clone(), urls.len() as u64, 0),
                };
                let key = Key::In(request.id);
                let t = Transfer {
                    key,
                    device: String::new(),
                    peer: request.ask.sender_computer_name.clone(),
                    title,
                    count,
                    total,
                    meter: Meter::new(),
                    active: Active::Asked {
                        request,
                        until: Instant::now() + ASK_TIMEOUT,
                    },
                };
                self.notify(&format!("{} would like to share", t.peer), &t.title);
                let mut out = t.out("asking");
                out.seconds = ASK_TIMEOUT.as_secs();
                self.say(&out)?;
                self.transfers.insert(key, t);
                Ok(())
            }
            ReceiverEvent::Withdrawn { id } => match self.transfers.remove(&Key::In(id)) {
                Some(t) => self.say(&t.out("withdrawn")),
                None => Ok(()),
            },
            ReceiverEvent::Progress { id, bytes } => {
                let Some(t) = self.transfers.get_mut(&Key::In(id)) else {
                    return Ok(());
                };
                let Some(rate) = t.meter.update(bytes, Instant::now()) else {
                    return Ok(());
                };
                let out = Out {
                    done: bytes,
                    rate,
                    ..t.out("progress")
                };
                self.say(&out)
            }
            ReceiverEvent::Urls { id, urls } => {
                let Some(t) = self.transfers.remove(&Key::In(id)) else {
                    return Ok(());
                };
                // Never anything but a web page, and only when asked.
                let mut out = t.out("done");
                if let Some(link) = urls.into_iter().find(|u| is_web(u)) {
                    out.text = link.clone();
                    self.links.insert(out.id.clone(), link);
                }
                self.say(&out)
            }
            ReceiverEvent::Received { id, paths } => {
                let Some(t) = self.transfers.remove(&Key::In(id)) else {
                    return Ok(());
                };
                let mut out = t.out("done");
                // What they're called here, which can differ from the offer.
                if let Some(first) = paths.first() {
                    out.title = file_name(first);
                }
                out.count = paths.len() as u64;
                out.done = out.total;
                self.notify(&format!("Received from {}", t.peer), &out.title);
                self.say(&out)
            }
            ReceiverEvent::Failed { id, reason } => {
                let Some(t) = self.transfers.remove(&Key::In(id)) else {
                    return Ok(());
                };
                self.say(&Out {
                    text: reason,
                    ..t.out("failed")
                })
            }
        }
    }

    fn fail_all(&mut self, reason: &str) -> io::Result<()> {
        for (_, t) in std::mem::take(&mut self.transfers) {
            let out = Out {
                text: reason.into(),
                ..t.out("failed")
            };
            t.stop();
            self.say(&out)?;
        }
        Ok(())
    }

    fn notify(&self, title: &str, body: &str) {
        if self.test {
            return;
        }
        // The body is markup, and the name is the sender's.
        let body = body
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        spawn(
            tokio::process::Command::new("notify-send")
                .args(["--app-name=Hoot", "--icon=hoot", "--"])
                .arg(title)
                .arg(body),
        );
    }
}

/// Takes the radio, and says when it's taken away again.
async fn acquire(bus: Option<&str>, tx: mpsc::UnboundedSender<In>) -> Result<Link, String> {
    let conn = api::connect(bus)
        .await
        .map_err(|e| format!("Owly's radio service can't be reached: {e}"))?;
    let radio = RadioProxy::new(&conn).await.map_err(|e| e.to_string())?;
    let mut states = radio
        .receive_radio_state()
        .await
        .map_err(|e| format!("Owly's radio service can't be reached: {e}"))?;
    let wifi = wifi::active();
    let (lease, _) = radio
        .acquire(0)
        .await
        .map_err(|e| crate::radio::exit_code(&e).1)?;
    tokio::spawn(async move {
        while let Some(state) = states.next().await {
            if let Ok(a) = state.args()
                && a.lease == lease
                && a.state == "idle"
            {
                let _ = tx.send(In::Down(a.reason.to_string()));
                return;
            }
        }
    });
    Ok(Link {
        lease: Some((radio, lease)),
        wifi,
    })
}

/// Looks for devices, in rounds, until aborted.
async fn scan(
    bus: Option<&str>,
    iface: &str,
    name: String,
    test: bool,
    tx: &mpsc::UnboundedSender<In>,
) -> io::Result<()> {
    let iface = Interface::lookup(iface)?;
    let _advert = airdrop::advertise(test).await;
    let config = sender::Config::new(name, airdrop::random_service_id()?);
    let sender = Sender::new(config)?;
    let lease = if test {
        None
    } else {
        Lease::find(bus, &iface.name)
            .await
            .inspect_err(|e| eprintln!("not trying the radio's AWDL peers: {e}"))
            .ok()
    };
    loop {
        let deadline = Instant::now() + SCAN_ROUND;
        let by_peers = async {
            if let Some(lease) = &lease {
                airdrop::discover_peers(&iface, &sender, lease, deadline, |found| {
                    let _ = tx.send(In::Device(found));
                    false
                })
                .await;
            }
        };
        let by_mdns = airdrop::browse_receivers(&iface, &sender, SCAN_ROUND, |found| {
            let _ = tx.send(In::Device(found.clone()));
            false
        });
        let (by_mdns, ()) = tokio::join!(by_mdns, by_peers);
        if let Err(e) = by_mdns {
            if lease.is_none() {
                return Err(e);
            }
            eprintln!("not browsing mDNS: {e}");
        }
    }
}

/// The desktop's file picker. No files when it's dismissed.
async fn pick() -> Result<Vec<PathBuf>, String> {
    let out = tokio::process::Command::new("zenity")
        .args([
            "--file-selection",
            "--multiple",
            "--separator=\n",
            "--title=Choose files to send",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("Couldn't open the file picker (zenity): {e}"))?;
    Ok(paths_from(&out.stdout))
}

fn paths_from(lines: &[u8]) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    lines
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| PathBuf::from(std::ffi::OsStr::from_bytes(l)))
        .collect()
}

fn is_web(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

fn open(what: &std::ffi::OsStr) {
    spawn(tokio::process::Command::new("xdg-open").arg(what));
}

fn spawn(command: &mut tokio::process::Command) {
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        Ok(mut child) => {
            tokio::spawn(async move { child.wait().await });
        }
        Err(e) => eprintln!("{:?}: {e}", command.as_std().get_program()),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// The folder `path` is in, with `~` for the home folder.
fn folder(path: &Path) -> String {
    let dir = path.parent().unwrap_or(path);
    match home().and_then(|h| dir.strip_prefix(h).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => dir.display().to_string(),
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn state_dir() -> io::Result<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(home()?.join(".local/state")))
        .map(|d| d.join("owly"))
        .ok_or_else(|| io::Error::other("no XDG_STATE_HOME or HOME"))
}

fn downloads() -> Result<PathBuf, String> {
    let said = std::process::Command::new("xdg-user-dir")
        .arg("DOWNLOAD")
        .output()
        .ok()
        .and_then(|out| paths_from(&out.stdout).into_iter().next())
        .filter(|d| d.is_absolute());
    said.or_else(|| Some(home()?.join("Downloads")))
        .ok_or_else(|| "no HOME".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_read_and_unknown_ones_refused() {
        let cmd: Cmd = serde_json::from_str(r#"{"cmd":"visible","seconds":600}"#).unwrap();
        assert!(matches!(cmd, Cmd::Visible { seconds: 600 }));
        let cmd: Cmd =
            serde_json::from_str(r#"{"cmd":"answer","id":"in-3","accept":false}"#).unwrap();
        assert!(matches!(cmd, Cmd::Answer { id, accept: false } if id == "in-3"));
        for bad in [
            r#"{"cmd":"answer","id":"in-3"}"#,
            r#"{"cmd":"run"}"#,
            r#"{"cmd":"visible","seconds":-1}"#,
        ] {
            assert!(serde_json::from_str::<Cmd>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn picked_paths_keep_spaces_and_odd_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let paths = paths_from(b"/tmp/a b.jpg\n/tmp/\xff.png\n");
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], PathBuf::from("/tmp/a b.jpg"));
        assert_eq!(paths[1].as_os_str().as_bytes(), b"/tmp/\xff.png");
        assert!(paths_from(b"").is_empty());
    }

    #[test]
    fn only_web_links_can_be_opened() {
        assert!(is_web("https://example.com"));
        assert!(is_web("HTTP://example.com"));
        for no in ["file:///etc/passwd", "javascript:alert(1)", "tel:1", ""] {
            assert!(!is_web(no), "{no}");
        }
    }

    #[test]
    fn the_rate_settles_and_isnt_shown_too_often() {
        let mut meter = Meter::new();
        let start = meter.at;
        let at = |ms| start + Duration::from_millis(ms);
        let mut shown = 0;
        let mut last = 0;
        for ms in (10..=3000).step_by(10) {
            if let Some(rate) = meter.update(ms * 1000, at(ms)) {
                shown += 1;
                last = rate;
            }
        }
        assert!((990_000..=1_010_000).contains(&last), "{last}");
        assert!((30..=38).contains(&shown), "{shown}");
    }
}
