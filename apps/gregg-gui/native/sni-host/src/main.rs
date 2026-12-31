//! A CI-only StatusNotifierItem **host** (a.k.a. "tray host") used to prove
//! that the Gregg GUI's Linux system tray really works.
//!
//! Slint 1.18 implements the Linux system tray with the `ksni` crate, and
//! `ksni` is a StatusNotifierItem *client*: it needs a StatusNotifierItem
//! *host* to talk to. On a normal desktop that host is the panel (KDE's
//! `plasmashell`, the GNOME Shell extension, and so on). A headless CI runner
//! has no such host, so without one the tray would silently not exist and a
//! green build would prove nothing at all.
//!
//! This helper *is* that host. It owns the well-known name
//! `org.kde.StatusNotifierWatcher`, serves the `org.kde.StatusNotifierWatcher`
//! interface at `/StatusNotifierWatcher`, and then it starts the GUI and
//! inspects the item the GUI registers.
//!
//! It runs in two modes:
//!
//! * `--mode with-host` — the watcher name is owned, so the GUI *must* find a
//!   tray host. The helper asserts that the GUI reports `tray=available`,
//!   registers an item, that the item's `ToolTip` carries the live fleet
//!   state rather than a placeholder, that the item's menu is the *context*
//!   menu — the tray's click opens the pulldown, and the pulldown carries the
//!   fleet — and that the GUI placed the pulldown inside the work area it
//!   reported.
//! * `--mode no-host` — the watcher name is deliberately *not* owned, so the
//!   GUI must find no tray host. The helper asserts that the GUI reports
//!   `tray=unavailable` and keeps running instead of dying.
//!
//! Every check prints a `sni-host: PASS <check> <detail>` line; a failed check
//! prints `sni-host: FAIL <check> <detail>` and makes the process exit
//! non-zero. Nothing here is ever skipped: if the session bus or the display
//! is missing, the helper fails.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::{self, UnboundedReceiver};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};

/// The well-known name a StatusNotifierItem host must own.
const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
/// The object path the watcher's interface is served at.
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
/// The object path a StatusNotifierItem is served at.
const ITEM_PATH: &str = "/StatusNotifierItem";
/// The StatusNotifierItem interface.
const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
/// The dbusmenu interface a StatusNotifierItem's menu is served under.
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
/// The bus daemon's own service name.
const DBUS_SERVICE: &str = "org.freedesktop.DBus";
/// The bus daemon's own object path.
const DBUS_PATH: &str = "/org/freedesktop/DBus";
/// The bus daemon's own interface.
const DBUS_INTERFACE: &str = "org.freedesktop.DBus";

/// The line the GUI prints when it managed to create a system tray.
const TRAY_AVAILABLE: &str = "gregg-gui: tray=available";

/// The native tray menu's one entry.
///
/// The tray's **click** opens the pulldown, and the pulldown carries the
/// fleet, the metrics and the forms. The native menu is the *context* menu,
/// and it carries the application's own way out and nothing else.
const QUIT_ENTRY: &str = "Quit Gregg";
/// The line the GUI prints when it could not create a system tray.
const TRAY_UNAVAILABLE: &str = "gregg-gui: tray=unavailable";

/// Whether the native menu is the context menu: exactly one entry, and that
/// entry is [`QUIT_ENTRY`]. Any extra launcher entry is a regression even
/// though the labels still "contain" `Quit Gregg`.
fn is_context_menu(labels: &[String]) -> bool {
    labels.len() == 1 && labels[0].as_str() == QUIT_ENTRY
}

/// How many lines of GUI output are kept for failure messages.
const TRANSCRIPT_LIMIT: usize = 400;

/// The bus names of the items registered with the watcher.
type ItemList = Arc<Mutex<Vec<String>>>;

/// The GUI's captured output: every line it printed, tagged with the stream.
type Transcript = Arc<Mutex<Vec<String>>>;

/// The `org.kde.StatusNotifierWatcher` interface.
///
/// This is deliberately minimal, but it is not a stub: `ksni` refuses to
/// register an item unless `IsStatusNotifierHostRegistered` is `true`, so a
/// host that lies about that property would make the whole exercise vacuous.
#[derive(Clone)]
struct Watcher {
    /// The bus names of the registered items, in registration order.
    items: ItemList,
    registered: Arc<AtomicBool>,
    probe_calls: Arc<Mutex<Vec<(String, bool, bool)>>>,
    fail_probe: Arc<Mutex<Option<String>>>,
}

