//! The optional Gregg desktop frontend.
//!
//! # What this is
//!
//! A second way to *look* at the fleet, never a second way to *poll* it. The
//! GUI attaches to the existing per-config client daemon over the same local
//! protocol the terminal client uses, and renders the documents that daemon
//! already publishes. A TUI window and a GUI panel therefore cost the fleet
//! exactly what one window costs.
//!
//! # The shape
//!
//! There is **one** surface: a tray pulldown. It opens from the native tray
//! menu, it is borderless and always on top, and it carries every pane the
//! old monitor window carried — the fleet summary, the host list, the
//! selected host's metrics, drives, interfaces, cron and records — plus the
//! `EggPool` plane and the forms that add, remove and edit hosts.
//!
//! The `EggPool` plane is **always on screen**: it is pinned below the
//! scrolling box, so it is shown in every view and never scrolls out of
//! reach.
//!
//! # How it is put together
//!
//! - [`model`] is a **pure projection**: one daemon document in, one view
//!   model out. Every truthfulness rule the GUI keeps — absent is absent,
//!   unpolled is not offline, selection is keyed by stable id — lives there,
//!   where it is testable without a desktop session.
//! - [`bridge`] owns the client-daemon attachment and the intents. It never
//!   touches a Slint component.
//! - [`hosts`] owns the configuration mutations, through the CLI's own
//!   library code, behind a seam a test can replace.
//! - [`placement`] owns where the panel opens and how far it may be moved.
//! - This file owns the Slint components and the wiring between them.
//!
//! # How it learns that there is work to do
//!
//! The bridge calls a notification callback whenever it publishes something,
//! and the callback schedules the update on the UI thread with
//! [`slint::invoke_from_event_loop`]. There is **no polling timer**: an idle
//! GUI redraws for no reason at all, and a redraw only ever happens because
//! something actually changed.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle, SharedString};

mod bridge;
mod hosts;
mod model;
mod placement;
mod platform;
mod state;

#[cfg(test)]
mod evidence;

use bridge::{Bridge, BridgeMessage, CronDesired, DaemonResolution, EggpoolDesired};
use hosts::{HostForm, HostMutations, HostTarget};
use model::{ConnectionState, GuiViewModel, Selection};

slint::include_modules!();

/// One measured row, as the fleet's block shows it.
///
/// A row with no reading carries a negative fraction, so its bar is empty
/// rather than full: an empty bar says "not measured", and a full one would
/// say "measured as everything".
fn fleet_row(row: &model::FleetRow) -> FleetRow {
    FleetRow {
        label: row.label.clone().into(),
        pct_text: row.pct_text.clone().into(),
        fraction: row.fraction,
    }
}

/// One host's block, as the panel draws it.
///
/// The fleet view and the detail view draw their host with the **same** Slint
/// component, and this is what puts the block into it: the detail view is the
/// fleet view's host opened up, and not a second rendering of it.
fn fleet_host(block: &model::FleetBlock, selected_id: Option<&str>) -> FleetHost {
    let rows: Vec<FleetRow> = block.rows.iter().map(fleet_row).collect();
    FleetHost {
        id: block.id.clone().into(),
        name: block.name.clone().into(),
        detail: block.detail.clone().into(),
        online: block.online,
        selected: selected_id == Some(block.id.as_str()),
        rows: slint::ModelRc::from(rows.as_slice()),
    }
}

/// A block for a host that is not selected.
///
/// The detail view has a host even when nothing is selected, and an empty
/// block is what says "there is nothing to show" rather than leaving the last
/// host's numbers on screen.
fn empty_fleet_host() -> FleetHost {
    let rows: Vec<FleetRow> = Vec::new();
    FleetHost {
        id: "".into(),
        name: "".into(),
        detail: "".into(),
        online: false,
        selected: false,
        rows: slint::ModelRc::from(rows.as_slice()),
    }
}

/// The `EggPool` plane, as a group of the panel.
///
/// The plane's four periodized measures are the values, and the service's own
/// health and last failure are the facts about them: a summary without the
/// health is a number from a service that may not be answering.
fn eggpool_section(eggpool: &model::EggpoolView) -> model::DetailSection {
    let mut rows: Vec<model::ValueRow> = eggpool
        .values
        .iter()
        .map(|(label, value)| model::ValueRow {
            label: label.clone(),
            value: value.clone(),
        })
        .collect();
    rows.push(model::ValueRow {
        label: "health".to_owned(),
        value: eggpool.health.clone(),
    });
    if let Some(error) = eggpool.error.as_ref() {
        rows.push(model::ValueRow {
            label: "error".to_owned(),
            value: error.clone(),
        });
    }
    model::DetailSection {
        heading: "EGGPOOL".to_owned(),
        rows,
    }
}

/// The Slint attribution the royalty-free Slint license requires.
///
/// Slint's royalty-free desktop license (`LicenseRef-Slint-Royalty-free-2.0`)
/// requires that an application credit Slint and point at the license and the
/// download page. A GUI that ships without that credit does not satisfy the
/// license it was built under, so the text is part of the application rather
/// than a README nobody reads.
const SLINT_ATTRIBUTION: &str = "\
Built with Slint (https://slint.dev), used under the royalty-free \
LicenseRef-Slint-Royalty-free-2.0. \
See https://slint.dev/legal/licenses/ for the license and https://slint.dev/ \
for downloads. \
Gregg is MIT licensed; see the project repository.";

/// How many scheduler records the GUI asks the daemon to publish.
const CRON_DISPLAY_HISTORY: usize = 5;

/// How many times the pulldown's placement is retried.
///
/// The work area is read from the pulldown's native window, and the native
/// window is created by the event loop. A handful of ticks is enough for the
/// loop to resume it, and the bound keeps a window that never appears from
/// turning into an endless retry.
const PLACEMENT_ATTEMPTS: u8 = 20;

/// The gap between two placement attempts.
const PLACEMENT_RETRY: Duration = Duration::from_millis(16);

/// What the panel is showing.
///
/// The Slint side has its own `PanelMode`; this is the Rust side's copy of
/// the same thing, and the two are kept in step by [`push_view`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ViewMode {
    /// The fleet: one row per host, with its bars.
    #[default]
    Fleet,
    /// The selected host's detail: its metrics, its drives, its interfaces
    /// and its scheduler.
    Detail,
    /// The form that adds a host.
    AddHost,
    /// The form that edits one host.
    EditHost,
}

impl ViewMode {
    /// Whether this view is one of the two the operator looks at.
    fn is_panel(&self) -> bool {
        matches!(self, Self::Fleet | Self::Detail)
    }

    /// The other view: the fleet, or the selected host's detail.
    ///
    /// A form is not one of the two, and it does not toggle: the form is
    /// left alone until it is submitted or abandoned.
    fn toggled(&self) -> Self {
        match self {
            Self::Fleet => Self::Detail,
            Self::Detail => Self::Fleet,
            other => *other,
        }
    }
}

/// The GUI's own state.
///
/// It lives behind a mutex rather than a `RefCell` because the bridge's
/// notification callback captures it and runs on the bridge's thread, even
/// though the state itself is only ever *read* on the UI thread.
struct UiState {
    /// The last document the daemon published.
    snapshot: Option<Box<gregg::clientd::snapshot::FrontendSnapshot>>,
    /// The last generation applied, so a stale document is never applied.
    generation: u64,
    /// Which host is selected, by stable id.
    selection: Selection,
    /// The connection state.
    connection: ConnectionState,
    /// Whether the `EggPool` plane is open.
    ///
    /// It is **open by default**: the plane is always shown, and the
    /// operator's link turns it off and on again.
    eggpool_visible: bool,
    /// The health the tray icon is currently showing, so it is only redrawn
    /// when the health actually changes.
    tray_health: Option<TrayHealth>,
    /// Whether the panel is on screen.
    panel_visible: bool,
    panel_epoch: u64,
    /// Where the operator last put the panel, relative to the display's
    /// anchor corner.
    ///
    /// This is what is remembered across restarts, and it is *relative*
    /// because a place on one display is not a place on another: a pulldown
    /// that remembers an absolute position opens in the wrong place — on
    /// screen, the right size, and nowhere near the tray — as soon as the
    /// operator moves to a display of another size.
    panel_offset: Option<placement::Offset>,
    activation_anchor: Option<placement::ActivationAnchor>,
    /// Where the GUI asked for the panel to be, in logical pixels.
    ///
    /// This is the position the GUI *requested*, never the one the window
    /// reports back. In another application's full-screen space the window
    /// is drawn lower than it was asked to be, and a placement that carried
    /// that shift would walk the pulldown down the screen a little further
    /// every time it was opened.
    panel_position: Option<(f32, f32)>,
    /// What the panel is showing.
    view_mode: ViewMode,
    /// The host-management form's state.
    form: HostForm,
    /// What the last action said.
    panel_message: String,
    /// Whether the last action failed.
    panel_message_is_error: bool,
    /// Whether the attribution block is open.
    ///
    /// The attribution is a pulldown property, but whether it is showing is
    /// the state's own: the height calculation must answer for the block
    /// before the pulldown has been built and without asking the component
    /// what it is showing.
    about_visible: bool,
    /// Whether this desktop has a tray, as the last probe found.
    ///
    /// The probe runs off the UI thread, so its answer is kept here rather
    /// than asked for at the moment it is needed: a dismissal must not
    /// freeze the pulldown while the session bus is asked.
    tray_support: platform::TraySupport,
}

impl Default for UiState {
    /// The GUI's own starting state.
    ///
    /// The `EggPool` plane is **open**: the plane is always shown, and it is
    /// shown from the first frame. A derived `Default` would leave it closed,
    /// which would make "always shown" true only after a click.
    fn default() -> Self {
        Self {
            snapshot: None,
            generation: 0,
            selection: Selection::default(),
            connection: ConnectionState::default(),
            eggpool_visible: true,
            tray_health: None,
            panel_visible: false,
            panel_epoch: 0,
            panel_offset: None,
            activation_anchor: None,
            panel_position: None,
            view_mode: ViewMode::default(),
            form: HostForm::default(),
            panel_message: String::new(),
            panel_message_is_error: false,
            about_visible: false,
            tray_support: platform::TraySupport::default(),
        }
    }
}

impl UiState {
    /// Move the panel by the operator's drag, and remember where it went.
    ///
    /// `base` is where the GUI **asked** for the window to be — never where
    /// the window reports itself to be. In another application's full-screen
    /// space macOS draws the window 26 points lower than it was asked to be,
    /// and a placement measured from the window's own report would carry
    /// that shift into the memory: the pulldown would open a little lower
    /// every time and never come back.
    ///
    /// What is remembered is an **offset** against the display's anchor
    /// corner, so the placement means the same thing on a display of another
    /// size.
    fn drag_panel(
        &mut self,
        base: (f32, f32),
        delta: (f32, f32),
        size: (f32, f32),
        area: Option<&placement::WorkArea>,
    ) -> (f32, f32) {
        let desired = (base.0 + delta.0, base.1 + delta.1);
        let (x, y) = area.map_or(desired, |area| area.clamp(desired, size));
        self.panel_position = Some((x, y));
        if let Some(area) = area {
            self.panel_offset =
                Some(area.offset_of((x, y), size, placement::Anchor::for_platform()));
        }
        (x, y)
    }
}

/// The parsed command line.
struct Options {
    /// The `gregg` client executable to launch, if the operator named one.
    gregg: Option<PathBuf>,
    /// The configuration file.
    config: PathBuf,
    /// Whether the panel opens at startup instead of waiting for the tray.
    panel: bool,
}

fn parse_options() -> Result<Option<Options>, String> {
    let mut gregg: Option<PathBuf> = None;
    let mut config: Option<PathBuf> = None;
    let mut panel = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--gregg" => {
                let value = args.next().ok_or("--gregg needs a path")?;
                gregg = Some(PathBuf::from(value));
            }
            "--config" => {
                let value = args.next().ok_or("--config needs a path")?;
                config = Some(PathBuf::from(value));
            }
            "--panel" => {
                panel = true;
            }
            "--help" | "-h" => {
                println!("{}", usage());
                return Ok(None);
            }
            other => return Err(format!("unrecognized argument: {other}")),
        }
    }
    Ok(Some(Options {
        gregg,
        config: config.unwrap_or_else(gregg::config::Config::default_path),
        panel,
    }))
}

/// The usage text.
fn usage() -> String {
    "gregg-gui — the optional Gregg desktop frontend\n\
     \n\
     Usage: gregg-gui [--config <path>] [--gregg <path>] [--panel]\n\
     \n\
       --config <path>  the configuration file to read\n\
       --gregg <path>   the `gregg` client executable to launch as the client daemon\n\
       --panel          open the panel at startup instead of waiting for the tray\n\
       --help           print this message\n\
     \n\
     The GUI is a frontend: it attaches to the per-config client daemon and\n\
     renders what that daemon already polls. It never polls the fleet itself.\n\
     \n\
     The GUI is a tray pulldown: clicking the tray's icon opens the pulldown,\n\
     and the pulldown carries the fleet, the metrics and the forms that add,\n\
     remove and edit hosts. Click the tray's icon again, or press Esc, to\n\
     dismiss it."
        .to_owned()
}

/// The current wall clock, in Unix milliseconds.
fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// A small procedural tray icon, in the fleet's health colour.
///
/// No binary asset is committed: an image file in the repository is a thing
/// that can go stale, and a tray icon is a circle.
///
/// The colour is **light** on purpose. A menu bar is dark on both macOS's
/// dark appearance and on most Linux desktops, and a dark icon on a dark bar
/// is invisible — which is exactly how a tray icon that "works" can still
/// leave the operator with no tray entry at all.
fn tray_icon(health: TrayHealth) -> slint::Image {
    const SIZE: u32 = 32;
    let (red, green, blue) = health.rgb();
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(SIZE, SIZE);
    let stride = SIZE as usize * 4;
    {
        let pixels = buffer.make_mut_bytes();
        let center = (SIZE as f32 - 1.0) / 2.0;
        let radius = SIZE as f32 * 0.42;
        for y in 0..SIZE as usize {
            for x in 0..SIZE as usize {
                let dx = x as f32 - center;
                let dy = y as f32 - center;
                let distance = (dx * dx + dy * dy).sqrt();
                // A soft edge, so the icon does not look like a jagged blob at
                // the small sizes a tray uses.
                let alpha = ((radius - distance).max(0.0) * 255.0).min(255.0) as u8;
                let offset = y * stride + x * 4;
                pixels[offset] = red;
                pixels[offset + 1] = green;
                pixels[offset + 2] = blue;
                pixels[offset + 3] = alpha;
            }
        }
    }
    slint::Image::from_rgba8(buffer)
}

/// The fleet's health, as the tray shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayHealth {
    /// Every host answered.
    Healthy,
    /// Some host has not been polled yet.
    Pending,
    /// Some host's last poll failed.
    Offline,
}

impl TrayHealth {
    /// The icon colour.
    fn rgb(self) -> (u8, u8, u8) {
        match self {
            // Light green, light amber, light red: all of them read against a
            // dark menu bar.
            Self::Healthy => (0x6e, 0xd1, 0x6e),
            Self::Pending => (0xf2, 0xc0, 0x6e),
            Self::Offline => (0xf2, 0x7b, 0x6e),
        }
    }
}

