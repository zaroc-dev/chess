//! Piece artwork.
//!
//! gpui's `svg()` element rasterizes at the exact on-screen size but only in one
//! colour, so every piece is two stacked layers: `base`, the silhouette grown by
//! an outline, and `body`, the silhouette with its detail lines cut out so the
//! base shows through.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};
use shakmaty::Role;

/// Silhouette and detail strokes, both on a 100x100 canvas.
fn art(role: Role) -> (&'static str, &'static str) {
    match role {
        Role::Pawn => (
            "M50 22A14 14 0 0 1 59 47H63V54H58C59 64 66 69 70 76H74V88H26V76H30C34 69 41 64 42 54H37V47H41A14 14 0 0 1 50 22Z",
            "M31 76H69",
        ),
        Role::Knight => (
            "M46 10L52 19C70 22 80 38 79 60C78.6 67 77 71 76 76H79V88H27V76H31C31 64 45 60 49 48C42 52 37 51 33 54C30 58 27 62 22 60C16 57 15 51 18 46C23 39 27 33 29 26C31 21 35 19 39 18Z",
            "M58 28C67 34 71 46 69 62M32 76H75M37.5 31L39 31.5M21.5 53L23 52.5",
        ),
        Role::Bishop => (
            "M50 9A5.5 5.5 0 0 1 54 18.5C66 27 71 40 63 51H66V58H59C60 66 67 70 70 76H75V88H25V76H30C33 70 40 66 41 58H34V51H37C29 40 34 27 46 18.5A5.5 5.5 0 0 1 50 9Z",
            "M31 76H69M38 51H62M59 27L50 38",
        ),
        Role::Rook => (
            "M25 17H36V24H44.5V17H55.5V24H64V17H75V35L67 42V66L74 76H78V88H22V76H26L33 66V42L25 35Z",
            "M34 42H66M34 66H66M27 76H73",
        ),
        Role::Queen => (
            "M16 24A5 5 0 1 1 20 25L31 43L33 20A5 5 0 1 1 38 20L46 40L48 16A5 5 0 1 1 52 16L54 40L62 20A5 5 0 1 1 67 20L69 43L80 25A5 5 0 1 1 84 24L73 61C71 66 72 71 76 76H79V88H21V76H24C28 71 29 66 27 61Z",
            "M29 61C42 56.5 58 56.5 71 61M26 76H74",
        ),
        Role::King => (
            "M46 7H54V14H61V21H54V30C62 23 84 24 84 43C84 54 74 58 72 67L75 76H79V88H21V76H25L28 67C26 58 16 54 16 43C16 24 38 23 46 30V21H39V14H46Z",
            "M29 67C42 62.5 58 62.5 71 67M27 76H73M50 33V54",
        ),
    }
}

pub fn base_path(role: Role) -> SharedString {
    format!("pieces/{}/base.svg", role.char()).into()
}

pub fn body_path(role: Role) -> SharedString {
    format!("pieces/{}/body.svg", role.char()).into()
}

fn svg(role: Role, layer: &str) -> String {
    let (shape, detail) = art(role);
    let content = if layer == "base" {
        format!(
            r##"<path d="{shape}" fill="#000" stroke="#000" stroke-width="6" stroke-linejoin="round"/>"##
        )
    } else {
        format!(
            r##"<mask id="m"><rect width="100" height="100" fill="#fff"/><path d="{detail}" fill="none" stroke="#000" stroke-width="3.5" stroke-linecap="round"/></mask><path d="{shape}" fill="#000" mask="url(#m)"/>"##
        )
    };
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">{content}</svg>"#
    )
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let mut parts = path.split('/').skip(1);
        let role = parts
            .next()
            .and_then(|name| name.chars().next())
            .and_then(Role::from_char);
        let layer = parts.next().and_then(|name| name.strip_suffix(".svg"));
        Ok(match (role, layer) {
            (Some(role), Some(layer)) => Some(Cow::Owned(svg(role, layer).into_bytes())),
            _ => None,
        })
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}