impl Default for Watcher {
    fn default() -> Self {
        Self {
            items: Arc::new(Mutex::new(Vec::new())),
            registered: Arc::new(AtomicBool::new(true)),
            probe_calls: Arc::new(Mutex::new(Vec::new())),
            fail_probe: Arc::new(Mutex::new(None)),
        }
    }
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    /// `RegisterStatusNotifierItem(s service)`.
    ///
    /// The `signal_context` argument is injected by the object server: it is
    /// how the `StatusNotifierItemRegistered` signal is emitted.
    async fn register_status_notifier_item(
        &self,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        service: &str,
    ) -> zbus::fdo::Result<()> {
        {
            let mut items = self
                .items
                .lock()
                .expect("the watcher item list was poisoned");
            if !items.iter().any(|item| item == service) {
                items.push(service.to_string());
            }
        }
        WatcherSignals::status_notifier_item_registered(&emitter, service)
            .await
            .map_err(|err| zbus::fdo::Error::Failed(err.to_string()))
    }

    /// `RegisterStatusNotifierHost(s service)`. Nothing to do: this helper
    /// only ever hosts items, it never renders them.
    async fn register_status_notifier_host(&self, _service: &str) -> zbus::fdo::Result<()> {
        Ok(())
    }

    /// `RegisteredStatusNotifierItems` — the bus names of the live items.
    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items
            .lock()
            .expect("the watcher item list was poisoned")
            .clone()
    }

    /// `IsStatusNotifierHostRegistered` — must be `true`, or `ksni` refuses to
    /// register its item and the tray never appears.
    #[zbus(property)]
    fn is_status_notifier_host_registered(
        &self,
        #[zbus(header)] header: Option<zbus::message::Header<'_>>,
    ) -> zbus::fdo::Result<bool> {
        let registered = self.registered.load(Ordering::Acquire);
        if let Some(sender) = header.as_ref().and_then(zbus::message::Header::sender) {
            let sender = sender.to_string();
            let failed =
                self.fail_probe.lock().expect("failure selector").as_ref() == Some(&sender);
            let mut calls = self.probe_calls.lock().expect("probe calls");
            if calls.len() < 256 {
                calls.push((sender, registered, failed));
            }
            if failed {
                return Err(zbus::fdo::Error::Failed("injected watcher failure".into()));
            }
        }
        Ok(registered)
    }

    /// `ProtocolVersion` — 0 is the version every host in the wild speaks.
    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    /// `StatusNotifierItemRegistered(s)`.
    #[zbus(signal)]
    async fn status_notifier_item_registered(
        _emitter: &SignalEmitter<'_>,
        _service: &str,
    ) -> zbus::Result<()>;
}

/// Which half of the exercise to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Own the watcher name: the GUI must find a tray host.
    WithHost,
    /// Own nothing: the GUI must find no tray host and must survive it.
    NoHost,
    WatcherLifecycle,
}

/// The command line.
struct Args {
    /// Which half to run.
    mode: Mode,
    /// The `gregg-gui` executable under test.
    gui: PathBuf,
    /// The `gregg` client executable the GUI is told to use.
    gregg: PathBuf,
    /// The configuration file the GUI is told to read.
    config: PathBuf,
    /// Text that must appear in the tray's tooltip.
    expect_status: String,
    /// The fixture host's name, which the tray's tooltip must **not** name.
    ///
    /// The tray's one line is the fleet's counts and nothing else: a line
    /// that also carried the host names was elided away on any fleet of any
    /// size. The counts are what prove the tray carries the *fleet* and not
    /// a placeholder, because they only appear once the first fleet document
    /// has arrived.
    host_name: String,
    /// How long any single wait may take.
    timeout: Duration,
}

/// Reads the next flag value.
fn next_value(iter: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    iter.next().ok_or_else(|| format!("{flag} needs a value"))
}

/// Parses the command line.
fn parse_args() -> Result<Args, String> {
    let mut mode: Option<Mode> = None;
    let mut gui: Option<PathBuf> = None;
    let mut gregg: Option<PathBuf> = None;
    let mut config: Option<PathBuf> = None;
    let mut expect_status: Option<String> = None;
    let mut host_name: Option<String> = None;
    let mut timeout: Option<Duration> = None;

    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--mode" => {
                let value = next_value(&mut iter, "--mode")?;
                mode = Some(match value.as_str() {
                    "with-host" => Mode::WithHost,
                    "no-host" => Mode::NoHost,
                    "watcher-lifecycle" => Mode::WatcherLifecycle,
                    other => {
                        return Err(format!(
                            "--mode must be `with-host`, `no-host`, or `watcher-lifecycle`, not `{other}`"
                        ))
                    }
                });
            }
            "--gui" => gui = Some(PathBuf::from(next_value(&mut iter, "--gui")?)),
            "--gregg" => gregg = Some(PathBuf::from(next_value(&mut iter, "--gregg")?)),
            "--config" => config = Some(PathBuf::from(next_value(&mut iter, "--config")?)),
            "--expect-status" => {
                expect_status = Some(next_value(&mut iter, "--expect-status")?);
            }
            "--host-name" => {
                host_name = Some(next_value(&mut iter, "--host-name")?);
            }
            "--timeout-secs" => {
                let value = next_value(&mut iter, "--timeout-secs")?;
                let secs: u64 = value
                    .parse()
                    .map_err(|_| format!("--timeout-secs must be a number, not `{value}`"))?;
                timeout = Some(Duration::from_secs(secs));
            }
            other => return Err(format!("unrecognized argument: {other}")),
        }
    }

    Ok(Args {
        mode: mode.ok_or("--mode is required")?,
        gui: gui.ok_or("--gui is required")?,
        gregg: gregg.ok_or("--gregg is required")?,
        config: config.ok_or("--config is required")?,
        expect_status: expect_status.ok_or("--expect-status is required")?,
        host_name: host_name.ok_or("--host-name is required")?,
        timeout: timeout.unwrap_or(Duration::from_secs(90)),
    })
}