fn main() {
    let options = match parse_options() {
        Ok(Some(options)) => options,
        Ok(None) => return,
        Err(error) => {
            eprintln!("gregg-gui: {error}\n\n{}", usage());
            std::process::exit(2);
        }
    };

    // The desktop's own rules are installed before anything else is created.
    //
    // On macOS this makes the application a menu-bar-only application, and
    // that has to happen before the pulldown's window exists: a Dock
    // application's window can never reach another application's full-screen
    // space, and a window's right to reach it is fixed when the window is
    // created.
    if let Err(reason) = platform::install_backend() {
        eprintln!("gregg-gui: {reason}");
        std::process::exit(2);
    }

    // The desktop is asked about its system tray before anything else: the
    // answer decides what closing the panel means, and it is reported on one
    // machine-readable line.
    #[cfg(target_os = "linux")]
    let tray_probe = platform::TrayProbeWorker::new();
    #[cfg(target_os = "linux")]
    let tray_support = tray_probe.initial_support();
    #[cfg(not(target_os = "linux"))]
    let tray_support = platform::tray_support();
    println!("{}", platform::tray_status_line(&tray_support));

    // The GUI is not a Gregg client, so it names the executable it launches.
    // A missing or unusable helper is an actionable diagnostic, never a
    // silent fallback to launching the GUI itself.
    let frontend_exe = match bridge::frontend_executable() {
        Ok(path) => path,
        Err(reason) => {
            eprintln!("gregg-gui: {reason}");
            std::process::exit(2);
        }
    };
    let daemon = match bridge::resolve_daemon(options.gregg.as_deref(), &frontend_exe) {
        DaemonResolution::Selected(daemon) => daemon,
        DaemonResolution::Missing(reason) => {
            eprintln!("gregg-gui: {reason}");
            std::process::exit(2);
        }
    };

    // Where the operator left the pulldown is remembered across restarts: it
    // is read from a small file beside the configuration. What is remembered
    // is the placement *relative to the display's anchor corner*, so it still
    // means the same thing on a display of another size.
    let geometry_path = state::path_for(&options.config);
    let geometry = state::load(&geometry_path);

    let state: Arc<Mutex<UiState>> = Arc::new(Mutex::new(UiState {
        connection: ConnectionState::Connecting,
        panel_offset: geometry.offset,
        tray_support: tray_support.clone(),
        ..UiState::default()
    }));

    // The configuration mutations go through the CLI's own library code, so
    // the panel inherits its endpoint grammar, its lock and its atomic
    // write. The seam is behind a trait so a test can replace it.
    let manager: Arc<dyn HostMutations + Send + Sync> =
        Arc::new(hosts::ConfigMutations::new(options.config.clone()));

    // The bridge needs a callback it can call from its own thread. The
    // callback only *schedules* work on the UI thread; it never touches a
    // component itself, because Slint components are not `Send`.
    // The bridge is created with the notification callback, and the callback
    // needs the bridge, so the handle is published through a cell the
    // callback can read once the bridge exists.
    let bridge_slot: Arc<OnceLock<Arc<Bridge>>> = Arc::new(OnceLock::new());
    let notify_state = Arc::clone(&state);
    // The pulldown does not exist until the operator opens it, so the
    // notification path reads its handle from a slot rather than holding one.
    let notify_panel: Arc<Mutex<Option<slint::Weak<Pulldown>>>> = Arc::new(Mutex::new(None));
    let tray_slot: Arc<Mutex<slint::Weak<TrayIcon>>> = Arc::new(Mutex::new(slint::Weak::default()));
    let notify_tray = Arc::clone(&tray_slot);
    let notify_slot = Arc::clone(&bridge_slot);
    let notify_panel_slot = Arc::clone(&notify_panel);
    let notify = Arc::new(move || {
        let state = Arc::clone(&notify_state);
        let panel_slot = Arc::clone(&notify_panel_slot);
        let tray_slot = Arc::clone(&notify_tray);
        let slot = Arc::clone(&notify_slot);
        // `invoke_from_event_loop` fails when the event loop is not running
        // yet. The message stays queued in the bridge, and the first drain
        // after the loop starts picks it up, so nothing is lost.
        let _ = slint::invoke_from_event_loop(move || {
            let Some(bridge) = slot.get() else {
                return;
            };
            let panel = panel_slot.lock().ok().and_then(|slot| slot.clone());
            let tray = tray_slot.lock().expect("tray slot").clone();
            apply_pending(bridge, &state, panel.as_ref(), &tray);
        });
    });

    let bridge = Arc::new(Bridge::spawn(options.config.clone(), daemon, notify));
    let _ = bridge_slot.set(Arc::clone(&bridge));

    // Everything the pulldown's own callbacks need, in one place: the panel
    // is built on demand, so its wiring cannot be registered at start-up.
    let context = PanelContext {
        state: Arc::clone(&state),
        bridge: Arc::clone(&bridge),
        manager: Arc::clone(&manager),
        geometry_path: geometry_path.clone(),
    };

    let host = PulldownHost {
        context: context.clone(),
        slot: Arc::clone(&notify_panel),
    };
    if tray_support == platform::TraySupport::Available {
        install_tray(&host, &tray_slot);
    }

    // A desktop with no tray service still needs a usable surface, and a
    // process the operator can always quit. The panel is shown either way:
    // with a tray it is opened from the tray, and without one it is the only
    // control surface there is.
    //
    // `--panel` opens it whatever the desktop has: an operator who launches
    // the GUI that way wants to see it, and the native exercises need a
    // panel on screen to prove the windowing works on that platform.
    //
    // The first open waits for the event loop. The pulldown's placement is
    // read from the display its *native* window is on, and the native window
    // does not exist until the event loop has resumed it — so an open before
    // the loop starts is a panel the window manager places by guesswork, and
    // it lands under the menu bar.
    if options.panel || tray_support != platform::TraySupport::Available {
        let host = PulldownHost {
            context: context.clone(),
            slot: Arc::clone(&notify_panel),
        };
        slint::Timer::single_shot(Duration::ZERO, move || {
            host.open();
        });
    }

    // Linux tray hosts can appear and disappear during the process lifetime.
    // A single in-flight bounded probe refreshes the current panel generation.
    #[cfg(target_os = "linux")]
    let _tray_watch = {
        let timer = slint::Timer::default();
        let probe_in_flight = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let host = PulldownHost {
            context: context.clone(),
            slot: Arc::clone(&notify_panel),
        };
        let tray_slot = Arc::clone(&tray_slot);
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(5),
            move || {
                if probe_in_flight.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    return;
                }
                let in_flight = Arc::clone(&probe_in_flight);
                let host = host.clone();
                let tray_slot = Arc::clone(&tray_slot);
                tray_probe.request(move |support| {
                    let _ = slint::invoke_from_event_loop(move || {
                        let (changed, show_fallback) = {
                            let mut state = host.context.state.lock().expect("state lock");
                            let changed = state.tray_support != support;
                            state.tray_support = support.clone();
                            (
                                changed,
                                changed
                                    && !state.panel_visible
                                    && support != platform::TraySupport::Available,
                            )
                        };
                        if changed {
                            println!("{}", platform::tray_status_line(&support));
                            if let Some(panel) = host
                                .slot
                                .lock()
                                .expect("panel slot")
                                .as_ref()
                                .and_then(slint::Weak::upgrade)
                            {
                                panel
                                    .set_tray_warning(platform::tray_warning_text(&support).into());
                            }
                            if support == platform::TraySupport::Available {
                                install_tray(&host, &tray_slot);
                            } else {
                                remove_tray(&tray_slot);
                            }
                            if show_fallback {
                                host.open();
                            }
                        }
                        in_flight.store(false, std::sync::atomic::Ordering::Release);
                    });
                });
            },
        );
        timer
    };

    // A pre-loop notification may have failed. Since the mailbox coalesces
    // until drained, explicitly consume it once after all UI slots exist.
    {
        let bridge = Arc::clone(&bridge);
        let state = Arc::clone(&state);
        let panel_slot = Arc::clone(&notify_panel);
        let tray_slot = Arc::clone(&tray_slot);
        slint::Timer::single_shot(Duration::ZERO, move || {
            let panel = panel_slot.lock().ok().and_then(|slot| slot.clone());
            let tray = tray_slot.lock().expect("tray slot").clone();
            apply_pending(&bridge, &state, panel.as_ref(), &tray);
        });
    }

    // `run_event_loop_until_quit` rather than `run_event_loop`: closing the
    // panel must **hide** it and leave the tray and the observation running,
    // and the daemon must keep polling. Slint's own close handling hides the
    // window on a close request, and an event loop that quits when its last
    // window closes would turn that into "the GUI exited". Quit is the only
    // thing that ends the GUI.
    if let Err(error) = slint::run_event_loop_until_quit() {
        eprintln!("gregg-gui: the event loop ended with an error: {error}");
    }

    // The pulldown is dropped here, while the platform is still alive: a
    // thread's own storage is emptied after `main` returns, which is too
    // late for a component that belongs to the platform.
    PANEL.with(|panel| panel.borrow_mut().take());
    remove_tray(&tray_slot);
}

thread_local! {
    /// The pulldown, once it has been built.
    ///
    /// It lives in the UI thread's own storage because a Slint component is
    /// not `Send`, and it is reached through the thread's storage rather than
    /// captured by the closures that need it.
    static PANEL: RefCell<Option<Pulldown>> = const { RefCell::new(None) };
    static TRAY: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
}

/// Build the pulldown if it does not exist yet, and run `action` with it.
///
/// The panel is built on demand, so this is where it is built: a window costs
/// about thirty megabytes of resident set before it draws anything — twelve of
/// physical footprint, which is what the machine really pays — and a background
/// GUI that the operator has not opened yet should not be paying for it.
///
/// The panel lives in the UI thread's own storage because a Slint component is
/// not `Send`, and Slint's own `show()` keeps the component alive only while
/// the window is visible — so the thread's storage is what keeps the pulldown
/// from being built and thrown away on every open.
fn with_or_create_panel(
    context: &PanelContext,
    slot: &Arc<Mutex<Option<slint::Weak<Pulldown>>>>,
    action: impl FnOnce(&Pulldown),
) {
    PANEL.with(|panel_slot| {
        let mut panel_slot = panel_slot.borrow_mut();
        if panel_slot.is_none() {
            let panel = create_panel(context, slot);
            *slot.lock().expect("the panel slot lock") = Some(panel.as_weak());
            *panel_slot = Some(panel);
        }
        action(panel_slot.as_ref().expect("the pulldown"));
    });
}

/// Everything the pulldown's own callbacks need.
///
/// The pulldown is **created when the operator first opens it**, so its
/// callbacks cannot be registered at start-up: they are registered when the
/// component is built, and this is what they need then.
#[derive(Clone)]
struct PanelContext {
    /// The UI's own state.
    state: Arc<Mutex<UiState>>,
    /// The client daemon's bridge.
    bridge: Arc<Bridge>,
    /// The configuration mutations, through the CLI's own code.
    manager: Arc<dyn HostMutations + Send + Sync>,
    /// Where the operator left the pulldown.
    geometry_path: PathBuf,
}

/// The pulldown's own lifecycle: what it is built from, and where its
/// handle is published.
///
/// The pulldown is built on demand and kept in the UI thread's own storage,
/// so everything that opens it needs a way to reach that storage. This is
/// that way.
#[derive(Clone)]
struct PulldownHost {
    /// Everything the pulldown's own callbacks need.
    context: PanelContext,
    /// Where the pulldown's handle is published, for the notification path.
    slot: Arc<Mutex<Option<slint::Weak<Pulldown>>>>,
}

impl PulldownHost {
    /// Build the pulldown if it does not exist yet, and open it.
    fn open(&self) {
        self.context
            .state
            .lock()
            .expect("state lock")
            .activation_anchor = None;
        with_or_create_panel(&self.context, &self.slot, |panel| {
            show_pulldown(panel, self, true);
        });
    }

    /// The tray's click: open the pulldown, or close it if it is already up.
    fn toggle(&self) {
        {
            let mut state = self.context.state.lock().expect("state lock");
            if !state.panel_visible {
                state.activation_anchor = platform::tray_activation_anchor();
            }
        }
        with_or_create_panel(&self.context, &self.slot, |panel| {
            toggle_pulldown(panel, self);
        });
    }

    /// Build a new pulldown, because the old one's window cannot be shown.
    ///
    /// A window that is not on the space the operator is looking at is not on
    /// the screen at all: the click reaches the tray, the panel is built and
    /// placed, and the operator sees nothing. That is what a window whose
    /// display was removed looks like — the display is gone, the space it
    /// owned went with it, and the window is left in a space that no longer
    /// exists. The window cannot be moved out of it, so the only way out is
    /// a **new** window: the component is dropped, and the one that replaces
    /// it brings a native window of its own, created in the space the
    /// operator is looking at.
    fn rebuild(&self) {
        let context = self.context.clone();
        let slot = Arc::clone(&self.slot);
        let host = self.clone();
        let epoch = context.state.lock().expect("state lock").panel_epoch;
        // The rebuild runs on the next tick: the pulldown is held in a cell,
        // and the cell cannot be taken while the callback that is opening it
        // still holds it.
        slint::Timer::single_shot(Duration::ZERO, move || {
            {
                let mut state = context.state.lock().expect("state lock");
                if !panel_epoch_is_current(&state, epoch) {
                    return;
                }
                state.panel_visible = false;
                state.activation_anchor = None;
            }
            // The stranded window is hidden first. A visible window keeps its
            // own component alive, and the component is what owns the native
            // window — so a component that is only dropped is not destroyed,
            // and the replacement would be the very same window.
            PANEL.with(|cached| {
                if let Some(panel) = cached.borrow().as_ref() {
                    let _ = panel.window().hide();
                }
            });
            let stranded = PANEL.with(|cached| cached.borrow_mut().take());
            drop(stranded);
            with_or_create_panel(&context, &slot, |panel| {
                // The replacement is not recovered a second time: a window
                // that is stranded again is a window the desktop cannot
                // show, and a rebuild that repeats is a loop.
                show_pulldown(panel, &host, false);
            });
        });
    }

    /// Rebuild the pulldown if its window is not where the operator is
    /// looking.
    ///
    /// The check is the desktop's own answer, asked on the UI thread: a
    /// window that is not on the active space is not on the screen, and the
    /// operator's only way back to the panel is a new window.
    fn recover_if_stranded(&self, panel: &Pulldown, may_recover: bool) {
        let title = panel.get_window_title().as_str().to_owned();
        let on_active_space = platform::overlay_is_on_the_active_space(&title);
        match after_open(may_recover, on_active_space) {
            AfterOpen::Settled => {}
            AfterOpen::Rebuild => {
                eprintln!(
                    "gregg-gui: the pulldown's window is not on the space the operator is looking at; building a new one"
                );
                self.rebuild();
            }
        }
    }
}

fn install_tray(host: &PulldownHost, slot: &Arc<Mutex<slint::Weak<TrayIcon>>>) {
    let tray = TrayIcon::new().expect("tray component");
    tray.set_native_menu(platform::native_tray_menu());
    let callback_host = host.clone();
    tray.on_tray_clicked(move || callback_host.toggle());
    tray.on_quit_requested(|| {
        let _ = slint::quit_event_loop();
    });
    let mut state = host.context.state.lock().expect("state lock");
    state.tray_health = None;
    update_tray(&mut state, &tray);
    drop(state);
    *slot.lock().expect("tray slot") = tray.as_weak();
    TRAY.with(|current| *current.borrow_mut() = Some(tray));
}

fn remove_tray(slot: &Arc<Mutex<slint::Weak<TrayIcon>>>) {
    *slot.lock().expect("tray slot") = slint::Weak::default();
    TRAY.with(|tray| tray.borrow_mut().take());
}

/// What the GUI does once the pulldown has been opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterOpen {
    /// The window is where the operator is looking: nothing to do.
    Settled,
    /// The window is stranded: build a new one.
    Rebuild,
}

/// The decision, as a pure function of what the desktop reported.
///
/// `on_active_space` is the desktop's own answer, and it is the whole
/// question: a window that is not on the active space is not on the screen
/// at all, so the operator clicks the tray, the panel is built and placed,
/// and nothing appears.
///
/// `may_recover` says whether this open is allowed to recover at all. The
/// rebuild's own open is not: a window that is stranded twice is a window
/// the desktop cannot show, and a rebuild that repeats is a loop.
fn after_open(may_recover: bool, on_active_space: bool) -> AfterOpen {
    if !may_recover || on_active_space {
        AfterOpen::Settled
    } else {
        AfterOpen::Rebuild
    }
}

