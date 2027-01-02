//! The icon and its menu on Linux, over the StatusNotifierItem D-Bus interface: the desktop's
//! tray draws them, so no GTK is needed. GNOME has no such tray unless an extension adds one.
//! The bus is served on its own thread, so nothing here holds the window up, and a system
//! without a session bus just has no icon.

use std::collections::HashMap;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use zbus::export::futures_core::Stream;
use zbus::object_server::SignalEmitter;
use zbus::proxy::CacheProperties;
use zbus::{OwnedObjectPath, OwnedVariant, Variant};

use super::{TrayCommand, sni};
use crate::app::update_offer::Label;

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
/// How long the bus gets for one answer.
const ANSWER: Duration = Duration::from_secs(5);
/// The pixels of the desktop app's tray picture, four bytes each, row by row.
const PICTURE: &[u8] = include_bytes!("icon.rgba");
const PICTURE_SIDE: i32 = 32;

#[derive(Debug, thiserror::Error)]
#[error("Could not start the tray thread: {0}")]
pub struct TrayError(#[from] std::io::Error);

type Sender = Arc<dyn Fn(TrayCommand) + Send + Sync>;
type Properties = HashMap<String, Variant<'static>>;
type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

struct Shared {
    open: String,
    quit: String,
    send: Sender,
    shown: AtomicBool,
    /// The entry about a new version, and how often the menu changed.
    update: Mutex<(Option<Label>, u32)>,
}

impl Shared {
    fn entries(&self) -> (u32, Vec<sni::Entry>) {
        let held = self.update.lock().unwrap_or_else(PoisonError::into_inner);
        let entries = sni::entries(&self.open, &self.quit, held.0.as_ref());
        (held.1, entries)
    }

    fn choose(&self, id: i32, event: &str) {
        if let Some(command) = sni::chosen(id, event) {
            (self.send)(command);
        }
    }

    fn set_shown(&self, shown: bool) {
        if sni::lost(self.shown.swap(shown, Ordering::Relaxed), shown) {
            (self.send)(TrayCommand::Lost);
        }
    }
}

enum Event {
    Menu,
    /// The watcher went or came, so the icon has to be handed to the new one.
    Watcher,
    Host,
    Stop,
}

/// Dropping it takes the icon away.
pub struct TrayIcon {
    shared: Arc<Shared>,
    events: UnboundedSender<Event>,
}

impl TrayIcon {
    /// Returns at once: the icon shows when the desktop's tray has taken it.
    pub fn create(
        open: &str,
        quit: &str,
        send: impl Fn(TrayCommand) + Send + Sync + 'static,
    ) -> Result<Self, TrayError> {
        let shared = Arc::new(Shared {
            open: open.to_owned(),
            quit: quit.to_owned(),
            send: Arc::new(send),
            shown: AtomicBool::new(false),
            update: Mutex::default(),
        });
        let (events, received) = unbounded_channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (served, sender) = (Arc::clone(&shared), events.clone());
        std::thread::Builder::new()
            .name("tray".to_owned())
            .spawn(move || {
                // No session bus, or one that does not answer: there is no icon then.
                let _ = runtime.block_on(serve(&served, sender, received));
                served.set_shown(false);
            })?;
        Ok(Self { shared, events })
    }

    pub fn set_update(&self, label: Option<&Label>) {
        {
            let update = &self.shared.update;
            let mut held = update.lock().unwrap_or_else(PoisonError::into_inner);
            if held.0.as_ref() == label {
                return;
            }
            *held = (label.cloned(), held.1.wrapping_add(1));
        }
        let _ = self.events.send(Event::Menu);
    }

    pub fn is_shown(&self) -> bool {
        self.shared.shown.load(Ordering::Relaxed)
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        // The thread sees this and drops its connection; nobody waits for it.
        self.shared.shown.store(false, Ordering::Relaxed);
        let _ = self.events.send(Event::Stop);
    }
}

async fn answer<T>(wait: impl Future<Output = zbus::Result<T>>) -> zbus::Result<T> {
    let late = || zbus::Error::Failure("The session bus did not answer".to_owned());
    tokio::time::timeout(ANSWER, wait)
        .await
        .map_err(|_| late())?
}

/// Sends `event` for every item of `stream`.
fn forward<S>(mut stream: S, events: UnboundedSender<Event>, event: fn() -> Event)
where
    S: Stream + Unpin + Send + 'static,
    S::Item: Send,
{
    tokio::spawn(async move {
        while poll_fn(|cx| Pin::new(&mut stream).poll_next(cx))
            .await
            .is_some()
        {
            if events.send(event()).is_err() {
                return;
            }
        }
        // The bus is gone.
        let _ = events.send(Event::Stop);
    });
}

async fn serve(
    shared: &Arc<Shared>,
    events: UnboundedSender<Event>,
    mut received: UnboundedReceiver<Event>,
) -> zbus::Result<()> {
    let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    let connection = zbus::connection::Builder::session()
        .name(name.as_str())
        .serve_at(ITEM_PATH, Item(Arc::clone(shared)))
        .serve_at(MENU_PATH, Menu(Arc::clone(shared)));
    let connection = answer(connection.build()).await?;
    let watcher: zbus::Proxy<'static> = answer(
        zbus::proxy::Builder::new(&connection)
            .destination(WATCHER)
            .path(WATCHER_PATH)
            .interface(WATCHER)
            .cache_properties(CacheProperties::No)
            .build(),
    )
    .await?;
    // Listens before it asks, so that no change falls between.
    let owners = answer(watcher.receive_owner_changed()).await?;
    forward(owners, events.clone(), || Event::Watcher);
    let signals = answer(watcher.receive_all_signals()).await?;
    forward(signals, events, || Event::Host);

    let mut registered = false;
    let mut event = Event::Watcher;
    loop {
        match event {
            Event::Stop => return Ok(()),
            Event::Menu => {
                let menu = connection.object_server().interface::<_, Menu>(MENU_PATH);
                let emitter = menu.await?;
                let revision = shared.entries().0;
                let told = Menu::layout_updated(emitter.signal_emitter(), revision, sni::ROOT);
                answer(told).await?;
            }
            Event::Watcher | Event::Host => {
                if matches!(event, Event::Watcher) || !registered {
                    // Fails while no watcher runs.
                    let item = (name.as_str(),);
                    let register = watcher.call_method("RegisterStatusNotifierItem", &item);
                    registered = answer(register).await.is_ok();
                }
                let host = watcher.get_property::<bool>("IsStatusNotifierHostRegistered");
                shared.set_shown(sni::shows(registered, answer(host).await.ok()));
            }
        }
        let Some(next) = received.recv().await else {
            return Ok(());
        };
        event = next;
    }
}