/// Prints a passing check.
fn pass(check: &str, detail: impl std::fmt::Display) {
    println!("sni-host: PASS {check} {detail}");
}

/// Prints the GUI's captured output, so a failure says what the GUI said.
fn transcript_text(transcript: &Transcript) -> String {
    let lines = transcript
        .lock()
        .map(|lines| lines.join("\n"))
        .unwrap_or_else(|_| "<the transcript could not be read>".to_string());
    if lines.trim().is_empty() {
        "<the GUI printed nothing>".to_string()
    } else {
        lines
    }
}

/// Where the pulldown was put, and where it was allowed to be put.
///
/// The GUI reports both, so that a native exercise can check the *position*
/// and not only that a window appeared.
#[derive(Debug, Clone, Copy)]
struct Placement {
    /// The pulldown's left edge.
    x: f64,
    /// The pulldown's top edge.
    y: f64,
    /// The pulldown's width.
    width: f64,
    /// The pulldown's height.
    height: f64,
    /// The work area's left edge.
    area_left: f64,
    /// The work area's top edge.
    area_top: f64,
    /// The work area's width.
    area_width: f64,
    /// The work area's height.
    area_height: f64,
}

impl Placement {
    /// Whether the pulldown is inside the work area it reported.
    fn is_inside(&self) -> bool {
        self.x >= self.area_left
            && self.y >= self.area_top
            && self.x + self.width <= self.area_left + self.area_width
            && self.y + self.height <= self.area_top + self.area_height
    }
}

/// Reads the pulldown's placement out of one of the GUI's output lines.
///
/// The line is `gregg-gui: pulldown=placed x=.. y=.. width=.. height=.. area=l,t,wxh`.
fn parse_placement(line: &str) -> Option<Placement> {
    if !line.contains("pulldown=placed") {
        return None;
    }
    let mut x = None;
    let mut y = None;
    let mut width = None;
    let mut height = None;
    let mut area = None;
    for field in line.split_whitespace() {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match key {
            "x" => x = value.parse().ok(),
            "y" => y = value.parse().ok(),
            "width" => width = value.parse().ok(),
            "height" => height = value.parse().ok(),
            "area" => {
                let (left, rest) = value.split_once(',')?;
                let (top, rest) = rest.split_once(',')?;
                let (area_width, area_height) = rest.split_once('x')?;
                area = Some((
                    left.parse().ok()?,
                    top.parse().ok()?,
                    area_width.parse().ok()?,
                    area_height.parse().ok()?,
                ));
            }
            _ => {}
        }
    }
    let (area_left, area_top, area_width, area_height) = area?;
    Some(Placement {
        x: x?,
        y: y?,
        width: width?,
        height: height?,
        area_left,
        area_top,
        area_width,
        area_height,
    })
}

/// The pulldown's placement, from the GUI's output.
fn find_placement(transcript: &Transcript) -> Option<Placement> {
    let lines = transcript.lock().ok()?;
    lines.iter().find_map(|line| parse_placement(line))
}

/// Waits for the GUI to report where it put the pulldown.
///
/// The GUI prints that line once the pulldown's **native** window exists, and
/// the native window is created on the event loop's own terms — so the line
/// arrives whenever it arrives. The exercise therefore **waits** for it,
/// within the budget it already has, instead of reading the transcript once
/// and hoping the line was in it: a check that depends on the machine being
/// idle is a check that fails at random.
///
/// This is what the Windows exercise already does — it waits for the line,
/// bounded by its timeout — so the two exercises now behave the same way.
///
/// The transcript is the whole of the GUI's output, so it is still what a
/// failure quotes.
async fn wait_for_placement(
    receiver: &mut UnboundedReceiver<String>,
    transcript: &Transcript,
    deadline: Instant,
) -> Result<Placement, String> {
    let never = || {
        format!(
            "the GUI never reported where it put the pulldown; its output was:\n{}",
            transcript_text(transcript)
        )
    };
    loop {
        if let Some(placement) = find_placement(transcript) {
            return Ok(placement);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(never());
        }
        match tokio::time::timeout(remaining, receiver.recv()).await {
            // The line is in the transcript by the time the channel hands it
            // over, so the next turn finds it.
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(format!(
                    "the GUI exited before reporting where it put the pulldown; \
                     its output was:\n{}",
                    transcript_text(transcript)
                ));
            }
            Err(_) => return Err(never()),
        }
    }
}

