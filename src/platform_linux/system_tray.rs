//! KDE/freedesktop StatusNotifierItem backend over direct D-Bus 1.0 (`super::dbus`).
//!
//! Eliminates `ksni` and `zbus` on Linux while serving `org.kde.StatusNotifierItem`
//! at `/StatusNotifierItem` and `com.canonical.dbusmenu` at `/MenuBar`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc as async_mpsc;

use crate::system_tray::{TrayError, TrayEvent, TrayOptions};

use super::dbus::{Decoder, Encoder, Message, SessionBus};

const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";
const SNI_PATH: &str = "/StatusNotifierItem";
const SNI_IFACE: &str = "org.kde.StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const MENU_IFACE: &str = "com.canonical.dbusmenu";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const INTROSPECT_IFACE: &str = "org.freedesktop.DBus.Introspectable";

pub(crate) struct Item {
    options: TrayOptions,
    actions: SyncSender<TrayEvent>,
    online: Arc<AtomicBool>,
}

impl Item {
    fn action(&self, event: TrayEvent) {
        let _ = self.actions.try_send(event);
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.action(TrayEvent::Activate);
    }

    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        self.action(TrayEvent::OpenDashboard);
    }

    fn menu_click(&mut self, id: i32) {
        match id {
            1 => self.action(TrayEvent::Activate),
            2 => self.action(TrayEvent::OpenDashboard),
            3 => self.action(TrayEvent::Quit),
            _ => {}
        }
    }

    fn watcher_online(&self) {
        self.online.store(true, Ordering::Release);
    }

    fn watcher_offline(&self) -> bool {
        self.online.store(false, Ordering::Release);
        true // Keep the registration alive so a restarted shell can reclaim it.
    }
}

pub(crate) struct Handle {
    bus: SessionBus,
    item: Arc<Mutex<Item>>,
    task: tokio::task::JoinHandle<()>,
    actions: Mutex<Receiver<TrayEvent>>,
    online: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
}

fn encode_sni_property(item: &Item, prop: &str, enc: &mut Encoder) -> bool {
    match prop {
        "Category" => {
            enc.push_variant("s", |v| v.push_str("ApplicationStatus"));
            true
        }
        "Id" => {
            enc.push_variant("s", |v| v.push_str(&item.options.id));
            true
        }
        "Title" => {
            enc.push_variant("s", |v| v.push_str(&item.options.title));
            true
        }
        "Status" => {
            enc.push_variant("s", |v| v.push_str("Active"));
            true
        }
        "WindowId" => {
            enc.push_variant("u", |v| v.push_u32(0));
            true
        }
        "IconName" | "OverlayIconName" | "AttentionIconName" | "AttentionMovieName" => {
            enc.push_variant("s", |v| v.push_str(""));
            true
        }
        "IconPixmap" => {
            enc.push_variant("a(iiay)", |v| {
                v.push_array(8, |arr| {
                    arr.push_struct(|s| {
                        s.push_i32(i32::from(item.options.size));
                        s.push_i32(i32::from(item.options.size));
                        s.push_bytes(&item.options.argb);
                    });
                });
            });
            true
        }
        "OverlayIconPixmap" | "AttentionIconPixmap" => {
            enc.push_variant("a(iiay)", |v| v.push_array(8, |_| {}));
            true
        }
        "ToolTip" => {
            enc.push_variant("(sa(iiay)ss)", |v| {
                v.push_struct(|s| {
                    s.push_str("");
                    s.push_array(8, |_| {});
                    s.push_str(&item.options.title);
                    s.push_str(&item.options.labels.description);
                });
            });
            true
        }
        "Menu" => {
            enc.push_variant("o", |v| v.push_str(MENU_PATH));
            true
        }
        "ItemIsMenu" => {
            enc.push_variant("b", |v| v.push_bool(false));
            true
        }
        _ => false,
    }
}

fn encode_sni_all_props(item: &Item) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_array(8, |arr| {
        for prop in [
            "Category",
            "Id",
            "Title",
            "Status",
            "WindowId",
            "IconName",
            "IconPixmap",
            "ToolTip",
            "Menu",
            "ItemIsMenu",
        ] {
            arr.push_struct(|entry| {
                entry.push_str(prop);
                let _ = encode_sni_property(item, prop, entry);
            });
        }
    });
    enc.into_bytes()
}

fn encode_menu_layout(item: &Item) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u32(1); // revision
    enc.push_struct(|root| {
        root.push_i32(0); // root id
        root.push_array(8, |props| {
            props.push_struct(|p| {
                p.push_str("children-display");
                p.push_variant("s", |v| v.push_str("submenu"));
            });
        });
        root.push_array(4, |children| {
            for (id, label) in [
                (1i32, item.options.labels.activate.as_str()),
                (2i32, item.options.labels.open_dashboard.as_str()),
                (3i32, item.options.labels.quit.as_str()),
            ] {
                children.push_variant("(ia{sv}av)", |v| {
                    v.push_struct(|node| {
                        node.push_i32(id);
                        node.push_array(8, |p| {
                            p.push_struct(|e| {
                                e.push_str("label");
                                e.push_variant("s", |lv| lv.push_str(label));
                            });
                            p.push_struct(|e| {
                                e.push_str("enabled");
                                e.push_variant("b", |bv| bv.push_bool(true));
                            });
                            p.push_struct(|e| {
                                e.push_str("visible");
                                e.push_variant("b", |bv| bv.push_bool(true));
                            });
                        });
                        node.push_array(4, |_| {});
                    });
                });
            }
        });
    });
    enc.into_bytes()
}