fn pixmaps() -> Pixmaps {
    vec![(PICTURE_SIDE, PICTURE_SIDE, sni::argb_pixels(PICTURE))]
}

struct Item(Arc<Shared>);

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    fn activate(&self, _x: i32, _y: i32) {
        (self.0.send)(TrayCommand::Open);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        (self.0.send)(TrayCommand::Open);
    }

    /// The host draws the menu of `Menu` itself.
    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "ortres"
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        "Ortres"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Pixmaps {
        pixmaps()
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Pixmaps, String, String) {
        (
            String::new(),
            Vec::new(),
            "Ortres".to_owned(),
            String::new(),
        )
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> zbus::fdo::Result<OwnedObjectPath> {
        OwnedObjectPath::try_from(MENU_PATH)
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
    }
}

fn root() -> Properties {
    HashMap::from([("children-display".to_owned(), Variant::from("submenu"))])
}

fn properties(entry: &sni::Entry) -> Properties {
    if entry.separator {
        return HashMap::from([("type".to_owned(), Variant::from("separator"))]);
    }
    HashMap::from([
        ("label".to_owned(), Variant::from(entry.label.clone())),
        ("enabled".to_owned(), Variant::from(entry.enabled)),
    ])
}

struct Menu(Arc<Shared>);

impl Menu {
    /// Every entry with its properties, the root first.
    fn all(&self) -> (u32, Vec<(i32, Properties)>) {
        let (revision, entries) = self.0.entries();
        let below = entries.iter().map(|entry| (entry.id, properties(entry)));
        let all = std::iter::once((sni::ROOT, root())).chain(below).collect();
        (revision, all)
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> zbus::fdo::Result<(u32, (i32, Properties, Vec<Variant<'static>>))> {
        let (revision, mut all) = self.all();
        let unknown = || zbus::fdo::Error::InvalidArgs("No such menu entry".to_owned());
        let at = all.iter().position(|(id, _)| *id == parent_id);
        let (id, held) = all.remove(at.ok_or_else(unknown)?);
        let children = if id == sni::ROOT && recursion_depth != 0 {
            all.into_iter()
                .map(|(id, held)| Variant::new((id, held, Vec::<Variant<'static>>::new())))
                .collect()
        } else {
            Vec::new()
        };
        Ok((revision, (id, held, children)))
    }

    /// No ids asks for all of them.
    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, Properties)> {
        let mut all = self.all().1;
        all.retain(|(id, _)| ids.is_empty() || ids.contains(id));
        all
    }

    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<OwnedVariant> {
        let found = self.all().1.into_iter().find(|(held, _)| *held == id);
        found
            .and_then(|(_, mut held)| held.remove(name))
            .and_then(|value| OwnedVariant::try_from(value).ok())
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("No such property".to_owned()))
    }

    fn event(&self, id: i32, event_id: &str, _data: Variant<'_>, _timestamp: u32) {
        self.0.choose(id, event_id);
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedVariant, u32)>) -> Vec<i32> {
        for (id, event, _, _) in events {
            self.0.choose(id, &event);
        }
        Vec::new()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }
}