/// Reads one of the GUI's output streams line by line.
fn pipe_lines<R: Read + Send + 'static>(
    stream: R,
    name: &'static str,
    sender: mpsc::UnboundedSender<String>,
    transcript: Transcript,
) {
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            {
                let mut lines = transcript.lock().expect("the GUI transcript was poisoned");
                if lines.len() < TRANSCRIPT_LIMIT {
                    lines.push(format!("{name}: {line}"));
                }
            }
            if sender.send(line).is_err() {
                break;
            }
        }
    });
}

/// Spawns the GUI with both output streams captured.
fn spawn_gui(
    gui: &Path,
    gregg: &Path,
    config: &Path,
    panel: bool,
) -> Result<(Child, UnboundedReceiver<String>, Transcript), String> {
    let mut command = Command::new(gui);
    command
        .arg("--config")
        .arg(config)
        .arg("--gregg")
        .arg(gregg);
    if panel {
        command.arg("--panel");
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cannot start the GUI at {}: {err}", gui.display()))?;

    let (sender, receiver) = mpsc::unbounded_channel::<String>();
    let transcript = Arc::new(Mutex::new(Vec::new()));

    if let Some(stdout) = child.stdout.take() {
        pipe_lines(stdout, "stdout", sender.clone(), Arc::clone(&transcript));
    }
    if let Some(stderr) = child.stderr.take() {
        pipe_lines(stderr, "stderr", sender.clone(), Arc::clone(&transcript));
    }
    drop(sender);

    Ok((child, receiver, transcript))
}

/// Waits for the GUI's `tray=` startup line.
///
/// `want_available` says which value the line must carry. A GUI that prints
/// the *other* value is a failure, not something to shrug at: the whole point
/// of the two passes is that the value tracks the presence of a tray host.
async fn wait_for_tray_line(
    receiver: &mut UnboundedReceiver<String>,
    child: &mut Child,
    transcript: &Transcript,
    deadline: Instant,
    want_available: bool,
) -> Result<String, String> {
    let wanted = if want_available {
        TRAY_AVAILABLE
    } else {
        TRAY_UNAVAILABLE
    };
    let unwanted = if want_available {
        TRAY_UNAVAILABLE
    } else {
        TRAY_AVAILABLE
    };

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "timed out waiting for `{wanted}` from the GUI; its output was:\n{}",
                transcript_text(transcript)
            ));
        }
        match tokio::time::timeout(remaining, receiver.recv()).await {
            Ok(Some(line)) => {
                if line.contains(wanted) {
                    return Ok(line);
                }
                if line.contains(unwanted) {
                    return Err(format!(
                        "the GUI printed `{unwanted}` where `{wanted}` was expected; \
                         its output was:\n{}",
                        transcript_text(transcript)
                    ));
                }
            }
            Ok(None) => {
                let status = child
                    .try_wait()
                    .ok()
                    .flatten()
                    .map_or_else(|| "unknown".to_string(), |status| status.to_string());
                return Err(format!(
                    "the GUI exited ({status}) before printing `{wanted}`; its output was:\n{}",
                    transcript_text(transcript)
                ));
            }
            Err(_) => {
                return Err(format!(
                    "timed out waiting for `{wanted}` from the GUI; its output was:\n{}",
                    transcript_text(transcript)
                ));
            }
        }
    }
}

/// The bus name that currently owns `WATCHER_NAME`, if any.
async fn watcher_owner() -> Result<Option<String>, String> {
    let connection = zbus::Connection::session()
        .await
        .map_err(|err| format!("there is no D-Bus session bus to talk to: {err}"))?;
    let bus = zbus::Proxy::new(&connection, DBUS_SERVICE, DBUS_PATH, DBUS_INTERFACE)
        .await
        .map_err(|err| format!("cannot reach the bus daemon: {err}"))?;
    match bus.call_method("GetNameOwner", &WATCHER_NAME).await {
        Ok(reply) => {
            let owner: String = reply
                .body()
                .deserialize()
                .map_err(|err| format!("cannot read the owner of {WATCHER_NAME}: {err}"))?;
            Ok(Some(owner))
        }
        // No owner: the name is free, which is what the caller asked about.
        Err(_) => Ok(None),
    }
}