async fn handle_sni_call(
    bus: &SessionBus,
    item: &Arc<Mutex<Item>>,
    msg: &Message,
    iface: &str,
    member: &str,
) -> bool {
    match (iface, member) {
        (PROPS_IFACE, "Get") => {
            let mut dec = Decoder::new(&msg.body, msg.endian);
            if let (Ok(_ifname), Ok(prop)) = (dec.read_str(), dec.read_str()) {
                let mut enc = Encoder::new();
                let found = {
                    let guard = item
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    encode_sni_property(&guard, &prop, &mut enc)
                };
                if found {
                    let _ = bus.send_reply(msg, "v", &enc.into_bytes()).await;
                    return true;
                }
            }
            false
        }
        (PROPS_IFACE, "GetAll") => {
            let body = {
                let guard = item
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                encode_sni_all_props(&guard)
            };
            let _ = bus.send_reply(msg, "a{sv}", &body).await;
            true
        }
        (SNI_IFACE, "Activate") => {
            let mut dec = Decoder::new(&msg.body, msg.endian);
            let x = dec.read_i32().unwrap_or(0);
            let y = dec.read_i32().unwrap_or(0);
            item.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .activate(x, y);
            let _ = bus.send_reply(msg, "", &[]).await;
            true
        }
        (SNI_IFACE, "SecondaryActivate") => {
            let mut dec = Decoder::new(&msg.body, msg.endian);
            let x = dec.read_i32().unwrap_or(0);
            let y = dec.read_i32().unwrap_or(0);
            item.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .secondary_activate(x, y);
            let _ = bus.send_reply(msg, "", &[]).await;
            true
        }
        _ => false,
    }
}

async fn handle_menu_call(
    bus: &SessionBus,
    item: &Arc<Mutex<Item>>,
    msg: &Message,
    iface: &str,
    member: &str,
) -> bool {
    match (iface, member) {
        (MENU_IFACE, "GetLayout") => {
            let body = {
                let guard = item
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                encode_menu_layout(&guard)
            };
            let _ = bus.send_reply(msg, "u(ia{sv}av)", &body).await;
            true
        }
        (MENU_IFACE, "Event") => {
            let mut dec = Decoder::new(&msg.body, msg.endian);
            if let (Ok(id), Ok(event_id)) = (dec.read_i32(), dec.read_str()) {
                if event_id == "clicked" {
                    item.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .menu_click(id);
                }
            }
            let _ = bus.send_reply(msg, "", &[]).await;
            true
        }
        (MENU_IFACE, "AboutToShow") => {
            let mut enc = Encoder::new();
            enc.push_bool(false);
            let _ = bus.send_reply(msg, "b", &enc.into_bytes()).await;
            true
        }
        (PROPS_IFACE, "GetAll") => {
            let mut enc = Encoder::new();
            enc.push_array(8, |arr| {
                arr.push_struct(|e| {
                    e.push_str("Version");
                    e.push_variant("u", |v| v.push_u32(3));
                });
                arr.push_struct(|e| {
                    e.push_str("TextDirection");
                    e.push_variant("s", |v| v.push_str("ltr"));
                });
                arr.push_struct(|e| {
                    e.push_str("Status");
                    e.push_variant("s", |v| v.push_str("normal"));
                });
            });
            let _ = bus.send_reply(msg, "a{sv}", &enc.into_bytes()).await;
            true
        }
        _ => false,
    }
}

async fn handle_method_call(bus: &SessionBus, item: &Arc<Mutex<Item>>, msg: &Message) {
    let iface = msg.interface.as_deref().unwrap_or("");
    let member = msg.member.as_deref().unwrap_or("");
    let path = msg.path.as_deref().unwrap_or("");

    if iface == INTROSPECT_IFACE && member == "Introspect" {
        let mut enc = Encoder::new();
        enc.push_str("<node/>");
        let _ = bus.send_reply(msg, "s", &enc.into_bytes()).await;
        return;
    }

    let handled = if path == SNI_PATH {
        handle_sni_call(bus, item, msg, iface, member).await
    } else if path == MENU_PATH {
        handle_menu_call(bus, item, msg, iface, member).await
    } else {
        false
    };
    if !handled {
        let _ = bus
            .send_error(
                msg,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "Unknown method",
            )
            .await;
    }
}

async fn register_with_watcher(bus: &SessionBus) -> Result<(), TrayError> {
    let mut enc = Encoder::new();
    enc.push_str(SNI_PATH);
    bus.call(
        WATCHER_NAME,
        WATCHER_PATH,
        WATCHER_IFACE,
        "RegisterStatusNotifierItem",
        "s",
        &enc.into_bytes(),
    )
    .await
    .map(|_| ())
    .map_err(|_| TrayError::Unavailable)
}

