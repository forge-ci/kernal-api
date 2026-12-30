//! X resources are server-wide. Read them only at startup and on change.
use super::{RustConnection, XEvent};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask};

pub(super) fn subscribe(conn: &RustConnection) -> (u32, f32) {
    let root = conn.setup().roots[0].root;
    let attrs = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    let _ = conn.change_window_attributes(root, &attrs);
    (root, read(conn, root).unwrap_or(1.0))
}

pub(super) fn changed(conn: &RustConnection, root: u32, event: &XEvent, old: f32) -> Option<f32> {
    let XEvent::PropertyNotify(e) = event else {
        return None;
    };
    if e.window != root || e.atom != u32::from(AtomEnum::RESOURCE_MANAGER) {
        return None;
    }
    read(conn, root).filter(|new| new.to_bits() != old.to_bits())
}

fn read(conn: &RustConnection, root: u32) -> Option<f32> {
    let reply = conn
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            262_144,
        )
        .ok()?
        .reply()
        .ok()?;
    Some(scale(&reply.value))
}

fn scale(resources: &[u8]) -> f32 {
    // X resources have tight and loose bindings, class fallbacks and
    // specificity rules. Do this lookup only when the database changes.
    let db = x11rb::resource_manager::Database::new_from_data(resources);
    db.get_value::<f32>("Xft.dpi", "Xft.Dpi")
        .ok()
        .flatten()
        .filter(|dpi| (48.0..=768.0).contains(dpi))
        .map_or(1.0, |dpi| dpi / 96.0)
}

// An implicit grab can still deliver motion and release after LeaveNotify.
// Only retain positions inside the window for the next DPI notification.
pub(super) fn inside(x: i16, y: i16, width: u16, height: u16) -> Option<(i16, i16)> {
    (u16::try_from(x).ok()? < width && u16::try_from(y).ok()? < height).then_some((x, y))
}

pub(super) fn point(x: i16, y: i16, ppp: f32) -> egui::Pos2 {
    egui::pos2(f32::from(x) / ppp, f32::from(y) / ppp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_dpi_x11_resource_and_signed_pointer_agree() {
        let ppp = scale(b"Xft.antialias: 1\nXft.dpi:\t144.0\n");
        assert_eq!(point(150, -30, ppp), egui::pos2(100.0, -20.0));
        assert_eq!(
            point(125, 250, scale(b"Xft.dpi: 120")),
            egui::pos2(100.0, 200.0)
        );
    }

    #[test]
    fn native_dpi_x11_matches_resource_bindings_by_specificity() {
        assert_eq!(scale(b"Xft*dpi: 144"), 1.5);
        assert_eq!(scale(b"Xft.dpi: 120\nXft*dpi: 144"), 1.25);
        assert_eq!(scale(b"Xft*dpi: 144\nXft.dpi: 120"), 1.25);
    }

    #[test]
    fn native_dpi_x11_drag_outside_cannot_restore_hover() {
        assert_eq!(inside(-1, 0, 320, 200), None);
        assert_eq!(inside(320, 1, 320, 200), None);
        assert_eq!(inside(1, 200, 320, 200), None);
        assert_eq!(inside(319, 199, 320, 200), Some((319, 199)));
    }

    #[test]
    fn native_dpi_x11_bad_resources_keep_native_pixels() {
        for bad in [
            "",
            "Xft.dpi: NaN",
            "Xft.dpi: 0",
            "Other.Xft.dpi: 144",
            "Xft.dpi: inf",
        ] {
            assert_eq!(scale(bad.as_bytes()), 1.0);
        }
    }
}