/// Build the pulldown and register its callbacks.
///
/// The panel is created on demand, so this is where its own wiring lives.
/// Everything it needs is in the context, and the context is `Clone`, so the
/// caller keeps one.
fn create_panel(ctx: &PanelContext, slot: &Arc<Mutex<Option<slint::Weak<Pulldown>>>>) -> Pulldown {
    let panel = Pulldown::new().expect("the panel component is constructible");
    panel.set_transparent_window(platform::transparent_window());
    panel.set_pointer_at_top(matches!(
        placement::Anchor::for_platform(),
        placement::Anchor::TopRight
    ));
    panel.set_tray_warning(
        platform::tray_warning_text(&ctx.state.lock().expect("state lock").tray_support).into(),
    );

    let state = Arc::clone(&ctx.state);
    let bridge = Arc::clone(&ctx.bridge);
    let manager = Arc::clone(&ctx.manager);
    let geometry_path = ctx.geometry_path.clone();

    // The callbacks run on the UI thread, so the state is taken behind its
    // mutex rather than through a `RefCell` borrow that could conflict with
    // the scheduled update.
    let callback_bridge = Arc::clone(&bridge);
    panel.on_refresh_requested(move || {
        callback_bridge.request_reload();
    });

    panel.on_quit_requested(move || {
        let _ = slint::quit_event_loop();
    });

    // Closing the panel hides it, and the tray brings it back. That is only
    // true while the desktop has a tray: without one, hiding the panel
    // would leave the operator with no way back to the GUI and no way to
    // quit it, so the GUI ends instead.
    //
    // The answer is the one the last probe found, and the probe runs every
    // time the panel is opened: a tray host can start after the desktop
    // session is up — Slint retries the registration whenever the icon is
    // set again — and a GUI that decided at startup would keep quitting
    // the panel on a desktop that has a tray by now.
    let callback_state = Arc::clone(&state);
    let callback_bridge = Arc::clone(&bridge);
    panel.window().on_close_requested(move || {
        let Ok(mut guard) = callback_state.lock() else {
            return slint::CloseRequestResponse::HideWindow;
        };
        match platform::close_action(&guard.tray_support) {
            platform::CloseAction::HideToTray => {
                dismiss_state(&mut guard);
                release_panel_intents(&callback_bridge);
                drop(guard);
                slint::CloseRequestResponse::HideWindow
            }
            platform::CloseAction::Quit => {
                eprintln!(
                    "gregg-gui: close with tray=unavailable -> quitting ({})",
                    platform::tray_reason(&guard.tray_support)
                );
                drop(guard);
                let _ = slint::quit_event_loop();
                slint::CloseRequestResponse::KeepWindowShown
            }
        }
    });

    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    let callback_bridge = Arc::clone(&bridge);
    panel.on_host_selected(move |id| {
        let mut state = callback_state.lock().expect("state lock");
        state.selection.selected_id = Some(id.to_string());
        // Changing host closes the open cron job: the retained records belong
        // to a job of the *previous* host, and the intent for it must be
        // released so the daemon stops transmitting them.
        release_cron_intent(&mut state, &callback_bridge);
        // The selection is local state: the fleet highlight and the detail
        // block change now, not when the next daemon document arrives.
        render_panel(&mut state, Some(&callback_panel));
    });

    // The two views. The fleet is a list of hosts and their bars; the detail
    // is the selected host's own numbers. The control toggles between them,
    // and it is the *selected* host whose detail it is.
    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    let callback_bridge = Arc::clone(&bridge);
    panel.on_view_toggled(move || {
        let Ok(mut state) = callback_state.lock() else {
            return;
        };
        state.view_mode = state.view_mode.toggled();
        if state.view_mode == ViewMode::Fleet {
            release_cron_intent(&mut state, &callback_bridge);
        }
        push_view(&mut state, &callback_panel);
    });

    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    let callback_bridge = Arc::clone(&bridge);
    panel.on_job_selected(move |job| {
        let mut state = callback_state.lock().expect("state lock");
        let Some(selected) = state.selection.selected_id.clone() else {
            return;
        };
        let job = job.to_string();
        state.selection.cron_job = Some((selected.clone(), job.clone()));
        // The cron intent is published for the *open* job only. A closed
        // view releases it, so a retained record nobody is looking at stops
        // being transmitted.
        callback_bridge.set_cron_intent(Some(CronDesired {
            system_id: selected,
            job,
            display_history: CRON_DISPLAY_HISTORY,
        }));
        // The selected job is marked now; the records follow from the daemon.
        render_panel(&mut state, Some(&callback_panel));
    });

    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    let callback_bridge = Arc::clone(&bridge);
    panel.on_eggpool_toggled(move || {
        let mut state = callback_state.lock().expect("state lock");
        state.eggpool_visible = !state.eggpool_visible;
        // The `EggPool` intent governs what the daemon *transmits*, never what
        // it fetches, so a released intent costs the fleet nothing.
        if state.eggpool_visible {
            callback_bridge.set_eggpool_intent(Some(EggpoolDesired {
                active: true,
                period: gregg::eggpool::EggpoolPeriod::Hour,
                refresh: false,
            }));
        } else {
            callback_bridge.set_eggpool_intent(None);
        }
        // The plane is shown or hidden from the state now: hiding it must not
        // leave a gap, and resizing waits for nobody.
        render_panel(&mut state, Some(&callback_panel));
    });

    let callback_state = Arc::clone(&state);
    let about_panel = panel.as_weak();
    panel.on_about_requested(move || {
        let Ok(mut state) = callback_state.lock() else {
            return;
        };
        state.about_visible = true;
        if let Some(panel) = about_panel.upgrade() {
            panel.set_about_text(SLINT_ATTRIBUTION.into());
        }
        // The attribution takes a row of its own in the panel's height, so
        // the panel is resized now rather than waiting for a daemon
        // round-trip that may never come.
        render_panel(&mut state, Some(&about_panel));
    });

    // ------------------------------------------------------- host management
    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    let callback_bridge = Arc::clone(&bridge);
    panel.on_add_host_requested(move || {
        let Ok(mut state) = callback_state.lock() else {
            return;
        };
        release_cron_intent(&mut state, &callback_bridge);
        state.view_mode = ViewMode::AddHost;
        state.form = HostForm::adding();
        state.panel_message.clear();
        state.panel_message_is_error = false;
        push_view(&mut state, &callback_panel);
    });

    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    let callback_bridge = Arc::clone(&bridge);
    panel.on_edit_host_requested(move |id| {
        let Ok(mut state) = callback_state.lock() else {
            return;
        };
        let Some(target) = host_target(&state, id.as_str()) else {
            state.panel_message = format!("{id} is no longer configured");
            state.panel_message_is_error = true;
            push_view(&mut state, &callback_panel);
            return;
        };
        release_cron_intent(&mut state, &callback_bridge);
        state.view_mode = ViewMode::EditHost;
        state.form = HostForm::editing(target);
        state.panel_message.clear();
        state.panel_message_is_error = false;
        push_view(&mut state, &callback_panel);
    });

    let callback_state = Arc::clone(&state);
    let callback_manager = Arc::clone(&manager);
    let callback_bridge = Arc::clone(&bridge);
    let callback_panel = panel.as_weak();
    panel.on_remove_host_requested(move |id| {
        let Ok(mut state) = callback_state.lock() else {
            return;
        };
        let Some(target) = host_target(&state, id.as_str()) else {
            state.panel_message = format!("{id} is no longer configured");
            state.panel_message_is_error = true;
            push_view(&mut state, &callback_panel);
            return;
        };
        apply_mutation(
            &mut state,
            &callback_manager,
            &callback_bridge,
            &callback_panel,
            &hosts::HostMutation::Remove {
                endpoint: target.endpoint,
            },
        );
    });

    let callback_state = Arc::clone(&state);
    let callback_manager = Arc::clone(&manager);
    let callback_bridge = Arc::clone(&bridge);
    let callback_panel = panel.as_weak();
    panel.on_form_submitted(move || {
        let Ok(mut state) = callback_state.lock() else {
            return;
        };
        let Some(mutation) = state.form.to_mutation() else {
            return;
        };
        apply_mutation(
            &mut state,
            &callback_manager,
            &callback_bridge,
            &callback_panel,
            &mutation,
        );
    });

    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    let callback_bridge = Arc::clone(&bridge);
    panel.on_form_cancelled(move || {
        let Ok(mut state) = callback_state.lock() else {
            return;
        };
        release_cron_intent(&mut state, &callback_bridge);
        state.view_mode = ViewMode::Fleet;
        state.form = HostForm::default();
        state.panel_message.clear();
        state.panel_message_is_error = false;
        push_view(&mut state, &callback_panel);
    });

    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    panel.on_endpoint_edited(move |text| {
        let Ok(mut state) = callback_state.lock() else {
            return;
        };
        state.form.endpoint = text.to_string();
        push_view(&mut state, &callback_panel);
    });

    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    panel.on_name_edited(move |text| {
        let Ok(mut state) = callback_state.lock() else {
            return;
        };
        state.form.name = text.to_string();
        push_view(&mut state, &callback_panel);
    });

    // ------------------------------------------------------ the panel itself
    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    let callback_bridge = Arc::clone(&bridge);
    panel.on_close_requested(move || {
        let Some(panel) = callback_panel.upgrade() else {
            return;
        };
        dismiss_pulldown(&panel, &callback_state, &callback_bridge);
    });

    // The click away: the pulldown is dismissed when the operator clicks
    // somewhere else, which is how a menu is dismissed.
    //
    // macOS watches the **mouse**: the click belongs to the application that
    // was clicked, so it cannot be seen from inside the pulldown's own
    // window, and AppKit's global event monitor reports exactly those
    // clicks. The other desktops have no portable way to watch another
    // application's mouse, so they watch the **keyboard focus** instead: a
    // window that loses the focus has lost it to a click somewhere else.
    let callback_state = Arc::clone(&state);
    let callback_slot = Arc::clone(slot);
    let callback_bridge = Arc::clone(&bridge);
    platform::install_click_away_monitor(panel.get_window_title().to_string(), move || {
        let slot = Arc::clone(&callback_slot);
        let state = Arc::clone(&callback_state);
        let bridge = Arc::clone(&callback_bridge);
        let epoch = state.lock().expect("state lock").panel_epoch;
        let _ = slint::invoke_from_event_loop(move || {
            if !panel_epoch_is_current(&state.lock().expect("state lock"), epoch) {
                return;
            }
            // Resolve at dispatch time, never retain a destroyed panel generation.
            if let Some(panel) = slot.lock().expect("panel slot").clone() {
                dismiss_pulldown_if_visible(&panel, &state, &bridge, "the operator clicked away");
            }
        });
    });

    if platform::click_away_is_the_focus() {
        let callback_state = Arc::clone(&state);
        let callback_panel = panel.as_weak();
        let callback_bridge = Arc::clone(&bridge);
        panel.on_focus_left(move || {
            dismiss_pulldown_if_visible(
                &callback_panel,
                &callback_state,
                &callback_bridge,
                "it lost the keyboard focus",
            );
        });
    }

    let callback_state = Arc::clone(&state);
    let callback_panel = panel.as_weak();
    panel.on_dragged(move |dx, dy| {
        let Ok(mut state) = callback_state.lock() else {
            return;
        };
        let Some(panel) = callback_panel.upgrade() else {
            return;
        };
        let scale = panel.window().scale_factor().max(0.01);
        let current = panel.window().size();
        let size = (current.width as f32 / scale, current.height as f32 / scale);
        // The base is where the GUI *asked* for the window to be, not where
        // the window says it is. In another application's full-screen space
        // the window is drawn lower than it was asked to be, and reading that
        // back would make the pulldown walk down the screen a little further
        // on every drag.
        let base = state.panel_position.or_else(|| {
            let position = panel.window().position();
            Some((position.x as f32 / scale, position.y as f32 / scale))
        });
        let Some(base) = base else {
            return;
        };
        validate_activation_anchor(&mut state);
        let area = panel_work_area(&state, &panel);
        let (x, y) = state.drag_panel(base, (dx, dy), size, area.as_ref());
        panel
            .window()
            .set_position(slint::LogicalPosition::new(x, y));
        update_panel_pointer(&state, &panel, size.0);
    });

    // The placement is remembered across restarts: the operator's position
    // is written to a small file beside the configuration, and read back at
    // startup.
    let callback_state = Arc::clone(&state);
    let callback_path = geometry_path.clone();
    panel.on_geometry_changed(move || {
        let Ok(state) = callback_state.lock() else {
            return;
        };
        let geometry = state::PanelGeometry {
            offset: state.panel_offset,
        };
        if geometry.is_empty() {
            return;
        }
        if let Err(error) = state::store(&callback_path, geometry) {
            eprintln!("gregg-gui: cannot remember the pulldown's placement: {error}");
        }
    });
    let callback_state = Arc::clone(&state);
    let callback_path = geometry_path.clone();
    let callback_panel = panel.as_weak();
    panel.on_reset_placement(move || {
        let Some(panel) = callback_panel.upgrade() else {
            return;
        };
        let mut state = callback_state.lock().expect("state lock");
        state.panel_offset = None;
        let content = content_from_state(&state);
        resize_panel(&mut state, &panel, &content);
        if let Err(error) = state::store(&callback_path, state::PanelGeometry::default()) {
            eprintln!("gregg-gui: cannot reset saved placement: {error}");
        }
    });

    panel
}

/// Dismiss the pulldown, if it is on screen.
///
/// A panel that is not on screen has lost the focus for a different reason —
/// it was hidden, or it was never focused — and dismissing it again would be
/// noise.
fn dismiss_pulldown_if_visible(
    panel: &slint::Weak<Pulldown>,
    state: &Arc<Mutex<UiState>>,
    bridge: &Bridge,
    reason: &str,
) {
    let Some(panel) = panel.upgrade() else {
        return;
    };
    if !panel.window().is_visible() {
        return;
    }
    {
        let Ok(guard) = state.lock() else {
            return;
        };
        if !automatic_dismiss_allowed(&guard) {
            return;
        }
    }
    eprintln!("gregg-gui: the pulldown was dismissed: {reason}");
    dismiss_pulldown(&panel, state, bridge);
}

/// Dismiss the pulldown.
///
/// The panel is hidden and the tray brings it back, which is what a menu
/// does when the operator clicks somewhere else. A desktop with **no** tray
/// ends the GUI instead: the pulldown is the only surface there is, and a
/// hidden pulldown with no tray is an application the operator can no
/// longer reach.
///
/// Every dismissal goes through here — `Esc`, the tray's click and the click
/// away — so they all leave the same thing behind.
fn dismiss_pulldown(panel: &Pulldown, state: &Arc<Mutex<UiState>>, bridge: &Bridge) {
    let Ok(mut guard) = state.lock() else {
        return;
    };
    match platform::close_action(&guard.tray_support) {
        platform::CloseAction::HideToTray => {
            dismiss_state(&mut guard);
            release_panel_intents(bridge);
            drop(guard);
            panel.set_about_text(SharedString::new());
            let _ = panel.hide();
        }
        platform::CloseAction::Quit => {
            eprintln!(
                "gregg-gui: the pulldown was dismissed with tray=unavailable -> quitting ({})",
                platform::tray_reason(&guard.tray_support)
            );
            drop(guard);
            let _ = slint::quit_event_loop();
        }
    }
}

/// The state a dismissal leaves behind.
///
/// The pulldown is down, and it comes back to the fleet: not to the host's
/// detail and not to a half-typed form.
fn dismiss_state(state: &mut UiState) {
    state.panel_visible = false;
    state.activation_anchor = None;
    state.panel_epoch = state.panel_epoch.wrapping_add(1);
    state.view_mode = ViewMode::Fleet;
    state.form = HostForm::default();
    state.selection.cron_job = None;
    state.about_visible = false;
}

fn panel_epoch_is_current(state: &UiState, epoch: u64) -> bool {
    state.panel_visible && state.panel_epoch == epoch
}

fn automatic_dismiss_allowed(state: &UiState) -> bool {
    state.panel_visible && state.tray_support == platform::TraySupport::Available
}

fn release_panel_intents(bridge: &Bridge) {
    bridge.set_cron_intent(None);
    bridge.set_eggpool_intent(None);
}

/// Release the open scheduler job and its daemon display intent.
///
/// Every exit from a selected-job view goes through this: changing hosts,
/// leaving the detail view, opening or abandoning a form, or a successful
/// mutation (including a direct removal) that returns to the fleet.
fn release_cron_intent(state: &mut UiState, bridge: &Bridge) {
    state.selection.cron_job = None;
    bridge.set_cron_intent(None);
}

/// Bring the pulldown up, and place it on the display.
///
/// The application is activated *before* the panel is shown. On macOS a
/// background application cannot bring its own window to the front, and a
/// tray application is a background application — so without this, the
/// pulldown does not come to the front when the tray's click opens it.
///
/// Linux tray support is refreshed by one bounded background probe, independent
/// of the currently opened panel.
fn show_pulldown(panel: &Pulldown, host: &PulldownHost, may_recover: bool) {
    let state = &host.context.state;
    platform::activate();
    if let Ok(mut state) = state.lock() {
        state.panel_visible = true;
        state.panel_epoch = state.panel_epoch.wrapping_add(1);
        state.about_visible = false;
        if state.eggpool_visible {
            host.context.bridge.set_eggpool_intent(Some(EggpoolDesired {
                active: true,
                period: gregg::eggpool::EggpoolPeriod::Hour,
                refresh: false,
            }));
        }
    }
    panel.set_about_text(SharedString::new());
    let _ = panel.show();
    {
        // The panel is rebuilt as it opens. While it was hidden it was not
        // rebuilt at all, so what it shows is the newest document and not the
        // last one it happened to be open for.
        let Ok(mut guard) = state.lock() else {
            return;
        };
        let weak = panel.as_weak();
        render_panel(&mut guard, Some(&weak));
    }
    place_pulldown(panel, host, PLACEMENT_ATTEMPTS);

    // The panel is only useful if the operator can see it, and a window that
    // is not on the space they are looking at is not on the screen at all.
    host.recover_if_stranded(panel, may_recover);
}