pub(crate) async fn register(options: TrayOptions) -> Result<Handle, TrayError> {
    crate::async_engine::RuntimeHandle::current().map_err(|_| TrayError::Unavailable)?;
    let (sender, actions) = mpsc::sync_channel(16);
    let online = Arc::new(AtomicBool::new(true));
    let closed = Arc::new(AtomicBool::new(false));
    let item = Arc::new(Mutex::new(Item {
        options,
        actions: sender,
        online: Arc::clone(&online),
    }));

    let (call_tx, mut call_rx) = async_mpsc::unbounded_channel();
    let bus = crate::async_engine::timeout(
        std::time::Duration::from_secs(2),
        SessionBus::connect(Some(call_tx)),
    )
    .await
    .map_err(|_| TrayError::Unavailable)?
    .map_err(|_| TrayError::Unavailable)?;

    let mut signals = bus.subscribe_signals();
    let _ = bus
        .add_match(&format!(
            "type='signal',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{WATCHER_NAME}'"
        ))
        .await;

    crate::async_engine::timeout(
        std::time::Duration::from_secs(2),
        register_with_watcher(&bus),
    )
    .await
    .map_err(|_| TrayError::Unavailable)??;

    let task_bus = bus.clone();
    let task_item = Arc::clone(&item);
    let task_closed = Arc::clone(&closed);
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(call) = call_rx.recv() => {
                    handle_method_call(&task_bus, &task_item, &call).await;
                }
                Some(sig) = signals.recv() => {
                    if sig.member.as_deref() == Some("NameOwnerChanged") {
                        let mut dec = Decoder::new(&sig.body, sig.endian);
                        if let (Ok(name), Ok(_old), Ok(new_owner)) =
                            (dec.read_str(), dec.read_str(), dec.read_str())
                        {
                            if name == WATCHER_NAME {
                                if new_owner.is_empty() {
                                    let keep = task_item
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .watcher_offline();
                                    if !keep {
                                        break;
                                    }
                                } else if register_with_watcher(&task_bus).await.is_ok() {
                                    task_item
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .watcher_online();
                                }
                            }
                        }
                    }
                }
                else => break,
            }
        }
        task_closed.store(true, Ordering::Release);
    });

    Ok(Handle {
        bus,
        item,
        task,
        actions: Mutex::new(actions),
        online,
        closed,
    })
}

impl Handle {
    pub(crate) fn is_online(&self) -> bool {
        self.online.load(Ordering::Acquire) && !self.closed.load(Ordering::Acquire)
    }

    pub(crate) fn try_event(&self) -> Option<TrayEvent> {
        self.actions.lock().ok()?.try_recv().ok()
    }

    pub(crate) async fn set_title(&self, title: &str) -> Result<(), TrayError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(TrayError::Unavailable);
        }
        {
            let mut guard = self
                .item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.options.title = title.to_owned();
        }
        crate::async_engine::timeout(
            std::time::Duration::from_secs(2),
            self.bus
                .emit_signal(SNI_PATH, SNI_IFACE, "NewTitle", "", &[]),
        )
        .await
        .map_err(|_| TrayError::Unavailable)?
        .map_err(|_| TrayError::Unavailable)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.task.abort();
        self.bus.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_host_returns_unavailable_on_an_isolated_session_bus() {
        const MARKER: &str = "KERNAL_TEST_TRAY_NO_HOST";
        if std::env::var_os(MARKER).is_none() {
            let status = std::process::Command::new("dbus-run-session")
                .arg("--")
                .arg(crate::NormalizedPath::current_exe().unwrap())
                .args([
                    "--exact",
                    "platform_linux::system_tray::tests::missing_host_returns_unavailable_on_an_isolated_session_bus",
                ])
                .env(MARKER, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let runtime = crate::async_engine::RuntimeBuilder::current_thread()
            .enable_all()
            .build()
            .unwrap();
        let options = TrayOptions::new("test.tray", "Test", 1, vec![255; 4]).unwrap();
        let started = std::time::Instant::now();
        assert!(matches!(
            runtime
                .run_within(
                    crate::system_tray::TrayHandle::register(options),
                    std::time::Duration::from_secs(60),
                )
                .expect("test runtime budget"),
            Err(TrayError::Unavailable)
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[test]
    fn host_loss_and_recovery_control_visibility_without_queued_events() {
        let (actions, receiver) = mpsc::sync_channel(1);
        let online = Arc::new(AtomicBool::new(true));
        let mut item = Item {
            options: TrayOptions::new("test.tray", "Test", 1, vec![255; 4]).unwrap(),
            actions,
            online: online.clone(),
        };
        item.activate(0, 0);
        item.activate(0, 0); // Full action queue never blocks a desktop callback.
        assert_eq!(receiver.try_recv().unwrap(), TrayEvent::Activate);
        assert!(item.watcher_offline());
        assert!(!online.load(Ordering::Acquire));
        item.watcher_online();
        assert!(online.load(Ordering::Acquire));
    }
}
