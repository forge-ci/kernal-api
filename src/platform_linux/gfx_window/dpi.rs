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
    // Ignore unrelated, possibly non-UTF8 resources and pathological values.
    resources
        .split(|byte| *byte == b'\n')
        .rev()
        .find_map(|line| {
            let (key, value) = std::str::from_utf8(line).ok()?.split_once(':')?;
            if key.trim() != "Xft.dpi" {
                return None;
            }
            let dpi = value.trim().parse::<f32>().ok()?;
            (48.0..=768.0).contains(&dpi).then_some(dpi / 96.0)
        })
        .unwrap_or(1.0)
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