/// Whether the pulldown is ready to be placed, and to float over another
/// application's space.
///
/// Both need the pulldown's **native** window: the work area is read from
/// it, and on macOS it is the window that has to be told how to reach
/// another application's full-screen space. The native window appears on
/// the event loop's own terms — it is created when the event loop resumes
/// the window, which is after `show()` — so the placement waits for it, and
/// waits for the overlay with it.
fn pulldown_is_ready(area: Option<&placement::WorkArea>, overlay_ready: bool) -> bool {
    area.is_some() && overlay_ready
}

/// Place the pulldown, and give it the size its content calls for.
///
/// The work area is read from the pulldown's **native** window, and the
/// native window appears on the event loop's own terms: it is created when
/// the event loop resumes the window, which is after `show()`. So the
/// placement is retried for a bounded number of ticks, and a pulldown whose
/// native window never appears is left to the window manager — which places
/// it, if not where the platform's convention says.
///
/// The same tick prepares the native window for the overlay: on macOS the
/// window has to be told to reach another application's full-screen space,
/// and the window that is told is the native one. Both need the same
/// event — the native window's arrival — so both wait on the same bounded
/// schedule.
fn validate_activation_anchor(state: &mut UiState) {
    if state
        .activation_anchor
        .is_some_and(|anchor| !platform::tray_activation_is_current(anchor))
    {
        state.activation_anchor = None;
    }
}

fn panel_work_area(state: &UiState, panel: &Pulldown) -> Option<placement::WorkArea> {
    state
        .activation_anchor
        .map(|anchor| anchor.area)
        .or_else(|| placement::work_area(panel.window()))
}

fn panel_open_position(
    state: &UiState,
    size: (f32, f32),
    area: Option<&placement::WorkArea>,
) -> Option<slint::LogicalPosition> {
    state
        .activation_anchor
        .map(|anchor| anchor.position(size, state.panel_offset))
        .or_else(|| placement::open_position(state.panel_offset, size, area))
}

fn update_panel_pointer(state: &UiState, panel: &Pulldown, width: f32) {
    panel.set_placement_customized(state.panel_offset.is_some());
    panel.set_pointer_override_x(if state.panel_offset.is_none() {
        state
            .activation_anchor
            .zip(state.panel_position)
            .map_or(-1.0, |(anchor, position)| {
                anchor.pointer_x(position.0, width)
            })
    } else {
        -1.0
    });
}

/// The machine-readable placement lines the native exercises assert on.
///
/// The source line is emitted for either placement source, and the
/// `pulldown=placed` line follows whenever a resolved work area exists, so an
/// activation-anchored placement reports the same position/area evidence as
/// the monitor-corner fallback.
fn placement_report_lines(
    anchored: bool,
    position: slint::LogicalPosition,
    size: slint::LogicalSize,
    area: Option<&placement::WorkArea>,
) -> Vec<String> {
    let Some(area) = area else {
        return Vec::new();
    };
    let source = if anchored {
        "macos-cursor-visible-frame"
    } else {
        "monitor-corner-approximation"
    };
    vec![
        format!("gregg-gui: placement-source={source}"),
        format!(
            "gregg-gui: pulldown=placed x={} y={} width={} height={} area={},{},{}x{}",
            position.x,
            position.y,
            size.width,
            size.height,
            area.left,
            area.top,
            area.width,
            area.height
        ),
    ]
}

fn place_pulldown(panel: &Pulldown, host: &PulldownHost, attempts_left: u8) {
    let state = &host.context.state;
    let Ok(mut guard) = state.lock() else {
        return;
    };
    if !guard.panel_visible {
        return;
    }
    let epoch = guard.panel_epoch;
    validate_activation_anchor(&mut guard);
    let area = panel_work_area(&guard, panel);
    let overlay_ready = platform::prepare_overlay(panel.get_window_title().as_str());
    let content = (
        placement::metrics::DEFAULT_WIDTH,
        placement::content_height(&content_from_state(&guard)),
    );
    let size = placement::panel_size(content, area.as_ref());
    panel.window().set_size(size);
    if let Some(position) = panel_open_position(&guard, (size.width, size.height), area.as_ref()) {
        guard.panel_position = Some((position.x, position.y));
        panel.window().set_position(position);
        update_panel_pointer(&guard, panel, size.width);
        for line in placement_report_lines(
            guard.activation_anchor.is_some(),
            position,
            size,
            area.as_ref(),
        ) {
            println!("{line}");
        }
    }
    if !pulldown_is_ready(area.as_ref(), overlay_ready) && attempts_left > 0 {
        let weak = panel.as_weak();
        let host = host.clone();
        // The next tick is after the event loop has resumed the window.
        slint::Timer::single_shot(PLACEMENT_RETRY, move || {
            if !panel_epoch_is_current(&host.context.state.lock().expect("state lock"), epoch) {
                return;
            }
            let Some(panel) = weak.upgrade() else {
                return;
            };
            place_pulldown(&panel, &host, attempts_left - 1);
        });
    }
}

/// Show the pulldown, or hide it if it is already up.
fn toggle_pulldown(panel: &Pulldown, host: &PulldownHost) {
    let Ok(guard) = host.context.state.lock() else {
        return;
    };
    if guard.panel_visible {
        drop(guard);
        dismiss_pulldown(panel, &host.context.state, &host.context.bridge);
        return;
    }
    drop(guard);
    show_pulldown(panel, host, true);
}

/// The groups of detail for the selected host.
///
/// The numbers behind the shares, the drives and the interfaces.
///
/// The `EggPool` plane is **not** one of them: it describes the service and
/// not a host, so it is pinned outside the detail and shown in every view.
fn detail_groups(state: &UiState, model: &GuiViewModel) -> Vec<model::DetailSection> {
    state
        .snapshot
        .as_ref()
        .zip(model.selected_id.as_deref())
        .map(|(snapshot, selected)| model::detail_sections(snapshot, selected))
        .unwrap_or_default()
}

/// The `EggPool` plane the panel is showing, if any.
///
/// The plane is a plane of its own and not one of the selected host's
/// groups: it describes the service, and not a host, so it is shown in
/// **every** view and it is not behind the detail.
///
/// It is `None` when the operator has closed it, and when the daemon has no
/// plane to describe — a configuration with no `EggPool` entry has none, and
/// a panel with nothing to say must not carry a gap where the plane would
/// have been.
fn eggpool_plane(
    state: &UiState,
    eggpool: Option<&model::EggpoolView>,
) -> Option<model::DetailSection> {
    if !state.eggpool_visible {
        return None;
    }
    eggpool.map(eggpool_section)
}

/// One group, as the panel draws it.
fn detail_section(group: &model::DetailSection) -> DetailSection {
    let rows: Vec<ValueRow> = group
        .rows
        .iter()
        .map(|row| ValueRow {
            label: row.label.clone().into(),
            value: row.value.clone().into(),
        })
        .collect();
    DetailSection {
        heading: group.heading.clone().into(),
        rows: slint::ModelRc::from(rows.as_slice()),
    }
}

/// A group with nothing in it.
///
/// It is what the panel carries when there is no plane to show, and it draws
/// nothing: an empty heading and no rows.
fn empty_detail_section() -> DetailSection {
    let rows: Vec<ValueRow> = Vec::new();
    DetailSection {
        heading: String::new().into(),
        rows: slint::ModelRc::from(rows.as_slice()),
    }
}

/// The content, for the height calculation, from the state alone.
///
/// A panel with no document is still a panel: it carries its notices, its
/// form and the attribution block, and it has the same box floor as a fleet
/// of no hosts. Returning [`placement::Content::default`] here made a
/// disconnected panel a size its content did not call for — the status line,
/// the form and the attribution had no reserved height.
fn content_from_state(state: &UiState) -> placement::Content {
    let Some(snapshot) = state.snapshot.as_ref() else {
        return placement::Content {
            hosts: 0,
            online_hosts: 0,
            about: state.about_visible,
            status: !connection_text(&state.connection).is_empty(),
            message: !state.panel_message.is_empty(),
            warning: !platform::tray_warning_text(&state.tray_support).is_empty(),
            form: !state.view_mode.is_panel(),
            eggpool_rows: 0,
        };
    };
    let model = model::project(snapshot, &state.selection, &state.connection, now_unix_ms());
    content_for(state, &model)
}

/// What the pulldown is showing, as the height calculation sees it.
///
/// Every input is UI state: the notices and the attribution are the state's
/// own, so the calculation answers for a panel that has not been built yet as
/// well as for the one on screen.
fn content_for(state: &UiState, model: &GuiViewModel) -> placement::Content {
    placement::Content {
        hosts: model.systems.len(),
        online_hosts: model
            .systems
            .iter()
            .filter(|card| card.block.online)
            .count(),
        about: state.about_visible,
        status: !connection_text(&state.connection).is_empty(),
        message: !state.panel_message.is_empty(),
        warning: !platform::tray_warning_text(&state.tray_support).is_empty(),
        form: !state.view_mode.is_panel(),
        eggpool_rows: eggpool_plane(state, model.eggpool.as_ref())
            .map_or(0, |group| group.rows.len()),
    }
}

/// The host a panel action names, as the form's target.
///
/// The action names the host by its stable id, so a fleet that reordered
/// between the moment the list was drawn and the moment the button was
/// pressed still acts on the host the operator meant.
fn host_target(state: &UiState, id: &str) -> Option<HostTarget> {
    let snapshot = state.snapshot.as_ref()?;
    let system = snapshot.systems.iter().find(|system| system.id == id)?;
    Some(HostTarget {
        id: system.id.clone(),
        endpoint: system.endpoint.display_address(),
        name: system.configured_name.clone(),
    })
}

/// Apply one configuration mutation, and say what happened.
///
/// A refusal leaves the configuration byte-identical and keeps the operator
/// in the form, so the mistake can be corrected. A success returns to the
/// fleet view and asks the daemon to re-read the configuration.
fn apply_mutation(
    state: &mut UiState,
    manager: &Arc<dyn HostMutations + Send + Sync>,
    bridge: &Arc<Bridge>,
    panel: &slint::Weak<Pulldown>,
    mutation: &hosts::HostMutation,
) {
    match manager.apply(mutation) {
        Ok(message) => {
            // A seam that says nothing still says what was attempted.
            let message = if message.trim().is_empty() {
                mutation.describe()
            } else {
                message
            };
            state.panel_message = message;
            state.panel_message_is_error = false;
            state.view_mode = ViewMode::Fleet;
            state.form = HostForm::default();
            release_cron_intent(state, bridge.as_ref());
            // The daemon re-reads the configuration at its own reload
            // boundary and republishes. The GUI never asks it to apply a
            // mutation: it has no such message, and it does not need one.
            bridge.request_reload();
        }
        Err(reason) => {
            state.panel_message = reason;
            state.panel_message_is_error = true;
        }
    }
    push_view(state, panel);
}

/// What the form says, in the operator's words.
///
/// It is separate from the panel so that it can be asserted without a
/// desktop session: a form that says the wrong thing misleads the operator,
/// and that must not need a screen to prove.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FormView {
    /// The form's heading.
    title: String,
    /// What the form says about what it is about to do.
    note: String,
    /// The label on the confirming button.
    apply_text: String,
    /// Whether the confirming button does anything.
    can_apply: bool,
}

/// The form's presentation, for the current state.
fn form_view(state: &UiState) -> FormView {
    match state.view_mode {
        ViewMode::Fleet | ViewMode::Detail => FormView {
            title: String::new(),
            note: String::new(),
            apply_text: String::new(),
            can_apply: false,
        },
        ViewMode::AddHost => FormView {
            title: "Add a host".to_owned(),
            note: "The endpoint is added to the configuration exactly as `gregg add` would add \
                   it: an explicit port, no HTTPS, and the whole configuration is validated \
                   before it is written."
                .to_owned(),
            apply_text: "Add".to_owned(),
            can_apply: !state.form.endpoint.trim().is_empty(),
        },
        ViewMode::EditHost => {
            let changed = state.form.endpoint_changed();
            FormView {
                title: "Edit this host".to_owned(),
                note: if changed {
                    "The endpoint has moved. Applying this replaces the host: the endpoint is \
                     part of its identity, so the host gets a new identity and its selection \
                     and history do not follow it."
                        .to_owned()
                } else {
                    "The name is changed in place: the endpoint has not moved, so the host \
                     keeps its identity."
                        .to_owned()
                },
                apply_text: if changed {
                    "Replace endpoint".to_owned()
                } else {
                    "Save name".to_owned()
                },
                can_apply: state.form.to_mutation().is_some(),
            }
        }
    }
}

/// Push the message, form fields, and view mode into the panel.
///
/// The form's fields are pushed **before** the mode changes, so a text field
/// that is created by the mode change reads the value the operator is meant
/// to see rather than an empty one.
///
/// Returns whether the Slint mode changed, so the caller can take focus back
/// when a form or view disappears.
fn sync_panel_view(state: &mut UiState, panel: &Pulldown) -> bool {
    panel.set_panel_message(state.panel_message.clone().into());
    panel.set_panel_message_is_error(state.panel_message_is_error);

    let previous_mode = panel.get_mode();
    match state.view_mode {
        ViewMode::Fleet => {
            panel.set_mode(PanelMode::Fleet);
            panel.set_form_endpoint(SharedString::new());
            panel.set_form_name(SharedString::new());
        }
        ViewMode::Detail => {
            panel.set_mode(PanelMode::Detail);
            panel.set_form_endpoint(SharedString::new());
            panel.set_form_name(SharedString::new());
        }
        ViewMode::AddHost | ViewMode::EditHost => {
            let view = form_view(state);
            panel.set_form_title(view.title.into());
            panel.set_form_note(view.note.into());
            panel.set_form_apply_text(view.apply_text.into());
            panel.set_form_can_apply(view.can_apply);
            panel.set_form_endpoint(state.form.endpoint.clone().into());
            panel.set_form_name(state.form.name.clone().into());
            panel.set_mode(if state.view_mode == ViewMode::AddHost {
                PanelMode::AddHost
            } else {
                PanelMode::EditHost
            });
        }
    }
    panel.get_mode() != previous_mode
}

/// Push the form's state into the panel.
///
/// The pulldown's size follows the view: the fleet is a list of hosts and
/// their bars, and the detail is the selected host's own numbers, and the
/// two are not the same height.
fn push_view(state: &mut UiState, panel: &slint::Weak<Pulldown>) {
    let Some(panel) = panel.upgrade() else {
        return;
    };

    // A field of the form takes the keyboard focus for itself, and when the
    // form goes away the focus goes with it. The pulldown takes the focus
    // back, or it would believe it had lost it and dismiss itself.
    //
    // It is only done when the view itself changed: taking the focus back
    // while the operator is typing in a field would take it away from them.
    if sync_panel_view(state, &panel) {
        panel.invoke_take_focus();
    }

    resize_panel(state, &panel, &content_from_state(state));
}

/// Take everything the bridge published and push it into the components.
fn apply_pending(
    bridge: &Arc<Bridge>,
    state: &Arc<Mutex<UiState>>,
    panel: Option<&slint::Weak<Pulldown>>,
    tray: &slint::Weak<TrayIcon>,
) {
    let messages = bridge.drain();
    if messages.is_empty() {
        return;
    }

    let mut changed = false;
    {
        let Ok(mut state) = state.lock() else {
            return;
        };
        for message in messages {
            match message {
                BridgeMessage::Attached {
                    protocol_version,
                    daemon_id,
                } => {
                    state.generation = 0;
                    state.snapshot = None;
                    state.connection = ConnectionState::Connected {
                        protocol_version,
                        daemon_id,
                    };
                    changed = true;
                }
                BridgeMessage::Snapshot { snapshot } => {
                    // Only a newer document is applied. A late arrival must
                    // not overwrite a newer view with an older one.
                    if snapshot.is_newer_than(state.generation) {
                        state.generation = snapshot.generation;
                        state.snapshot = Some(snapshot);
                        changed = true;
                    }
                }
                BridgeMessage::Failed { reason } => {
                    // The panel shows the reason, but a GUI is often launched
                    // in the background where nobody is looking at the panel.
                    // The reason also goes to stderr, so the launcher's own
                    // output says why there is no daemon. The launcher starts
                    // the daemon with every stream null, so this line is the
                    // only place the reason can surface.
                    eprintln!("gregg-gui: cannot attach to the client daemon: {reason}");
                    state.connection = ConnectionState::Disconnected { reason };
                    changed = true;
                }
                BridgeMessage::Incompatible { reason } => {
                    eprintln!("gregg-gui: the client daemon is incompatible: {reason}");
                    state.connection = ConnectionState::Incompatible { reason };
                    changed = true;
                }
                BridgeMessage::ShuttingDown => {
                    state.connection = ConnectionState::Disconnected {
                        reason: "the client daemon is shutting down".to_owned(),
                    };
                    changed = true;
                }
            }
        }
        if !changed {
            return;
        }
        render(&mut state, panel, tray);
    }
}