/// Waits until the GUI has registered an item, and returns its bus name.
async fn wait_for_registered_item(
    items: &ItemList,
    transcript: &Transcript,
    deadline: Instant,
) -> Result<String, String> {
    loop {
        let registered = items
            .lock()
            .expect("the watcher item list was poisoned")
            .clone();
        if let Some(first) = registered.first() {
            return Ok(first.clone());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for the GUI to register a StatusNotifierItem; \
                 its output was:\n{}",
                transcript_text(transcript)
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Reads a string out of a D-Bus value.
fn value_as_str(value: &Value<'_>) -> Option<String> {
    match value {
        Value::Str(text) => Some(text.as_str().to_string()),
        _ => None,
    }
}

/// Reads a string or an object path out of an owned D-Bus value.
fn owned_as_text(value: &OwnedValue) -> Option<String> {
    match Value::from(value.clone()) {
        Value::Str(text) => Some(text.as_str().to_string()),
        Value::ObjectPath(path) => Some(path.as_str().to_string()),
        _ => None,
    }
}

/// The `ToolTip` property, as `(icon_name, icon_pixmap, title, description)`.
struct ToolTip {
    /// The tooltip's title: the GUI's fleet status.
    title: String,
    /// The tooltip's description.
    description: String,
}

/// Reads the `ToolTip` property.
fn read_tooltip(value: &OwnedValue) -> Result<ToolTip, String> {
    let Value::Structure(fields) = Value::from(value.clone()) else {
        return Err("the ToolTip property is not a structure".to_string());
    };
    let fields = fields.fields();
    let text = |index: usize| fields.get(index).and_then(value_as_str).unwrap_or_default();
    Ok(ToolTip {
        title: text(2),
        description: text(3),
    })
}

/// Reads every label of the item's dbusmenu.
async fn read_menu_labels(
    connection: &zbus::Connection,
    item_bus_name: &str,
    menu_path: &str,
) -> Result<Vec<String>, String> {
    let menu = zbus::Proxy::new(connection, item_bus_name, menu_path, MENU_INTERFACE)
        .await
        .map_err(|err| format!("cannot reach the tray menu at {menu_path}: {err}"))?;
    // An empty id list means "every item" in the dbusmenu specification.
    let reply = menu
        .call_method(
            "GetGroupProperties",
            &(Vec::<i32>::new(), vec!["label".to_string()]),
        )
        .await
        .map_err(|err| format!("cannot read the tray menu: {err}"))?;
    let items: Vec<(i32, HashMap<String, OwnedValue>)> = reply
        .body()
        .deserialize()
        .map_err(|err| format!("cannot decode the tray menu: {err}"))?;

    let mut labels = Vec::new();
    for (_id, properties) in items {
        if let Some(label) = properties.get("label") {
            if let Some(text) = owned_as_text(label) {
                labels.push(text);
            }
        }
    }
    Ok(labels)
}

/// The observable state of one registered tray item.
struct ItemState {
    /// The `Title` property.
    title: String,
    /// The `ToolTip` property's title: the GUI's fleet status.
    tooltip_title: String,
    /// The `ToolTip` property's description.
    tooltip_description: String,
    /// The `IconName` property.
    icon_name: String,
    /// How many pixmaps the `IconPixmap` property carries.
    icon_entries: usize,
    /// The `Menu` property: the dbusmenu's object path.
    menu_path: String,
    /// Every label in the tray menu.
    labels: Vec<String>,
}

/// Reads every property of the registered tray item.
async fn read_item_state(
    connection: &zbus::Connection,
    item_bus_name: &str,
) -> Result<ItemState, String> {
    let item = zbus::Proxy::new(connection, item_bus_name, ITEM_PATH, ITEM_INTERFACE)
        .await
        .map_err(|err| format!("cannot reach the tray item at {ITEM_PATH}: {err}"))?;

    let title: String = item
        .get_property("Title")
        .await
        .map_err(|err| format!("cannot read the Title property: {err}"))?;
    let icon_name: String = item
        .get_property("IconName")
        .await
        .map_err(|err| format!("cannot read the IconName property: {err}"))?;
    let tooltip = read_tooltip(
        &item
            .get_property::<OwnedValue>("ToolTip")
            .await
            .map_err(|err| format!("cannot read the ToolTip property: {err}"))?,
    )?;
    let icon_pixmap = item
        .get_property::<OwnedValue>("IconPixmap")
        .await
        .map_err(|err| format!("cannot read the IconPixmap property: {err}"))?;
    let menu_path = owned_as_text(
        &item
            .get_property::<OwnedValue>("Menu")
            .await
            .map_err(|err| format!("cannot read the Menu property: {err}"))?,
    )
    .unwrap_or_default();

    let icon_entries = match Value::from(icon_pixmap) {
        Value::Array(array) => array.len(),
        _ => 0,
    };

    let labels = read_menu_labels(connection, item_bus_name, &menu_path).await?;

    Ok(ItemState {
        title,
        tooltip_title: tooltip.title,
        tooltip_description: tooltip.description,
        icon_name,
        icon_entries,
        menu_path,
        labels,
    })
}

/// Runs the `with-host` pass: the GUI must find a tray host.
async fn run_with_host(args: &Args) -> Result<(), String> {
    if let Some(owner) = watcher_owner().await? {
        return Err(format!(
            "{WATCHER_NAME} is already owned by {owner}; this pass needs to own it"
        ));
    }

    let watcher = Watcher::default();
    let items = Arc::clone(&watcher.items);
    let connection = zbus::connection::Builder::session()
        .map_err(|err| format!("there is no D-Bus session bus to talk to: {err}"))?
        .serve_at(WATCHER_PATH, watcher)
        .map_err(|err| format!("cannot serve {WATCHER_NAME}: {err}"))?
        .name(WATCHER_NAME)
        .map_err(|err| format!("cannot request the name {WATCHER_NAME}: {err}"))?
        .build()
        .await
        .map_err(|err| {
            format!("cannot become the {WATCHER_NAME} host (is another tray host running?): {err}")
        })?;
    pass(
        "watcher-host-owned",
        format!("this helper owns {WATCHER_NAME} at {WATCHER_PATH}"),
    );

    let deadline = Instant::now() + args.timeout;
    let (mut child, mut receiver, transcript) =
        spawn_gui(&args.gui, &args.gregg, &args.config, true)?;
    let outcome = async {
        wait_for_tray_line(&mut receiver, &mut child, &transcript, deadline, true).await?;
        pass(
            "gui-reported-tray-available",
            "the GUI printed `gregg-gui: tray=available` with a tray host present",
        );

        let item_bus_name = wait_for_registered_item(&items, &transcript, deadline).await?;
        pass(
            "gui-registered-an-item",
            format!("the GUI registered {item_bus_name}"),
        );

        // The watcher's own property must report the item, so the registration
        // really went through the interface and not through some side channel.
        let watcher_proxy = zbus::Proxy::new(&connection, WATCHER_NAME, WATCHER_PATH, WATCHER_NAME)
            .await
            .map_err(|err| format!("cannot reach the watcher interface: {err}"))?;
        let listed: Vec<String> = watcher_proxy
            .get_property("RegisteredStatusNotifierItems")
            .await
            .map_err(|err| format!("cannot read RegisteredStatusNotifierItems: {err}"))?;
        if !listed.contains(&item_bus_name) {
            return Err(format!(
                "RegisteredStatusNotifierItems is {listed:?}, which does not contain {item_bus_name}"
            ));
        }
        pass(
            "watcher-lists-the-item",
            format!("RegisteredStatusNotifierItems is {listed:?}"),
        );

        // The tray item starts out carrying a placeholder tooltip and an empty
        // menu; the live fleet state only lands once the first fleet document
        // has arrived. So the properties are polled, not read once.
        let state = loop {
            let candidate = read_item_state(&connection, item_bus_name.as_str()).await?;
            // The tooltip carries the fleet's *counts*, and the counts only
            // appear once the first fleet document has arrived: that is what
            // proves the tray carries the fleet and not a placeholder.
            let tooltip_carries = candidate.tooltip_title.contains(&args.expect_status);
            let menu_carries = is_context_menu(&candidate.labels);
            if tooltip_carries && menu_carries {
                break candidate;
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "the tray never carried the live fleet state: the tooltip was {:?} \
                     (expected it to contain {:?}) and the menu labels were {:?} \
                     (expected exactly [{:?}] and nothing else); GUI output:\n{}",
                    candidate.tooltip_title,
                    args.expect_status,
                    candidate.labels,
                    QUIT_ENTRY,
                    transcript_text(&transcript)
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };

        println!("sni-host: obs Title={:?}", state.title);
        println!("sni-host: obs ToolTip.title={:?}", state.tooltip_title);
        println!(
            "sni-host: obs ToolTip.description={:?}",
            state.tooltip_description
        );
        println!("sni-host: obs IconName={:?}", state.icon_name);
        println!("sni-host: obs IconPixmap.entries={}", state.icon_entries);
        println!("sni-host: obs Menu={:?}", state.menu_path);
        println!("sni-host: obs Menu.labels={:?}", state.labels);

        if state.title.trim().is_empty() {
            return Err("the tray item has an empty Title".to_string());
        }
        if state.tooltip_title.trim().is_empty() {
            return Err("the tray item has an empty ToolTip title".to_string());
        }
        pass(
            "tray-tooltip-carries-the-fleet-status",
            format!("the tooltip is {:?}", state.tooltip_title),
        );
        // The one line is the fleet's counts and nothing else. A line that also
        // carried the host names was elided away on any fleet of any size, so
        // the tooltip must not name a host.
        if state.tooltip_title.contains(&args.host_name) {
            return Err(format!(
                "the tray's tooltip names a host: {:?} (the one line is the fleet's \
                 counts, not a list of names)",
                state.tooltip_title
            ));
        }
        pass(
            "tray-tooltip-carries-the-counts-not-the-names",
            format!(
                "the tooltip is {:?} and does not name {:?}",
                state.tooltip_title, args.host_name
            ),
        );
        if !is_context_menu(&state.labels) {
            return Err(format!(
                "the tray menu labels are {:?}; expected exactly [{:?}] and nothing else",
                state.labels, QUIT_ENTRY
            ));
        }
        pass(
            "tray-menu-is-the-context-menu",
            format!("the menu carries exactly {QUIT_ENTRY:?} and nothing else"),
        );

        // The pulldown's *placement*, asserted rather than assumed.
        //
        // The GUI reports where it put the pulldown and where it was allowed to
        // put it, so the exercise can check that the pulldown is inside the work
        // area — which is the thing that is easy to get wrong and hard to see.
        let placement = wait_for_placement(&mut receiver, &transcript, deadline).await?;
        if !placement.is_inside() {
            return Err(format!(
                "the pulldown is not inside the work area it reported: {placement:?}"
            ));
        }
        pass(
            "pulldown-is-placed-inside-the-work-area",
            format!("{placement:?}"),
        );

        if state.icon_entries == 0 && state.icon_name.trim().is_empty() {
            return Err("the tray item has neither an icon name nor an icon pixmap".to_string());
        }
        pass(
            "tray-item-has-an-icon",
            format!(
                "IconName={:?}, IconPixmap.entries={}",
                state.icon_name, state.icon_entries
            ),
        );

        if state.menu_path.trim().is_empty() || state.menu_path == "/" {
            return Err(format!(
                "the tray item's Menu property is {:?}",
                state.menu_path
            ));
        }
        pass(
            "tray-item-has-a-menu",
            format!("the menu is at {}", state.menu_path),
        );

        if let Some(status) = child
            .try_wait()
            .map_err(|err| format!("cannot poll the GUI process: {err}"))?
        {
            return Err(format!("the GUI exited ({status}) while its tray was live"));
        }
        pass(
            "gui-is-still-running",
            "the GUI is still running with a live tray",
        );

        Ok(())
    }
    .await;
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

/// Runs the `no-host` pass: the GUI must find no tray host and survive it.
async fn run_no_host(args: &Args) -> Result<(), String> {
    if let Some(owner) = watcher_owner().await? {
        return Err(format!(
            "{WATCHER_NAME} is owned by {owner}; this pass needs no tray host at all"
        ));
    }
    pass(
        "no-tray-host-present",
        format!("nobody owns {WATCHER_NAME}"),
    );

    let deadline = Instant::now() + args.timeout;
    let (mut child, mut receiver, transcript) =
        spawn_gui(&args.gui, &args.gregg, &args.config, false)?;
    let outcome = async {
        let line =
            wait_for_tray_line(&mut receiver, &mut child, &transcript, deadline, false).await?;
        let _ = wait_for_placement(&mut receiver, &transcript, deadline).await?;
        pass(
            "fallback-opened-without-panel-flag",
            "the GUI opened its only reachable surface",
        );
        pass(
            "gui-reported-tray-unavailable",
            format!("the GUI printed `{line}`"),
        );

        // The GUI must degrade to "no tray", not die: the operator still gets a
        // window. Give it a few seconds to prove it stays up.
        for _ in 0..15 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if let Some(status) = child
                .try_wait()
                .map_err(|err| format!("cannot poll the GUI process: {err}"))?
            {
                return Err(format!(
                    "the GUI exited ({status}) instead of running without a tray; \
                     its output was:\n{}",
                    transcript_text(&transcript)
                ));
            }
        }
        pass(
            "gui-survives-without-a-tray",
            "the GUI is still running three seconds after reporting `tray=unavailable`",
        );

        Ok(())
    }
    .await;
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

/// An owned watcher is not itself a registered tray host.
async fn run_watcher_lifecycle(args: &Args) -> Result<(), String> {
    if watcher_owner().await?.is_some() {
        return Err("watcher already owned".into());
    }
    let watcher = Watcher::default();
    watcher.registered.store(false, Ordering::Release);
    let registered = Arc::clone(&watcher.registered);
    let items = Arc::clone(&watcher.items);
    let probe_calls = Arc::clone(&watcher.probe_calls);
    let fail_probe = Arc::clone(&watcher.fail_probe);
    let connection = zbus::connection::Builder::session()
        .map_err(|e| e.to_string())?
        .serve_at(WATCHER_PATH, watcher)
        .map_err(|e| e.to_string())?
        .name(WATCHER_NAME)
        .map_err(|e| e.to_string())?
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + args.timeout;
    let (mut child, mut receiver, transcript) =
        spawn_gui(&args.gui, &args.gregg, &args.config, false)?;
    let outcome = async {
        wait_for_tray_line(&mut receiver, &mut child, &transcript, deadline, false).await?;
        let _ = wait_for_placement(&mut receiver, &transcript, deadline).await?;
        if !items.lock().expect("items").is_empty() {
            return Err("registered to watcher without host".into());
        }
        pass(
            "watcher-only-fallback",
            "watcher name owned; registered host false; fallback visible",
        );
        let probe_sender = probe_calls
            .lock()
            .expect("probe calls")
            .first()
            .map(|(sender, _, _)| sender.clone())
            .ok_or("initial tray query did not reach the watcher")?;
        let mut previous_item = None;
        for cycle in 0..2 {
            let begin = probe_calls.lock().expect("probe calls").len();
            registered.store(true, Ordering::Release);
            wait_for_tray_line(&mut receiver, &mut child, &transcript, deadline, true).await?;
            let item = wait_for_registered_item(&items, &transcript, deadline).await?;
            let proxy = zbus::Proxy::new(&connection, item.as_str(), ITEM_PATH, ITEM_INTERFACE)
                .await
                .map_err(|e| e.to_string())?;
            let _: String = proxy
                .get_property("Title")
                .await
                .map_err(|e| e.to_string())?;
            if previous_item.as_ref() == Some(&item) {
                return Err("tray reappearance reused the old native item".into());
            }
            previous_item = Some(item.clone());
            pass("actual-host-registration", format!("cycle {cycle}: {item}"));
            if !probe_calls.lock().expect("probe calls")[begin..]
                .iter()
                .any(|(sender, host, failed)| sender == &probe_sender && *host && !failed)
            {
                return Err(format!(
                    "cycle {cycle} did not reuse the initial probe connection"
                ));
            }
            let begin = probe_calls.lock().expect("probe calls").len();
            registered.store(false, Ordering::Release);
            wait_for_tray_line(&mut receiver, &mut child, &transcript, deadline, false).await?;
            items.lock().expect("items").clear();
            pass(
                "host-disappearance",
                format!("cycle {cycle}: tray unavailable"),
            );
            if !probe_calls.lock().expect("probe calls")[begin..]
                .iter()
                .any(|(sender, host, failed)| sender == &probe_sender && !*host && !failed)
            {
                return Err(format!(
                    "cycle {cycle} did not reuse the probe connection after host disappearance"
                ));
            }
        }
        pass(
            "probe-connection-reused",
            "one actual D-Bus sender for initial query and four host transitions",
        );

        let begin = probe_calls.lock().expect("probe calls").len();
        *fail_probe.lock().expect("failure selector") = Some(probe_sender.clone());
        // A property error changes the unavailable reason; the failed sender must not be reused.
        wait_for_tray_line(&mut receiver, &mut child, &transcript, deadline, false).await?;
        if !probe_calls.lock().expect("probe calls")[begin..]
            .iter()
            .any(|(sender, _, failed)| sender == &probe_sender && *failed)
        {
            return Err("injected error did not reach the reused probe connection".into());
        }
        let begin = probe_calls.lock().expect("probe calls").len();
        registered.store(true, Ordering::Release);
        wait_for_tray_line(&mut receiver, &mut child, &transcript, deadline, true).await?;
        let _ = wait_for_registered_item(&items, &transcript, deadline).await?;
        let calls = probe_calls.lock().expect("probe calls");
        if !calls[begin..]
            .iter()
            .find(|(_, host, failed)| *host && !failed)
            .is_some_and(|(sender, _, _)| sender != &probe_sender)
        {
            return Err(
                "tray did not recover using a new connection after the injected error".into(),
            );
        }
        pass(
            "probe-connection-replaced",
            "new actual D-Bus sender after watcher property error, host registered again",
        );
        Ok(())
    }
    .await;
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

/// The entry point.
#[tokio::main]
async fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(err) => {
            println!("sni-host: FAIL arguments {err}");
            std::process::exit(2);
        }
    };

    let outcome = match args.mode {
        Mode::WithHost => run_with_host(&args).await,
        Mode::NoHost => run_no_host(&args).await,
        Mode::WatcherLifecycle => run_watcher_lifecycle(&args).await,
    };

    match outcome {
        Ok(()) => {
            println!("sni-host: PASS all-checks mode={:?}", args.mode);
            std::process::exit(0);
        }
        Err(err) => {
            println!("sni-host: FAIL {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_context_menu, QUIT_ENTRY};

    #[test]
    fn context_menu_requires_exactly_the_quit_entry() {
        assert!(is_context_menu(&[QUIT_ENTRY.to_owned()]));
        assert!(!is_context_menu(&[]));
        assert!(!is_context_menu(&[
            QUIT_ENTRY.to_owned(),
            "Open Gregg".to_owned()
        ]));
        assert!(!is_context_menu(&["Quit Gregg now".to_owned()]));
        assert!(!is_context_menu(&["quit gregg".to_owned()]));
    }
}
