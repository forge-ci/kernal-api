//! XDG `GlobalShortcuts` portal backend (KDE Plasma 6, GNOME 48+, wlroots portals).
//!
//! Works on Wayland and X11 sessions alike via direct D-Bus 1.0 session socket
//! framing (`super::dbus`), eliminating `zbus`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc::Sender;

use crate::global_hotkey::{Chord, HotkeyError, HotkeyEvent, HotkeyOptions, Key};

use super::dbus::{Decoder, Encoder, SessionBus, Value};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQ_IFACE: &str = "org.freedesktop.portal.Request";

pub(crate) struct Handle {
    task: tokio::task::JoinHandle<()>,
    bus: std::panic::AssertUnwindSafe<SessionBus>,
    active: Arc<AtomicBool>,
}

impl Handle {
    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
}

impl Drop for Handle {
    // Closing the bus ends the portal session and releases the binding.
    fn drop(&mut self) {
        self.task.abort();
        self.bus.0.close();
    }
}

fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "kernal_api_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

pub(crate) fn trigger(chord: &Chord) -> String {
    let m = chord.modifiers;
    let mut out = String::new();
    for (on, name) in [
        (m.ctrl, "CTRL+"),
        (m.alt, "ALT+"),
        (m.shift, "SHIFT+"),
        (m.meta, "LOGO+"),
    ] {
        if on {
            out.push_str(name);
        }
    }
    match chord.key {
        Key::Char(c) => out.push(c),
        Key::Space => out.push_str("space"),
        Key::Enter => out.push_str("Return"),
        Key::Escape => out.push_str("Escape"),
        Key::Tab => out.push_str("Tab"),
        Key::Function(n) => out.push_str(&format!("F{n}")),
    }
    out
}

/// Call a portal method that answers through an `org.freedesktop.portal.Request` signal.
async fn portal_request(
    bus: &SessionBus,
    method: &str,
    handle_token: &str,
    signature: &str,
    body: &[u8],
) -> Result<HashMap<String, Value>, HotkeyError> {
    let sender = bus
        .unique_name()
        .trim_start_matches(':')
        .replace('.', "_");
    let req_path = format!("{PATH}/request/{sender}/{handle_token}");
    let rule = format!(
        "type='signal',interface='{REQ_IFACE}',member='Response',path='{req_path}'"
    );
    let mut signals = bus.subscribe_signals();
    bus.add_match(&rule)
        .await
        .map_err(|_| HotkeyError::Unavailable)?;
    bus.call(DEST, PATH, IFACE, method, signature, body)
        .await
        .map_err(|_| HotkeyError::Unavailable)?;
    while let Some(msg) = signals.recv().await {
        if msg.path.as_deref() == Some(req_path.as_str())
            && msg.interface.as_deref() == Some(REQ_IFACE)
            && msg.member.as_deref() == Some("Response")
        {
            let mut dec = Decoder::new(&msg.body, msg.endian);
            let code = dec.read_u32().map_err(|_| HotkeyError::Unavailable)?;
            let results = dec.read_dict_sv().map_err(|_| HotkeyError::Unavailable)?;
            return match code {
                0 => Ok(results),
                1 => Err(HotkeyError::Conflict),
                _ => Err(HotkeyError::Unavailable),
            };
        }
    }
    Err(HotkeyError::Unavailable)
}

pub(crate) async fn register(
    options: HotkeyOptions,
    events: Sender<HotkeyEvent>,
) -> Result<Handle, HotkeyError> {
    let bus = SessionBus::connect(None)
        .await
        .map_err(|_| HotkeyError::Unavailable)?;

    let create_token = token();
    // KDE files the binding under this token, so it must be stable across runs to persist.
    let session_token = options.id.replace(['.', '-'], "_");
    let mut create_enc = Encoder::new();
    let ct_ref = create_token.as_str();
    let st_ref = session_token.as_str();
    let write_ct = |e: &mut Encoder| e.push_str(ct_ref);
    let write_st = |e: &mut Encoder| e.push_str(st_ref);
    create_enc.push_dict_sv(&[
        ("handle_token", "s", &write_ct),
        ("session_handle_token", "s", &write_st),
    ]);
    let created = portal_request(
        &bus,
        "CreateSession",
        &create_token,
        "a{sv}",
        &create_enc.into_bytes(),
    )
    .await?;
    let session = match created.get("session_handle") {
        Some(Value::Str(s) | Value::ObjectPath(s)) => s.clone(),
        _ => return Err(HotkeyError::Unavailable),
    };

    let trig = trigger(&options.chord);
    let bind_token = token();
    let mut bind_enc = Encoder::new();
    bind_enc.push_str(&session);
    bind_enc.push_array(8, |arr| {
        arr.push_struct(|pair| {
            pair.push_str(&options.id);
            let desc = options.description.as_str();
            let trig_ref = trig.as_str();
            let write_desc = |e: &mut Encoder| e.push_str(desc);
            let write_trig = |e: &mut Encoder| e.push_str(trig_ref);
            pair.push_dict_sv(&[
                ("description", "s", &write_desc),
                ("preferred_trigger", "s", &write_trig),
            ]);
        });
    });
    bind_enc.push_str(""); // parent_window
    let bt_ref = bind_token.as_str();
    let write_bt = |e: &mut Encoder| e.push_str(bt_ref);
    bind_enc.push_dict_sv(&[("handle_token", "s", &write_bt)]);

    let bound = portal_request(
        &bus,
        "BindShortcuts",
        &bind_token,
        "oa(sa{sv})sa{sv}",
        &bind_enc.into_bytes(),
    )
    .await?;
    if let Some(Value::Array(granted)) = bound.get("shortcuts") {
        if granted.is_empty() {
            return Err(HotkeyError::Conflict);
        }
    }

    let mut signals = bus.subscribe_signals();
    bus.add_match(&format!("type='signal',interface='{IFACE}',path='{PATH}'"))
        .await
        .map_err(|_| HotkeyError::Unavailable)?;

    let active = Arc::new(AtomicBool::new(true));
    let task_active = Arc::clone(&active);
    let id = options.id;
    let task_bus = bus.clone();
    let task = tokio::spawn(async move {
        let _keep = task_bus;
        while let Some(msg) = signals.recv().await {
            if msg.interface.as_deref() != Some(IFACE) {
                continue;
            }
            let event = match msg.member.as_deref() {
                Some("Activated") => HotkeyEvent::Pressed,
                Some("Deactivated") => HotkeyEvent::Released,
                _ => continue,
            };
            let mut dec = Decoder::new(&msg.body, msg.endian);
            let Ok(sig_session) = dec.read_str() else {
                continue;
            };
            let Ok(sig_id) = dec.read_str() else {
                continue;
            };
            if sig_session == session && sig_id == id {
                let _ = events.try_send(event);
            }
        }
        task_active.store(false, Ordering::Release);
    });
    Ok(Handle {
        task,
        bus: std::panic::AssertUnwindSafe(bus),
        active,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_trigger_uses_xdg_modifier_and_keysym_names() {
        assert_eq!(trigger(&Chord::parse("Meta+Space").unwrap()), "LOGO+space");
        assert_eq!(
            trigger(&Chord::parse("Ctrl+Shift+k").unwrap()),
            "CTRL+SHIFT+k"
        );
        assert_eq!(trigger(&Chord::parse("Alt+F4").unwrap()), "ALT+F4");
    }
}