/// Push the current model into the components.
fn render(
    state: &mut UiState,
    panel: Option<&slint::Weak<Pulldown>>,
    tray: &slint::Weak<TrayIcon>,
) {
    // A GUI that is not on screen does not rebuild its view.
    //
    // The daemon publishes a document every few seconds, and the model is a
    // few thousand formatted strings. Building it for a panel nobody is
    // looking at is work nobody can see, and it is what kept a background
    // GUI busy — and it churned the heap for nothing. The tray still gets
    // its two facts, and the pulldown is rebuilt the moment it is opened.
    if !state.panel_visible {
        if let Some(tray) = tray.upgrade() {
            update_tray(state, &tray);
        }
        return;
    }

    render_panel(state, panel);

    if let Some(tray) = tray.upgrade() {
        update_tray(state, &tray);
    }
}

/// Adopt the projected first-host selection only when none has been chosen.
///
/// The projection falls back to the first host when the state has no
/// selection; committing that answer keeps the host selected across
/// reorders. An existing id is left untouched even while temporarily absent,
/// so a host that returns regains its selection.
fn commit_initial_selection(state: &mut UiState, selected_id: Option<&str>) {
    if state.selection.selected_id.is_none() {
        state.selection.selected_id = selected_id.map(str::to_owned);
    }
}

/// Build the scheduler rows from the projected cron plane.
///
/// The exact remote job name is the row's identity for selection; the
/// bounded display label is only what the row draws.
fn scheduler_job_rows(cron: Option<&model::CronView>, selection: &Selection) -> Vec<JobRow> {
    cron.map(|cron| {
        cron.jobs
            .iter()
            .map(|job| JobRow {
                id: job.id.clone().into(),
                name: job.name.clone().into(),
                state: job.state.clone().into(),
                outcome: job.outcome.clone().into(),
                selected: selection
                    .cron_job
                    .as_ref()
                    .is_some_and(|(_, open)| open == &job.id),
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Push the current model into the panel.
fn render_panel(state: &mut UiState, panel: Option<&slint::Weak<Pulldown>>) {
    let Some(panel) = panel.and_then(|panel| panel.upgrade()) else {
        return;
    };
    // Re-sync the view chrome before any model branch: a dismissal resets
    // the Rust view while the panel is hidden, and the next render may have
    // no snapshot to draw. Without this the Slint side reopens stale.
    if sync_panel_view(state, &panel) {
        panel.invoke_take_focus();
    }

    let (badge, live) = panel_connection_badge(&state.connection, state.snapshot.is_some());
    panel.set_connection_badge(badge.into());
    panel.set_connection_live(live);
    let model: Option<GuiViewModel> = state.snapshot.as_ref().map(|snapshot| {
        model::project(snapshot, &state.selection, &state.connection, now_unix_ms())
    });

    let Some(model) = model else {
        // A reattach must not leave the previous daemon's fleet on screen.
        // Every model-derived property is cleared and pushed, the connection
        // status is set, and the pane box and form height follow the state so
        // the panel is sized for what it actually shows.
        let hosts: Vec<FleetHost> = Vec::new();
        panel.set_hosts(slint::ModelRc::from(hosts.as_slice()));
        panel.set_detail_host(empty_fleet_host());
        let sections: Vec<DetailSection> = Vec::new();
        panel.set_detail_sections(slint::ModelRc::from(sections.as_slice()));
        let jobs: Vec<JobRow> = Vec::new();
        panel.set_jobs(slint::ModelRc::from(jobs.as_slice()));
        panel.set_cron_records(SharedString::new());
        panel.set_eggpool_section(empty_detail_section());
        panel.set_eggpool_height(0.0);
        panel.set_fleet_summary(SharedString::new());
        panel.set_selected_host_id(SharedString::new());
        panel.set_status_text(SharedString::from(connection_text(&state.connection)));
        let content = content_from_state(state);
        panel.set_pane_box_height(placement::box_height(&content));
        panel.set_form_height(placement::metrics::FORM_HEIGHT);
        resize_panel(state, &panel, &content);
        return;
    };

    commit_initial_selection(state, model.selected_id.as_deref());

    // The fleet's blocks: one per host, each a header line and the five used
    // shares under it, one bar each. The block is the model's own, so the
    // compact fleet and the TUI's condensed row cannot disagree about a
    // number.
    let hosts: Vec<FleetHost> = model
        .systems
        .iter()
        .map(|card| fleet_host(&card.block, model.selected_id.as_deref()))
        .collect();
    let hosts = slint::ModelRc::from(hosts.as_slice());
    panel.set_hosts(hosts.clone());

    // The selected host's own block: the very block the fleet view draws,
    // pushed into the detail view so the two are the same block and not two
    // renderings of the same numbers.
    let detail_host: FleetHost = model
        .selected
        .as_ref()
        .map(|card| fleet_host(&card.block, model.selected_id.as_deref()))
        .unwrap_or_else(empty_fleet_host);
    panel.set_detail_host(detail_host);

    // The groups of detail: the numbers behind the shares, the drives and the
    // interfaces.
    let groups = detail_groups(state, &model);
    let sections: Vec<DetailSection> = groups.iter().map(detail_section).collect();
    panel.set_detail_sections(slint::ModelRc::from(sections.as_slice()));

    // The `EggPool` plane. It is pinned below the scrolling box and it is
    // shown in **every** view, so it is pushed on its own and not as one of
    // the detail's groups.
    let plane = eggpool_plane(state, model.eggpool.as_ref());
    let plane_rows = plane.as_ref().map_or(0, |group| group.rows.len());
    panel.set_eggpool_section(
        plane
            .as_ref()
            .map_or_else(empty_detail_section, detail_section),
    );
    panel.set_eggpool_height(placement::eggpool_plane_height(plane_rows));

    let jobs = scheduler_job_rows(model.cron.as_ref(), &state.selection);
    panel.set_jobs(slint::ModelRc::from(jobs.as_slice()));

    let records = model
        .cron
        .as_ref()
        .map(|cron| cron.records.join("\n"))
        .unwrap_or_default();
    panel.set_cron_records(records.into());

    panel.set_fleet_summary(if live {
        model.tray_summary.clone().into()
    } else {
        "Last known fleet".into()
    });
    panel.set_status_text(SharedString::from(connection_text(&state.connection)));

    // The selected host's own actions are in the pulldown, aimed at the
    // selection and not at a row's place in the list.
    let selected_id = model.selected_id.clone().unwrap_or_default();
    panel.set_selected_host_id(selected_id.into());

    // The pulldown's size follows what it carries. The host list's height
    // and the form's height are the two parts of it that are the content's,
    // and the rest is computed from them.
    let content = content_for(state, &model);
    panel.set_pane_box_height(placement::box_height(&content));
    panel.set_form_height(placement::metrics::FORM_HEIGHT);
    resize_panel(state, &panel, &content);
}

/// The tray's two facts: the fleet's health and the fleet's summary.
///
/// They are the counts and the first few names, and they are computed from
/// the document alone — so the tray can be brought up to date without
/// building the whole view for a panel nobody is looking at.
fn update_tray(state: &mut UiState, tray: &TrayIcon) {
    let (health, status) = tray_projection(&state.connection, state.snapshot.as_deref());
    tray.set_status_text(SharedString::from(status));
    if state.tray_health != Some(health) {
        state.tray_health = Some(health);
        tray.set_tray_icon(tray_icon(health));
    }
}

fn tray_projection(
    connection: &ConnectionState,
    snapshot: Option<&gregg::clientd::snapshot::FrontendSnapshot>,
) -> (TrayHealth, String) {
    match connection {
        ConnectionState::Disconnected { .. } => {
            (TrayHealth::Offline, "Gregg — daemon disconnected".into())
        }
        ConnectionState::Incompatible { .. } => {
            (TrayHealth::Offline, "Gregg — incompatible daemon".into())
        }
        ConnectionState::Connecting => (TrayHealth::Pending, "Gregg — connecting".into()),
        ConnectionState::Connected { .. } => {
            let Some(snapshot) = snapshot else {
                return (
                    TrayHealth::Pending,
                    "Gregg — waiting for fleet status".into(),
                );
            };
            let (counts, summary) = model::tray_facts(snapshot);
            let health = if counts.offline > 0 {
                TrayHealth::Offline
            } else if counts.pending > 0 || counts.total == 0 {
                TrayHealth::Pending
            } else {
                TrayHealth::Healthy
            };
            (health, tray_status(&counts, &summary))
        }
    }
}

/// Give the pulldown the size its content calls for.
///
/// The pulldown is as tall as what it shows, and it is as wide as the fleet
/// table needs. There is no grip in its corner, so its size is never the
/// operator's to choose — it follows the content, and it follows it again
/// every time the content changes.
fn resize_panel(state: &mut UiState, panel: &Pulldown, content: &placement::Content) {
    if !state.panel_visible {
        return;
    }
    validate_activation_anchor(state);
    let area = panel_work_area(state, panel);
    let size = placement::panel_size(
        (
            placement::metrics::DEFAULT_WIDTH,
            placement::content_height(content),
        ),
        area.as_ref(),
    );
    panel.window().set_size(size);
    if let Some(position) = panel_open_position(state, (size.width, size.height), area.as_ref()) {
        let requested = Some((position.x, position.y));
        if state.panel_position != requested {
            state.panel_position = requested;
            panel.window().set_position(position);
        }
    }
    update_panel_pointer(state, panel, size.width);
}

fn panel_connection_badge(
    connection: &ConnectionState,
    has_snapshot: bool,
) -> (&'static str, bool) {
    match connection {
        ConnectionState::Connected { .. } if has_snapshot => ("Live", true),
        ConnectionState::Connected { .. } => ("Waiting", false),
        ConnectionState::Connecting => ("Connecting", false),
        ConnectionState::Disconnected { .. } => ("Offline", false),
        ConnectionState::Incompatible { .. } => ("Incompatible", false),
    }
}

/// Additional diagnostic for non-live attachment states.
fn connection_text(connection: &ConnectionState) -> String {
    match connection {
        ConnectionState::Connecting => "connecting to the client daemon…".to_owned(),
        ConnectionState::Connected { .. } => String::new(),
        ConnectionState::Disconnected { reason } => format!("disconnected: {reason}"),
        ConnectionState::Incompatible { reason } => format!("incompatible daemon: {reason}"),
    }
}

/// The tray's tooltip: the fleet's health, in one line.
///
/// It carries the summary — the fleet's counts, and the hosts that are not
/// answering only when there are any — so that the tray alone tells the
/// operator what the fleet is doing, and the pulldown is opened for the
/// detail.
///
/// It is built from the document alone, so the tray can be brought up to date
/// without building the whole view for a panel nobody is looking at.
fn tray_status(counts: &model::FleetCounts, summary: &str) -> String {
    if counts.total == 0 {
        return "Gregg — no systems configured".to_owned();
    }
    format!("Gregg — {summary}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::BridgeMessage;

    /// A window that is on the space the operator is looking at is left
    /// alone.
    #[test]
    fn a_window_on_the_operators_space_is_left_alone() {
        assert_eq!(after_open(true, true), AfterOpen::Settled);
    }

    /// A window that is not on that space is not on the screen at all, so it
    /// is rebuilt: a new window is the only way out of a stranded one.
    #[test]
    fn a_window_that_is_not_on_the_operators_space_is_rebuilt() {
        assert_eq!(after_open(true, false), AfterOpen::Rebuild);
    }

    /// The rebuild's own open is not recovered again: a window that is
    /// stranded twice is a window the desktop cannot show, and a rebuild
    /// that repeats is a loop.
    #[test]
    fn a_rebuild_is_never_rebuilt_again() {
        assert_eq!(after_open(false, false), AfterOpen::Settled);
        assert_eq!(after_open(false, true), AfterOpen::Settled);
    }

    /// A pulldown that cannot be found is not a stranded one.
    ///
    /// The native window does not exist on the first open, and "cannot tell"
    /// must not be read as "stranded" — or every first open would rebuild a
    /// panel that is perfectly fine.
    #[test]
    fn a_pulldown_that_cannot_be_found_is_not_stranded() {
        assert!(platform::overlay_is_on_the_active_space(
            "a window that is not there"
        ));
    }

    /// A bridge whose messages the test chooses, and the state they are
    /// applied to.
    fn bridge_and_state() -> (
        Arc<Bridge>,
        std::sync::mpsc::Sender<BridgeMessage>,
        Arc<Mutex<UiState>>,
    ) {
        let (bridge, messages) = Bridge::with_publisher();
        let state = Arc::new(Mutex::new(UiState {
            connection: ConnectionState::Connecting,
            ..UiState::default()
        }));
        (Arc::new(bridge), messages, state)
    }

    /// Apply whatever the bridge published.
    ///
    /// The components are never constructed: a test has no desktop session,
    /// and the mapping is about the state, not about what is drawn.
    fn apply(bridge: &Arc<Bridge>, state: &Arc<Mutex<UiState>>) {
        let tray: slint::Weak<TrayIcon> = slint::Weak::default();
        apply_pending(bridge, state, None, &tray);
    }

    /// A document with the given generation and number of hosts.
    fn document(generation: u64, hosts: usize) -> gregg::clientd::snapshot::FrontendSnapshot {
        let systems = (0..hosts)
            .map(|index| {
                gregg::clientd::snapshot::SystemSnapshotDto::placeholder(
                    index,
                    gregg::state::Reachability::Online,
                )
            })
            .collect();
        let mut snapshot = gregg::clientd::snapshot::FrontendSnapshot::empty(systems);
        snapshot.generation = generation;
        snapshot
    }

    #[test]
    fn stale_healthy_document_never_controls_disconnected_tray() {
        let old = document(42, 1);
        let connected = ConnectionState::Connected {
            protocol_version: 1,
            daemon_id: "test".into(),
        };
        assert_eq!(
            tray_projection(&connected, Some(&old)).0,
            TrayHealth::Healthy
        );
        assert_eq!(
            tray_projection(
                &ConnectionState::Disconnected {
                    reason: "EOF".into()
                },
                Some(&old)
            )
            .0,
            TrayHealth::Offline
        );
        assert_eq!(
            tray_projection(
                &ConnectionState::Incompatible {
                    reason: "version".into()
                },
                Some(&old)
            )
            .0,
            TrayHealth::Offline
        );
        assert_eq!(tray_projection(&connected, None).0, TrayHealth::Pending);
    }

    #[test]
    fn new_attachment_accepts_restarted_daemon_generation() {
        let (bridge, messages, state) = bridge_and_state();
        messages
            .send(BridgeMessage::Snapshot {
                snapshot: Box::new(document(42, 1)),
            })
            .unwrap();
        apply(&bridge, &state);
        messages
            .send(BridgeMessage::Attached {
                protocol_version: 1,
                daemon_id: "restarted".into(),
            })
            .unwrap();
        apply(&bridge, &state);
        assert!(state.lock().unwrap().snapshot.is_none());
        messages
            .send(BridgeMessage::Snapshot {
                snapshot: Box::new(document(1, 1)),
            })
            .unwrap();
        apply(&bridge, &state);
        assert_eq!(state.lock().unwrap().generation, 1);
    }

    /// The `.slint` file, so that a test can say what the pulldown carries.
    const SLINT: &str = include_str!("ui/main.slint");

    #[test]
    fn the_tray_has_no_launcher_entry() {
        assert!(
            !SLINT.contains("Open Gregg"),
            "the launcher entry is gone: the tray's click opens the pulldown"
        );
        assert!(
            SLINT.contains("root.tray-clicked()"),
            "the tray's click reaches the GUI"
        );
    }

    #[test]
    fn the_pulldown_carries_the_title_the_overlay_looks_for() {
        // On macOS the native window is the only thing that can be told to
        // float over another application's full-screen space, and AppKit
        // finds that window by its title. The title is defined **once** — in
        // the `.slint` file that owns the window — and the Rust side reads it
        // from there, so the two cannot drift apart: a title that lived in
        // two places would be a title that could drift, and the overlay
        // would silently stop working.
        assert!(
            SLINT.contains("title: root.window-title;"),
            "the window's title is bound to the property the Rust side reads"
        );
        // And it is a title and not the empty string: an empty title would
        // match the desktop's own windows, which carry no title at all.
        assert!(
            SLINT.contains(r#"in property <string> window-title: "Gregg";"#),
            "the pulldown's window has a title of its own"
        );
    }

    #[test]
    fn the_pulldown_waits_for_its_native_window_before_it_is_placed() {
        // The native window appears on the event loop's own terms — it is
        // created when the event loop resumes the window, which is after
        // `show()`. Until it exists there is no work area to place the
        // pulldown in and no native window to tell about the overlay, so
        // the placement waits for both of them.
        let area = placement::WorkArea::new(0.0, 0.0, 100.0, 100.0);
        assert!(
            !pulldown_is_ready(None, false),
            "no native window, no placement"
        );
        assert!(
            !pulldown_is_ready(Some(&area), false),
            "the overlay waits for the same window the placement waits for"
        );
        assert!(
            !pulldown_is_ready(None, true),
            "no native window, no placement"
        );
        assert!(pulldown_is_ready(Some(&area), true));
    }

    #[test]
    fn the_detail_is_one_condensed_list_and_not_a_stack_of_panes() {
        // The old detail was a metrics table, a drives table, an interfaces
        // table, a cron table and an `EggPool` table: a desktop application
        // wearing a dropdown's clothes. It is now the host's **own block** —
        // the very block the fleet view draws — and one condensed list under
        // quiet group labels.
        assert!(
            !SLINT.contains("METRICS"),
            "the metrics pane is gone: the host's block carries the readings"
        );
        assert!(
            !SLINT.contains("metric-label-width") && !SLINT.contains("metric-row-height"),
            "the metrics table's own geometry is gone"
        );
        assert!(
            SLINT.contains("component HostBlock"),
            "the host's block is drawn by one component"
        );
        assert!(
            SLINT.contains("component DetailSectionView"),
            "the detail's groups are drawn by one component"
        );
        assert!(
            !SLINT.contains("text: \"Close\""),
            "the Close button that overhung the header is gone"
        );
    }

    /// The open job's records are an in-layout cell, not a height-clamped box.
    ///
    /// A `min-height: 0px; max-height: 0px` rectangle laid the records out in
    /// nothing: they could not contribute to the detail's scroll extent, so
    /// they could never be scrolled into view. The container has to be a
    /// layout cell that takes the records' own height, and it has to take no
    /// room when there are no records.
    #[test]
    fn the_cron_records_are_an_in_layout_cell_that_takes_its_own_height() {
        let start = SLINT
            .find("// The records of the open job.")
            .expect("the records block is in the pulldown");
        let end = SLINT[start..]
            .find("// --------------------------------------------------- the forms")
            .expect("the forms follow the records")
            + start;
        let block = &SLINT[start..end];
        assert!(
            block.contains(r#"if root.cron-records != "" : HorizontalLayout {"#),
            "the records are hidden when empty and laid out in a layout cell: {block}"
        );
        assert!(
            block.contains("padding-left: 10px;") && block.contains("padding-right: 10px;"),
            "the records keep the block's horizontal padding: {block}"
        );
        assert!(
            block.contains("text: root.cron-records;") && block.contains("wrap: word-wrap;"),
            "the records are a wrapping text cell: {block}"
        );
        assert!(
            !block.contains("min-height: 0px;") && !block.contains("max-height: 0px;"),
            "the records must not be clamped to zero height: {block}"
        );
    }

    #[test]
    fn the_hosts_actions_are_not_on_every_row() {
        // The actions are the pulldown's own affordances, aimed at the
        // selection: a button on every row crowds the row and blurs into the
        // selection tint.
        assert_eq!(
            SLINT.matches("root.edit-host-requested(").count(),
            1,
            "one place asks to edit a host"
        );
        assert_eq!(
            SLINT.matches("root.remove-host-requested(").count(),
            1,
            "one place asks to remove a host"
        );
    }

    #[test]
    fn software_panel_drops_previous_attachment_cards() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use slint::platform::{Platform, WindowAdapter};
        use slint::Model;
        use std::rc::Rc;

        struct TestPlatform(Rc<MinimalSoftwareWindow>);
        impl Platform for TestPlatform {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }

        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).unwrap();
        let panel = Pulldown::new().unwrap();
        panel.show().unwrap();
        window.set_size(slint::PhysicalSize::new(412, 320));
        let mut fixture = document(42, 2);
        for (index, system) in fixture.systems.iter_mut().enumerate() {
            let payload = gregg_protocol::test_support::LinuxSnapshotV2Builder::default()
                .usage_pct(if index == 0 { 32.0 } else { 68.0 })
                .build_payload();
            system.latest = Some(gregg::normalized::NormalizedSnapshot::from_v2_payload(
                &payload,
            ));
            system.configured_name = Some(
                if index == 0 {
                    "Build host"
                } else {
                    "Storage host"
                }
                .into(),
            );
        }
        let first_id = fixture.systems[0].id.clone();
        let mut state = UiState {
            connection: ConnectionState::Connected {
                protocol_version: 1,
                daemon_id: "fixture-a".into(),
            },
            snapshot: Some(Box::new(fixture)),
            ..UiState::default()
        };

        render_panel(&mut state, Some(&panel.as_weak()));
        assert_eq!(panel.get_hosts().row_count(), 2);
        assert_eq!(panel.get_connection_badge().as_str(), "Live");
        assert_eq!(
            state.selection.selected_id.as_deref(),
            Some(first_id.as_str()),
            "the first host is adopted when no selection exists"
        );
        assert_eq!(panel.get_selected_host_id().as_str(), first_id.as_str());
        let selection = state.selection.selected_id.clone();
        // Force each palette only in the software test; the app follows the OS.
        use slint::private_unstable_api::re_exports::ColorScheme;
        let mut light = Vec::new();
        for (scheme, capture) in [
            (ColorScheme::Light, "GREGG_TEST_CAPTURE_PPM"),
            (ColorScheme::Dark, "GREGG_TEST_CAPTURE_DARK_PPM"),
        ] {
            panel.global::<Palette>().set_color_scheme(scheme);
            let mut pixels = vec![slint::Rgb8Pixel::default(); 412 * 320];
            assert!(window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 412);
            }));
            assert!(pixels.windows(2).any(|pair| pair[0] != pair[1]));
            if scheme == ColorScheme::Light {
                light = pixels.clone();
            } else {
                assert_ne!(
                    pixels, light,
                    "light and dark palettes must render differently"
                );
            }
            if let Ok(path) = std::env::var(capture) {
                use std::io::Write;
                let mut f = std::fs::File::create(path).unwrap();
                f.write_all(b"P6\n412 320\n255\n").unwrap();
                for pixel in pixels {
                    f.write_all(&[pixel.r, pixel.g, pixel.b]).unwrap();
                }
            }
        }

        state.connection = ConnectionState::Disconnected {
            reason: "EOF".into(),
        };
        render_panel(&mut state, Some(&panel.as_weak()));
        assert_eq!(panel.get_hosts().row_count(), 2);
        assert_eq!(panel.get_fleet_summary().as_str(), "Last known fleet");
        assert_eq!(panel.get_connection_badge().as_str(), "Offline");

        state.connection = ConnectionState::Connected {
            protocol_version: 1,
            daemon_id: "fixture-b".into(),
        };
        state.snapshot = None;
        render_panel(&mut state, Some(&panel.as_weak()));
        assert_eq!(panel.get_hosts().row_count(), 0);
        assert!(panel.get_selected_host_id().is_empty());
        assert!(panel.get_fleet_summary().is_empty());
        assert!(panel.get_detail_host().id.is_empty());
        assert_eq!(panel.get_connection_badge().as_str(), "Waiting");
        assert_eq!(state.selection.selected_id, selection);

        let reloads = Rc::new(std::cell::Cell::new(0));
        let observed = reloads.clone();
        panel.on_refresh_requested(move || observed.set(observed.get() + 1));
        panel.invoke_take_focus();
        panel
            .window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                text: slint::platform::Key::F5.into(),
            });
        assert_eq!(reloads.get(), 1);

        let adds = Rc::new(std::cell::Cell::new(0));
        let observed = adds.clone();
        panel.on_add_host_requested(move || observed.set(observed.get() + 1));
        let losses = Rc::new(std::cell::Cell::new(0));
        let observed = losses.clone();
        panel.on_focus_left(move || observed.set(observed.get() + 1));

        // The form's fields and buttons are focusable too. Tab through them
        // before any action link takes focus, so a stale link cannot mask a
        // missing holds-focus term for Cancel or Apply.
        window.set_size(slint::PhysicalSize::new(412, 700));
        panel.set_form_can_apply(true);
        panel.set_mode(PanelMode::AddHost);
        panel.invoke_take_focus();
        let losses_before_form_tabs = losses.get();
        for _ in 0..24 {
            panel
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                    text: slint::platform::Key::Tab.into(),
                });
            assert!(
                panel.get_holds_focus(),
                "tabbing through form fields and buttons must keep holds-focus"
            );
            assert_eq!(
                losses.get(),
                losses_before_form_tabs,
                "tabbing through the form must not report a focus loss"
            );
        }
        // Leave the form with the key scope focused so hiding the form cannot
        // hide a focused control mid-test.
        panel.invoke_take_focus();
        panel.set_mode(PanelMode::Fleet);

        for _ in 0..12 {
            panel
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                    text: slint::platform::Key::Tab.into(),
                });
            assert!(
                panel.get_holds_focus(),
                "tab traversal must not dismiss the panel"
            );
            panel
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                    text: slint::platform::Key::Return.into(),
                });
            if adds.get() > 0 {
                break;
            }
        }
        assert!(
            adds.get() > 0,
            "the Add host action is reachable by keyboard"
        );
        assert_eq!(losses.get(), 0);

        // The focused Add host link is hidden when the form opens. Its focus
        // scope stays enabled so the focus change clears has-focus; otherwise
        // the stale link keeps holds-focus true after the window deactivates.
        let losses_before_hidden_link = losses.get();
        panel.set_mode(PanelMode::AddHost);
        panel.invoke_take_focus();
        panel
            .window()
            .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(false));
        // The event loop runs change handlers before its next iteration; this
        // flushes the `changed holds-focus` tracker the way the real loop does.
        slint::platform::update_timers_and_animations();
        assert!(
            !panel.get_holds_focus(),
            "a hidden action link must not keep stale focus after the window loses activation"
        );
        assert!(
            losses.get() > losses_before_hidden_link,
            "losing activation after a hidden link was focused is reported as a focus loss"
        );

        // A dismissal resets the Rust view while the panel is hidden. The
        // next render must reset the Slint mode and form too, or the reopened
        // panel shows stale fields whose Apply has no Rust form behind it.
        state.view_mode = ViewMode::AddHost;
        state.form = HostForm::adding();
        state.form.endpoint = "10.0.0.5:11310".to_owned();
        push_view(&mut state, &panel.as_weak());
        assert_eq!(panel.get_mode(), PanelMode::AddHost);
        assert_eq!(panel.get_form_endpoint().as_str(), "10.0.0.5:11310");
        dismiss_state(&mut state);
        render_panel(&mut state, Some(&panel.as_weak()));
        assert_eq!(panel.get_mode(), PanelMode::Fleet);
        assert!(panel.get_form_endpoint().is_empty());
        assert!(panel.get_form_name().is_empty());
    }

    #[test]
    fn live_badge_requires_both_attachment_and_current_snapshot() {
        let connected = ConnectionState::Connected {
            protocol_version: 3,
            daemon_id: "test".to_owned(),
        };
        assert_eq!(
            panel_connection_badge(&connected, false),
            ("Waiting", false)
        );
        assert_eq!(panel_connection_badge(&connected, true), ("Live", true));
        for (state, label) in [
            (ConnectionState::Connecting, "Connecting"),
            (
                ConnectionState::Disconnected {
                    reason: "lost".into(),
                },
                "Offline",
            ),
            (
                ConnectionState::Incompatible {
                    reason: "version".into(),
                },
                "Incompatible",
            ),
        ] {
            assert_eq!(panel_connection_badge(&state, false), (label, false));
            assert_eq!(panel_connection_badge(&state, true), (label, false));
        }
    }

    #[test]
    fn a_healthy_attachment_says_nothing() {
        assert_eq!(
            connection_text(&ConnectionState::Connected {
                protocol_version: 3,
                daemon_id: "abc".to_owned(),
            }),
            "",
            "a line that says nothing is chrome"
        );
    }

    #[test]
    fn the_daemons_identity_is_not_reported() {
        let text = connection_text(&ConnectionState::Connected {
            protocol_version: 3,
            daemon_id: "3f2a9c".to_owned(),
        });
        assert!(
            !text.contains("3f2a9c"),
            "the daemon's identity means nothing to an operator"
        );
    }

    #[test]
    fn the_native_menu_is_detached_only_where_it_would_swallow_the_click() {
        // On macOS a menu attached to the status item is popped by the very
        // click that is supposed to open the pulldown, so it is detached
        // there. Windows and Linux keep theirs, where a right-click reaches
        // it and a left-click does not.
        #[cfg(target_os = "macos")]
        assert!(!platform::native_tray_menu());
        #[cfg(not(target_os = "macos"))]
        assert!(platform::native_tray_menu());
    }

    #[test]
    fn an_attached_daemon_is_connected() {
        let (bridge, messages, state) = bridge_and_state();
        messages
            .send(BridgeMessage::Attached {
                protocol_version: 3,
                daemon_id: "abc".to_owned(),
            })
            .expect("queues the message");
        apply(&bridge, &state);
        assert_eq!(
            state.lock().expect("state lock").connection,
            ConnectionState::Connected {
                protocol_version: 3,
                daemon_id: "abc".to_owned(),
            }
        );
    }

    #[test]
    fn a_failed_attachment_is_disconnected_with_its_reason() {
        let (bridge, messages, state) = bridge_and_state();
        messages
            .send(BridgeMessage::Failed {
                reason: "the client daemon is not running".to_owned(),
            })
            .expect("queues the message");
        apply(&bridge, &state);
        assert_eq!(
            state.lock().expect("state lock").connection,
            ConnectionState::Disconnected {
                reason: "the client daemon is not running".to_owned(),
            }
        );
    }

    #[test]
    fn an_incompatible_daemon_is_not_a_plain_disconnect() {
        let (bridge, messages, state) = bridge_and_state();
        messages
            .send(BridgeMessage::Incompatible {
                reason: "the client daemon speaks local protocol 2".to_owned(),
            })
            .expect("queues the message");
        apply(&bridge, &state);
        let connection = state.lock().expect("state lock").connection.clone();
        assert_eq!(
            connection,
            ConnectionState::Incompatible {
                reason: "the client daemon speaks local protocol 2".to_owned(),
            }
        );
        assert!(
            !matches!(connection, ConnectionState::Disconnected { .. }),
            "a version mismatch must not be reported as a lost connection"
        );
    }

    #[test]
    fn a_shutting_down_daemon_is_disconnected_with_a_shutdown_reason() {
        let (bridge, messages, state) = bridge_and_state();
        messages
            .send(BridgeMessage::ShuttingDown)
            .expect("queues the message");
        apply(&bridge, &state);
        let ConnectionState::Disconnected { reason } =
            state.lock().expect("state lock").connection.clone()
        else {
            panic!("a shutting-down daemon is a disconnect");
        };
        assert!(
            reason.contains("shutting down"),
            "the reason must say what happened: {reason}"
        );
    }

    #[test]
    fn only_a_newer_document_is_applied() {
        let (bridge, messages, state) = bridge_and_state();

        messages
            .send(BridgeMessage::Snapshot {
                snapshot: Box::new(document(5, 2)),
            })
            .expect("queues the document");
        apply(&bridge, &state);
        {
            let state = state.lock().expect("state lock");
            assert_eq!(state.generation, 5);
            assert_eq!(
                state.snapshot.as_ref().expect("a document").systems.len(),
                2
            );
        }

        // The same generation again is dropped: it is not newer.
        messages
            .send(BridgeMessage::Snapshot {
                snapshot: Box::new(document(5, 1)),
            })
            .expect("queues the document");
        apply(&bridge, &state);
        {
            let state = state.lock().expect("state lock");
            assert_eq!(
                state.snapshot.as_ref().expect("a document").systems.len(),
                2,
                "an equal generation must not overwrite the view"
            );
        }

        // An older generation is dropped too.
        messages
            .send(BridgeMessage::Snapshot {
                snapshot: Box::new(document(4, 1)),
            })
            .expect("queues the document");
        apply(&bridge, &state);
        {
            let state = state.lock().expect("state lock");
            assert_eq!(
                state.snapshot.as_ref().expect("a document").systems.len(),
                2,
                "an older generation must not overwrite the view"
            );
        }

        // A newer one is applied.
        messages
            .send(BridgeMessage::Snapshot {
                snapshot: Box::new(document(6, 1)),
            })
            .expect("queues the document");
        apply(&bridge, &state);
        let state = state.lock().expect("state lock");
        assert_eq!(state.generation, 6);
        assert_eq!(
            state.snapshot.as_ref().expect("a document").systems.len(),
            1
        );
    }

    #[test]
    fn the_panel_starts_on_the_fleet_and_hidden() {
        let state = UiState::default();
        assert_eq!(state.view_mode, ViewMode::Fleet);
        assert!(!state.panel_visible);
        assert!(state.panel_position.is_none());
        assert!(state.panel_offset.is_none());
    }

    // ---------------------------------------------------------------------
    // No-document sizing and local redraws.
    // ---------------------------------------------------------------------

    #[test]
    fn a_panel_with_no_document_is_sized_for_what_it_shows() {
        let state = UiState {
            connection: ConnectionState::Disconnected {
                reason: "EOF".to_owned(),
            },
            ..UiState::default()
        };
        let content = content_from_state(&state);
        assert_eq!(content.hosts, 0);
        assert_eq!(content.online_hosts, 0);
        assert_eq!(content.eggpool_rows, 0);
        assert!(!content.about);
        assert!(!content.form);
        assert!(content.status, "the disconnect reason is a visible notice");
        assert!(
            placement::content_height(&content)
                > placement::content_height(&placement::Content::default()),
            "the status line the panel shows is reserved in its height"
        );

        let warned = UiState {
            tray_support: platform::TraySupport::Unavailable {
                reason: "no StatusNotifierItem host".to_owned(),
            },
            ..UiState::default()
        };
        assert!(
            content_from_state(&warned).warning,
            "the tray warning is a notice the state carries"
        );
    }

    #[test]
    fn a_no_document_form_reserves_the_form_height() {
        let fleet_state = UiState::default();
        let form_state = UiState {
            view_mode: ViewMode::AddHost,
            ..UiState::default()
        };
        let fleet = content_from_state(&fleet_state);
        let form = content_from_state(&form_state);
        assert!(!fleet.form);
        assert!(form.form);
        assert!(
            ((placement::content_height(&form) - placement::content_height(&fleet))
                - (placement::metrics::FORM_HEIGHT - placement::box_height(&fleet)))
            .abs()
                < 1e-3,
            "the form takes its own height instead of the fleet's box"
        );
    }

    #[test]
    fn the_about_block_is_reserved_before_a_daemon_round_trip() {
        let closed = UiState::default();
        let mut open = UiState {
            about_visible: true,
            ..UiState::default()
        };
        let closed_content = content_from_state(&closed);
        let open_content = content_from_state(&open);
        assert!(!closed_content.about);
        assert!(open_content.about);
        assert!(
            ((placement::content_height(&open_content)
                - placement::content_height(&closed_content))
                - (placement::metrics::ABOUT_LINES * placement::metrics::ABOUT_LINE
                    + placement::metrics::BODY_SPACING))
                .abs()
                < 1e-3,
            "opening About grows the panel immediately"
        );
        dismiss_state(&mut open);
        assert!(!open.about_visible, "a dismissal closes the attribution");
    }

    #[test]
    fn scheduler_job_rows_key_selection_on_the_exact_job_name() {
        let stem = "nightly-database-backup-with-offsite-retention";
        let first = format!("{stem}-alpha");
        let second = format!("{stem}-beta");
        let display = model::truncate(&first, model::MAX_NAME_CHARS);
        let cron = model::CronView {
            supported: true,
            jobs: vec![
                model::CronJobRow {
                    id: first.clone(),
                    name: display.clone(),
                    state: "idle".to_owned(),
                    outcome: "success".to_owned(),
                    load_gate: None,
                    running: false,
                    deferred: false,
                },
                model::CronJobRow {
                    id: second.clone(),
                    name: display,
                    state: "idle".to_owned(),
                    outcome: "success".to_owned(),
                    load_gate: None,
                    running: false,
                    deferred: false,
                },
            ],
            records: Vec::new(),
            stale: false,
        };
        let selection = Selection {
            selected_id: Some("system-0".to_owned()),
            cron_job: Some(("system-0".to_owned(), second.clone())),
        };
        let rows = scheduler_job_rows(Some(&cron), &selection);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id.as_str(), first.as_str());
        assert_eq!(rows[1].id.as_str(), second.as_str());
        assert_eq!(rows[0].name, rows[1].name);
        assert!(!rows[0].selected);
        assert!(rows[1].selected, "selection matches the exact job identity");
        assert!(
            include_str!("ui/main.slint").contains("root.job-selected(job.id);"),
            "the Slint row forwards the exact identity, not the display label"
        );
    }

    #[test]
    fn header_drag_requires_a_left_press() {
        let source = include_str!("ui/main.slint");
        let moved = source
            .find("moved => {")
            .expect("the header has a moved handler");
        let after = &source[moved..];
        let end = after
            .find("pointer-event")
            .expect("pointer-event follows moved");
        let handler = &after[..end];
        assert!(
            handler.contains("if (self.pressed)"),
            "only a left-button press moves the panel: {handler}"
        );
        assert!(
            handler.contains("root.dragged("),
            "the header still emits its drag delta: {handler}"
        );
    }

    #[test]
    fn the_fleet_and_detail_share_one_height_with_no_document() {
        let fleet = UiState {
            view_mode: ViewMode::Fleet,
            ..UiState::default()
        };
        let detail = UiState {
            view_mode: ViewMode::Detail,
            ..UiState::default()
        };
        assert_eq!(
            content_from_state(&fleet),
            content_from_state(&detail),
            "toggling the view must not move the control under the pointer"
        );
    }

    #[test]
    fn a_retained_document_still_counts_the_fleet_when_disconnected() {
        let state = UiState {
            snapshot: Some(Box::new(document(1, 2))),
            connection: ConnectionState::Disconnected {
                reason: "EOF".to_owned(),
            },
            ..UiState::default()
        };
        let content = content_from_state(&state);
        assert_eq!(content.hosts, 2, "the retained fleet is still shown");
        assert!(content.status, "the disconnect notice is shown above it");
    }

    /// The no-document branch clears every fleet property before returning:
    /// a reattach must not leave the previous daemon's fleet on screen.
    #[test]
    fn a_panel_with_no_document_clears_every_fleet_property() {
        const MARKER: &str = "let Some(model) = model else {";
        const PROPERTIES: [&str; 13] = [
            "set_hosts(",
            "set_detail_host(",
            "set_detail_sections(",
            "set_jobs(",
            "set_cron_records(",
            "set_eggpool_section(",
            "set_eggpool_height(",
            "set_fleet_summary(",
            "set_selected_host_id(",
            "set_status_text(",
            "set_pane_box_height(",
            "set_form_height(",
            "resize_panel(",
        ];

        fn check(source: &str) -> Result<(), String> {
            let source = source.replace("\r\n", "\n");
            let (_, body) = source
                .split_once(MARKER)
                .ok_or("the no-document branch is in render_panel")?;
            let (branch, _) = body
                .split_once("\n    };")
                .ok_or("the no-document branch closes")?;
            let branch = branch
                .strip_suffix("\n        return;")
                .ok_or("the no-document branch returns early")?;
            for property in PROPERTIES {
                if !branch.contains(property) {
                    return Err(format!(
                        "the no-document branch pushes `{property}`: {branch}"
                    ));
                }
            }
            Ok(())
        }

        let source = include_str!("main.rs").replace("\r\n", "\n");
        check(&source).expect("LF source clears every fleet property");
        check(&source.replace('\n', "\r\n")).expect("CRLF source clears every fleet property");

        let (_, body) = source.split_once(MARKER).unwrap();
        let (branch, _) = body.split_once("\n    };").unwrap();
        let fixture = format!("{MARKER}{branch}\n    }};");
        for property in PROPERTIES {
            let missing = fixture.replace(property, "removed(");
            assert!(check(&missing).is_err(), "missing {property} must fail");
            assert!(check(&format!("{missing}\n{property}")).is_err());
            assert!(check(&missing.replace('\n', "\r\n")).is_err());
        }
        assert!(check(&fixture.replace("\n        return;\n    };", "\n    };")).is_err());
    }

    /// The local-only callbacks redraw immediately instead of waiting for the
    /// daemon: a disconnected panel would otherwise never show the change.
    #[test]
    fn the_local_callbacks_redraw_without_a_daemon_round_trip() {
        let source = include_str!("main.rs");
        for callback in [
            "panel.on_host_selected(",
            "panel.on_job_selected(",
            "panel.on_eggpool_toggled(",
            "panel.on_about_requested(",
        ] {
            let start = source
                .find(callback)
                .unwrap_or_else(|| panic!("`{callback}` is wired"));
            let end = source[start..]
                .find("\n    });")
                .unwrap_or_else(|| panic!("`{callback}` has a body"))
                + start;
            let body = &source[start..end];
            assert!(
                body.contains("render_panel("),
                "`{callback}` redraws immediately: {body}"
            );
        }
    }

    /// The pulldown is dismissed when it loses the keyboard focus.
    ///
    /// That is the click away: a menu closes when the operator clicks
    /// somewhere else, and the pulldown is a menu.
    ///
    /// The panel cannot ask the desktop whether the click landed outside
    /// it — it never sees the click at all. What it can see is the keyboard
    /// focus: the window losing its activation takes the focus away from
    /// whatever held it, and nothing in the pulldown holds it afterwards.
    ///
    /// The `.slint` file is what says so, and it says it about **every**
    /// thing that can hold the focus: the scope that handles the keys, the
    /// four fields and four buttons of the two forms, and every action link.
    /// A field or button takes the focus away from the scope, and a click
    /// away with one focused has to dismiss the pulldown too.
    #[test]
    fn the_pulldown_is_dismissed_when_it_loses_the_keyboard_focus() {
        assert!(
            SLINT.contains("out property <bool> holds-focus:"),
            "the pulldown says whether it holds the keyboard focus"
        );
        assert!(
            SLINT.contains("key-handler.has-focus"),
            "the scope that handles the keys holds the focus"
        );
        for control in [
            "add-endpoint-field",
            "add-name-field",
            "add-cancel-button",
            "add-apply-button",
            "edit-endpoint-field",
            "edit-name-field",
            "edit-cancel-button",
            "edit-apply-button",
        ] {
            assert!(
                SLINT.contains(&format!("{control}.has-focus")),
                "the control `{control}` holds the focus too"
            );
        }
        assert!(
            SLINT.contains("focus-on-tab-navigation: root.enabled && root.visible;")
                && SLINT.contains("focus-on-click: root.enabled && root.visible;"),
            "a hidden or disabled link leaves tab/click navigation without disabling its focus scope"
        );
        assert!(
            SLINT.contains("changed holds-focus => {"),
            "the pulldown notices that it lost the focus"
        );
        assert!(
            SLINT.contains("root.focus-left();"),
            "losing the focus is what the Rust side is told"
        );
        assert!(
            SLINT.contains("callback focus-left();"),
            "the Rust side is told when the focus is lost"
        );
    }

    /// The form's fields can only be named if the form is always there.
    ///
    /// A field inside a conditional block cannot be named from the top of
    /// the component, and the pulldown has to name them: the focus is the
    /// pulldown's own answer to "did the operator click away?". So the
    /// form's pane is always in the tree and only its visibility changes.
    #[test]
    fn the_form_is_always_in_the_tree_so_that_its_fields_can_be_named() {
        assert!(
            !SLINT.contains("if root.mode == PanelMode.AddHost"),
            "the form's pane is not a conditional block"
        );
        assert!(
            SLINT.contains("visible: root.mode == PanelMode.AddHost;"),
            "the form's pane is shown while a host is being added"
        );
        assert!(
            SLINT.contains("visible: root.mode == PanelMode.EditHost;"),
            "the form's pane is shown while a host is being edited"
        );
    }

    /// The pulldown has no close control.
    ///
    /// The `×` in the upper right served no function: the tray's click, `Esc`
    /// and a click away all dismiss the pulldown, and a fourth control that
    /// does the same thing is a target the operator can miss. The `Esc` key
    /// still dismisses it.
    #[test]
    fn the_pulldown_has_no_close_control() {
        assert!(!SLINT.contains('×'), "the `×` in the upper right is gone");
        assert!(
            !SLINT.contains("close-touch"),
            "the close control's touch area is gone"
        );
        assert!(
            SLINT.contains("root.close-requested()"),
            "`Esc` still dismisses the pulldown"
        );
    }

    /// The `EggPool` plane is shown in **every** view.
    ///
    /// It is a plane of its own and not one of the selected host's groups, so
    /// it is pinned below the scrolling box: it is not behind the detail view
    /// and it never scrolls out of reach. The footer link that opens and
    /// closes it is in every view too, and the plane is open from the first
    /// frame.
    #[test]
    fn the_eggpool_is_shown_in_every_view() {
        assert!(
            SLINT.contains("in property <DetailSection> eggpool-section"),
            "the panel carries the `EggPool` plane on its own"
        );
        assert!(
            SLINT.contains("height: root.eggpool-height;"),
            "the plane is pinned: the panel is as tall as the plane it shows"
        );
        assert!(
            !SLINT.contains("visible: root.mode == PanelMode.Detail;"),
            "the `EggPool` link is not hidden behind the detail view"
        );
        assert!(
            UiState::default().eggpool_visible,
            "the `EggPool` plane is open from the first frame"
        );
    }

    /// The plane is the operator's service, and the operator turns it off.
    ///
    /// It is shown while it is open, and it is gone when the operator closes
    /// it. A configuration with no `EggPool` entry has no plane at all, and a
    /// panel with no plane carries no gap where one would have been.
    #[test]
    fn the_eggpool_plane_is_a_plane_of_its_own() {
        let eggpool = model::EggpoolView {
            period: gregg::eggpool::EggpoolPeriod::Hour,
            values: vec![("tokens".to_owned(), "1 234".to_owned())],
            health: "ok".to_owned(),
            ready: true,
            error: None,
        };
        let mut state = UiState::default();
        let plane = eggpool_plane(&state, Some(&eggpool)).expect("the plane is shown");
        assert_eq!(plane.heading, "EGGPOOL");
        assert_eq!(
            plane.rows.len(),
            2,
            "the value and the service's own health"
        );
        state.eggpool_visible = false;
        assert!(
            eggpool_plane(&state, Some(&eggpool)).is_none(),
            "the operator closed the plane"
        );
        state.eggpool_visible = true;
        assert!(
            eggpool_plane(&state, None).is_none(),
            "a configuration with no `EggPool` entry has no plane"
        );
    }

    /// The pulldown takes the keyboard focus back when the view changes.
    ///
    /// A field of the form holds the focus for itself, and when the form
    /// goes away the focus goes with it. The pulldown would then believe
    /// it had lost the focus and dismiss itself — so it takes the focus
    /// back.
    #[test]
    fn the_pulldown_takes_the_focus_back_when_the_view_changes() {
        assert!(
            SLINT.contains("public function take-focus() {"),
            "the pulldown can take the focus back"
        );
        assert!(
            SLINT.contains("key-handler.focus();"),
            "the focus goes back to the scope that handles the keys"
        );
    }

    /// A dismissal leaves the fleet view behind it.
    ///
    /// The pulldown is a menu: it comes back to the fleet, not to the
    /// host's detail or to a half-typed form.
    #[test]
    fn a_dismissal_leaves_the_fleet_view_behind_it() {
        let mut state = UiState {
            panel_visible: true,
            view_mode: ViewMode::AddHost,
            form: HostForm {
                endpoint: "host:11310".to_owned(),
                ..HostForm::default()
            },
            ..UiState::default()
        };
        dismiss_state(&mut state);
        assert!(!state.panel_visible, "the pulldown is down");
        assert_eq!(
            state.view_mode,
            ViewMode::Fleet,
            "the fleet is what it comes back to"
        );
        assert!(
            state.form.endpoint.is_empty(),
            "the form is not left half-typed behind the pulldown"
        );
    }

    #[test]
    fn fallback_ignores_automatic_dismiss_and_stale_panel_epoch() {
        let mut state = UiState {
            panel_visible: true,
            panel_epoch: 5,
            tray_support: platform::classify_tray_support(true, false),
            ..UiState::default()
        };
        assert!(!automatic_dismiss_allowed(&state));
        assert!(panel_epoch_is_current(&state, 5));
        state.tray_support = platform::TraySupport::Available;
        assert!(automatic_dismiss_allowed(&state));
        state.selection.cron_job = Some(("host".into(), "job".into()));
        dismiss_state(&mut state);
        assert!(state.selection.cron_job.is_none());
        assert!(!panel_epoch_is_current(&state, 5));
        state.panel_visible = true;
        assert!(!panel_epoch_is_current(&state, 5));
    }

    #[test]
    fn dismiss_releases_both_daemon_display_intents() {
        let (bridge, _, desired) = Bridge::with_publisher_and_desired();
        bridge.set_cron_intent(Some(CronDesired {
            system_id: "host".into(),
            job: "job".into(),
            display_history: 5,
        }));
        bridge.set_eggpool_intent(Some(EggpoolDesired {
            active: true,
            period: gregg::eggpool::EggpoolPeriod::Hour,
            refresh: false,
        }));
        let (before_cron, before_eggpool) = {
            let intent = desired.borrow();
            (intent.cron_revision, intent.eggpool_revision)
        };
        release_panel_intents(&bridge);
        let intent = desired.borrow();
        assert!(intent.cron.is_none() && intent.cron_revision > before_cron);
        assert!(intent.eggpool.is_none() && intent.eggpool_revision > before_eggpool);
    }

    #[test]
    fn releasing_the_cron_intent_clears_the_job_and_the_desired_state() {
        let (bridge, _, desired) = Bridge::with_publisher_and_desired();
        bridge.set_cron_intent(Some(CronDesired {
            system_id: "host".into(),
            job: "job".into(),
            display_history: 5,
        }));
        let before_cron = desired.borrow().cron_revision;
        let mut state = UiState::default();
        state.selection.cron_job = Some(("host".into(), "job".into()));
        release_cron_intent(&mut state, &bridge);
        assert!(state.selection.cron_job.is_none());
        let intent = desired.borrow();
        assert!(intent.cron.is_none() && intent.cron_revision > before_cron);
    }

    /// A desktop with a tray hides the pulldown; one without ends the GUI.
    ///
    /// A hidden pulldown with no tray is an application the operator can no
    /// longer reach, so the rule is the same for a click away as it is for
    /// closing the window.
    #[test]
    fn a_click_away_ends_the_gui_on_a_desktop_with_no_tray() {
        let with_tray = platform::TraySupport::Available;
        let without_tray = platform::TraySupport::Unavailable {
            reason: "no StatusNotifierItem host on this desktop".to_owned(),
        };
        assert_eq!(
            platform::close_action(&with_tray),
            platform::CloseAction::HideToTray,
            "the tray brings the pulldown back"
        );
        assert_eq!(
            platform::close_action(&without_tray),
            platform::CloseAction::Quit,
            "there is nowhere to bring the pulldown back to"
        );
    }

    /// A drag moves the panel and remembers where it went, and the placement
    /// it remembers is **relative to the display's corner**.
    ///
    /// The base of the drag is where the GUI *asked* for the window to be. In
    /// another application's full-screen space macOS draws the window 26
    /// points lower than it was asked to be — and a placement measured from
    /// the window's own report would carry that shift into the memory, so
    /// the pulldown would open a little lower every time and never come
    /// back.
    #[test]
    fn a_drag_remembers_a_relative_placement() {
        // The anchor is the platform's: the top on macOS and Linux, the
        // bottom on Windows. The assertions are about the trailing edge,
        // which is the right edge everywhere.
        let anchor = placement::Anchor::for_platform();
        let area = placement::WorkArea::new(0.0, 0.0, 1920.0, 1080.0);
        // The panel was asked for at the trailing corner.
        let mut state = UiState {
            panel_position: Some((1360.0, 0.0)),
            ..UiState::default()
        };

        let (x, y) = state.drag_panel((1360.0, 0.0), (-200.0, 0.0), (560.0, 520.0), Some(&area));

        assert_eq!((x, y), (1160.0, 0.0), "the panel moved by the drag");
        let offset = state.panel_offset.expect("a placement");
        assert_eq!(
            offset.x, 200.0,
            "the placement is the gap at the trailing edge, not a place"
        );
        assert_eq!(
            area.place(offset, (560.0, 520.0), anchor),
            (1160.0, 0.0),
            "the offset describes the position the drag produced"
        );
        // The same placement, on a display of another size, is the same gap
        // from *that* display's trailing corner.
        let wider = placement::WorkArea::new(0.0, 0.0, 3840.0, 1080.0);
        let (wider_x, _) = wider.place(offset, (560.0, 520.0), anchor);
        assert_eq!(
            wider_x + 560.0,
            wider.right() - 200.0,
            "the gap is measured from the display it is opened on"
        );
    }

    #[test]
    fn automatic_fallback_placement_does_not_manufacture_a_saved_offset() {
        let area = placement::WorkArea::new(0.0, 0.0, 1000.0, 600.0);
        let mut state = UiState::default();
        let position = panel_open_position(&state, (400.0, 400.0), Some(&area)).unwrap();
        state.panel_position = Some((position.x, position.y));
        assert!(state.panel_offset.is_none());
        let _ = state.drag_panel(
            (position.x, position.y),
            (-100.0, 0.0),
            (400.0, 400.0),
            Some(&area),
        );
        assert!(state.panel_offset.is_some());
        state.panel_offset = None;
        assert_eq!(
            panel_open_position(&state, (400.0, 400.0), Some(&area)),
            Some(position)
        );
    }

    /// The drag's base is the position the GUI asked for, so the space's own
    /// shift cannot walk into the memory.
    #[test]
    fn a_drag_does_not_carry_the_space_s_shift_into_the_placement() {
        let anchor = placement::Anchor::for_platform();
        let area = placement::WorkArea::new(0.0, 0.0, 1920.0, 1080.0);
        let mut state = UiState {
            panel_position: Some((1360.0, 0.0)),
            ..UiState::default()
        };
        // The window is drawn 26 points lower than it was asked to be, which
        // is what another application's full-screen space does on macOS.
        let (x, y) = state.drag_panel((1360.0, 0.0), (0.0, 40.0), (560.0, 520.0), Some(&area));

        assert_eq!(
            (x, y),
            (1360.0, 40.0),
            "the drag is measured from the request"
        );
        assert_eq!(
            state.panel_offset,
            Some(area.offset_of((1360.0, 40.0), (560.0, 520.0), anchor)),
            "the remembered placement describes the request"
        );
        assert_ne!(
            state.panel_offset,
            Some(area.offset_of((1360.0, 66.0), (560.0, 520.0), anchor)),
            "the space's own shift is not in the remembered placement"
        );
    }

    /// The two views are the fleet and the selected host's detail, and the
    /// control at the bottom of the pulldown is what moves between them.
    #[test]
    fn the_two_views_toggle_between_each_other() {
        assert_eq!(ViewMode::Fleet.toggled(), ViewMode::Detail);
        assert_eq!(ViewMode::Detail.toggled(), ViewMode::Fleet);
        assert_eq!(ViewMode::Fleet.toggled().toggled(), ViewMode::Fleet);
    }

    /// A form is not one of the two views, and the control does not dismiss
    /// it: the operator's half-typed endpoint is still there.
    #[test]
    fn a_form_is_not_toggled_away() {
        assert_eq!(ViewMode::AddHost.toggled(), ViewMode::AddHost);
        assert_eq!(ViewMode::EditHost.toggled(), ViewMode::EditHost);
    }

    #[test]
    fn a_host_action_names_the_host_by_its_stable_id() {
        let (bridge, messages, state) = bridge_and_state();
        messages
            .send(BridgeMessage::Snapshot {
                snapshot: Box::new(document(1, 2)),
            })
            .expect("queues the document");
        apply(&bridge, &state);
        let state = state.lock().expect("state lock");
        let snapshot = state.snapshot.as_ref().expect("a document");
        let id = snapshot.systems[1].id.clone();
        let target = host_target(&state, &id).expect("the host is found");
        assert_eq!(target.id, id);
        assert!(!target.endpoint.is_empty());
    }

    #[test]
    fn an_action_for_a_host_that_is_gone_finds_nothing() {
        let (bridge, messages, state) = bridge_and_state();
        messages
            .send(BridgeMessage::Snapshot {
                snapshot: Box::new(document(1, 1)),
            })
            .expect("queues the document");
        apply(&bridge, &state);
        let state = state.lock().expect("state lock");
        assert!(host_target(&state, "no-such-host").is_none());
    }

    /// A seam that records what it was asked to do.
    struct RecordingMutations {
        seen: std::sync::Mutex<Vec<hosts::HostMutation>>,
        outcome: Result<String, String>,
    }

    impl RecordingMutations {
        fn new(outcome: Result<&str, &str>) -> Self {
            Self {
                seen: std::sync::Mutex::new(Vec::new()),
                outcome: match outcome {
                    Ok(message) => Ok(message.to_owned()),
                    Err(reason) => Err(reason.to_owned()),
                },
            }
        }
    }

    impl HostMutations for RecordingMutations {
        fn apply(&self, mutation: &hosts::HostMutation) -> Result<String, String> {
            self.seen
                .lock()
                .expect("the recording lock")
                .push(mutation.clone());
            self.outcome.clone()
        }
    }

    /// The state a form starts in, for the edit form of one host.
    fn editing_state(endpoint: &str, name: &str) -> UiState {
        UiState {
            view_mode: ViewMode::EditHost,
            form: HostForm::editing(HostTarget {
                id: "host-1".to_owned(),
                endpoint: endpoint.to_owned(),
                name: (!name.is_empty()).then(|| name.to_owned()),
            }),
            ..UiState::default()
        }
    }

    #[test]
    fn a_rename_is_presented_as_an_in_place_change() {
        let mut state = editing_state("10.0.0.5:11310", "Deadpool");
        state.form.name = "Deadpool Prime".to_owned();
        let view = form_view(&state);
        assert_eq!(view.apply_text, "Save name");
        assert!(
            view.note.contains("in place"),
            "the note says the identity is kept: {}",
            view.note
        );
        assert!(view.can_apply);
    }

    #[test]
    fn an_endpoint_change_is_presented_as_a_replacement() {
        let mut state = editing_state("10.0.0.5:11310", "Deadpool");
        state.form.endpoint = "10.0.0.6:11310".to_owned();
        let view = form_view(&state);
        assert_eq!(
            view.apply_text, "Replace endpoint",
            "the button says what it does"
        );
        assert!(
            view.note.contains("replaces the host") && view.note.contains("identity"),
            "the note says the host is replaced and its identity changes: {}",
            view.note
        );
        assert!(view.can_apply);
    }

    #[test]
    fn an_untouched_edit_form_offers_nothing() {
        let state = editing_state("10.0.0.5:11310", "Deadpool");
        let view = form_view(&state);
        assert!(
            !view.can_apply,
            "a form with nothing to apply must not offer to apply it"
        );
    }

    #[test]
    fn initial_selection_commits_once_and_preserves_a_stale_id() {
        let mut state = UiState::default();
        commit_initial_selection(&mut state, Some("first"));
        assert_eq!(state.selection.selected_id.as_deref(), Some("first"));
        commit_initial_selection(&mut state, Some("second"));
        assert_eq!(
            state.selection.selected_id.as_deref(),
            Some("first"),
            "a later projection must not replace the committed selection"
        );

        let mut stale = UiState::default();
        stale.selection.selected_id = Some("gone".into());
        commit_initial_selection(&mut stale, None);
        assert_eq!(
            stale.selection.selected_id.as_deref(),
            Some("gone"),
            "a temporarily absent host keeps its selection for when it returns"
        );
    }

    #[test]
    fn the_add_form_note_is_single_spaced_and_clear() {
        let state = UiState {
            view_mode: ViewMode::AddHost,
            form: HostForm::adding(),
            ..UiState::default()
        };
        let view = form_view(&state);
        assert!(
            view.note.contains("validated before it is written"),
            "the note explains validation before writing: {}",
            view.note
        );
        assert!(
            !view.note.contains("  "),
            "the note must not contain a run of spaces: {}",
            view.note
        );
    }

    #[test]
    fn the_add_form_needs_an_endpoint_before_it_offers_anything() {
        let mut state = UiState {
            view_mode: ViewMode::AddHost,
            form: HostForm::adding(),
            ..UiState::default()
        };
        assert!(!form_view(&state).can_apply);
        state.form.endpoint = "10.0.0.5:11310".to_owned();
        assert!(form_view(&state).can_apply);
    }

    #[test]
    fn a_refused_mutation_keeps_the_operator_in_the_form() {
        let (bridge, _messages, desired) = Bridge::with_publisher_and_desired();
        let bridge = Arc::new(bridge);
        let manager: Arc<dyn HostMutations + Send + Sync> =
            Arc::new(RecordingMutations::new(Err("the endpoint has no port")));
        let mut state = editing_state("10.0.0.5:11310", "Deadpool");
        state.form.name = "Deadpool Prime".to_owned();
        let panel: slint::Weak<Pulldown> = slint::Weak::default();
        let reload_before = desired.borrow().reload_revision;

        apply_mutation(
            &mut state,
            &manager,
            &bridge,
            &panel,
            &hosts::HostMutation::Rename {
                endpoint: "10.0.0.5:11310".to_owned(),
                name: Some("Deadpool Prime".to_owned()),
            },
        );

        assert_eq!(state.panel_message, "the endpoint has no port");
        assert!(state.panel_message_is_error, "the refusal is marked as one");
        assert_eq!(
            state.view_mode,
            ViewMode::EditHost,
            "the operator stays in the form so the mistake can be corrected"
        );
        assert_eq!(
            desired.borrow().reload_revision,
            reload_before,
            "a refused mutation must not ask the daemon to reload"
        );
    }

    #[test]
    fn an_applied_mutation_returns_to_the_fleet_and_asks_for_a_reload() {
        let (bridge, _messages, desired) = Bridge::with_publisher_and_desired();
        let bridge = Arc::new(bridge);
        let manager: Arc<dyn HostMutations + Send + Sync> =
            Arc::new(RecordingMutations::new(Ok("added 10.0.0.6:11310")));
        let mut state = UiState {
            view_mode: ViewMode::AddHost,
            form: HostForm::adding(),
            ..UiState::default()
        };
        state.form.endpoint = "10.0.0.6:11310".to_owned();
        state.selection.cron_job = Some(("10.0.0.5:11310".into(), "backup".into()));
        bridge.set_cron_intent(Some(CronDesired {
            system_id: "10.0.0.5:11310".into(),
            job: "backup".into(),
            display_history: CRON_DISPLAY_HISTORY,
        }));
        let (reload_before, cron_before) = {
            let intent = desired.borrow();
            (intent.reload_revision, intent.cron_revision)
        };
        let panel: slint::Weak<Pulldown> = slint::Weak::default();

        apply_mutation(
            &mut state,
            &manager,
            &bridge,
            &panel,
            &hosts::HostMutation::Add {
                endpoint: "10.0.0.6:11310".to_owned(),
                name: None,
            },
        );

        assert_eq!(state.panel_message, "added 10.0.0.6:11310");
        assert!(!state.panel_message_is_error);
        assert_eq!(state.view_mode, ViewMode::Fleet);
        assert!(
            state.selection.cron_job.is_none(),
            "a successful mutation releases the open cron job"
        );
        let intent = desired.borrow();
        assert!(
            intent.reload_revision > reload_before,
            "the daemon has to re-read the configuration at its own reload boundary"
        );
        assert!(
            intent.cron.is_none() && intent.cron_revision > cron_before,
            "the daemon is told to stop transmitting the closed job's records"
        );
    }

    #[test]
    fn a_seam_that_says_nothing_still_says_what_was_attempted() {
        let (bridge, _messages, _desired) = Bridge::with_publisher_and_desired();
        let bridge = Arc::new(bridge);
        let manager: Arc<dyn HostMutations + Send + Sync> =
            Arc::new(RecordingMutations::new(Ok("")));
        let mut state = UiState::default();
        state.selection.cron_job = Some(("10.0.0.5:11310".into(), "backup".into()));
        let panel: slint::Weak<Pulldown> = slint::Weak::default();

        apply_mutation(
            &mut state,
            &manager,
            &bridge,
            &panel,
            &hosts::HostMutation::Remove {
                endpoint: "10.0.0.5:11310".to_owned(),
            },
        );

        assert_eq!(state.panel_message, "remove 10.0.0.5:11310");
        assert!(
            state.selection.cron_job.is_none(),
            "a successful direct removal releases the open cron job too"
        );
    }

    #[test]
    fn placement_report_keeps_source_and_position_for_both_sources() {
        let area = placement::WorkArea {
            left: 8.0,
            top: 36.0,
            width: 3824.0,
            height: 1036.0,
        };
        let position = slint::LogicalPosition::new(10.0, 20.0);
        let size = slint::LogicalSize::new(300.0, 400.0);
        let anchored = placement_report_lines(true, position, size, Some(&area));
        assert_eq!(
            anchored,
            vec![
                "gregg-gui: placement-source=macos-cursor-visible-frame".to_owned(),
                "gregg-gui: pulldown=placed x=10 y=20 width=300 height=400 area=8,36,3824x1036"
                    .to_owned(),
            ]
        );
        let fallback = placement_report_lines(false, position, size, Some(&area));
        assert_eq!(
            fallback,
            vec![
                "gregg-gui: placement-source=monitor-corner-approximation".to_owned(),
                "gregg-gui: pulldown=placed x=10 y=20 width=300 height=400 area=8,36,3824x1036"
                    .to_owned(),
            ]
        );
        assert!(placement_report_lines(true, position, size, None).is_empty());
    }
}
