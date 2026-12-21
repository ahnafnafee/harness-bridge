//! The browser owns semantic elements and focus. Rune sizes their containing
//! tracks and samples motion, while the catalog stays indexed in WebAssembly.
pub mod model;
use rune_layout::prelude::*;
use rune_motion::Spring;
use std::cell::RefCell;
use wasm_bindgen::prelude::*;

thread_local! {
    static INDEX: RefCell<model::CatalogReply> = RefCell::default();
}

#[wasm_bindgen]
pub fn index(response: &str) -> Result<(), String> {
    let data = serde_json::from_str(response).map_err(|err| err.to_string())?;
    INDEX.with(|cache| cache.replace(data));
    Ok(())
}

#[wasm_bindgen]
pub fn filtered(source: &str, folder: Option<String>, query: &str, sort: &str) -> Vec<u32> {
    INDEX.with(|cache| {
        let data = cache.borrow();
        model::filtered(
            &data.catalog.sessions,
            source,
            folder.as_deref(),
            query,
            sort,
            &data.providers,
        )
    })
}

// Below these breakpoints, the navigation and details become overlays.
// The rail and details include their gutters. The library absorbs spare room.
#[wasm_bindgen]
pub fn layout(width: f32, detail_open: bool) -> Vec<f32> {
    let width = width.max(0.0);
    let nav = if width >= 850.0 { 248.0 } else { 0.0 };
    let detail = if detail_open && width >= 1130.0 {
        (width * 0.31).clamp(392.0, 440.0)
    } else {
        0.0
    };
    let mut tree = LayoutStore::new();
    tree.begin_commit();
    let mut tracks = Vec::new();
    for (i, fixed) in [Some(nav), None, Some(detail)].into_iter().enumerate() {
        let mut style = LayoutStyle::rune_base(FlexDirection::Row);
        if let Some(px) = fixed {
            style.set_width(length(px));
        } else {
            style.set_grow(1.0);
            style.set_min_width(length(0.0));
        }
        let mark = tree.begin_children();
        let (id, _) = tree.sync_node(i as u64 + 1, i as u32, style, None, false, mark, false);
        tracks.push(id);
    }
    let mark = tree.begin_children();
    for &id in &tracks {
        tree.push_child(id);
    }
    let mut row = LayoutStyle::rune_base(FlexDirection::Row);
    row.set_width(length(width));
    let (root, _) = tree.sync_node(4, 3, row, None, false, mark, false);
    tree.finish_flatten();
    tree.compute_layout(root, Size::MAX_CONTENT, |input, _, style| {
        rune_layout::compute_leaf_layout(input, style, |_, _| Size::ZERO)
    });
    tracks.into_iter().map(|id| tree.box_layout(id).w).collect()
}

/// Normalize the snappy, critically damped response to end exactly at 1.
#[wasm_bindgen]
pub fn spring(t: f32) -> f32 {
    let sample = |at| Spring::new(0.84, 0.0).sample(0.0, 0.0, 1.0, at).0;
    sample(t.clamp(0.0, 1.0)) / sample(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn responsive_tracks() {
        assert_eq!(layout(390., true), [0., 390., 0.]);
        assert_eq!(layout(850., true), [248., 602., 0.]);
        assert_eq!(layout(1130., true), [248., 490., 392.]);
        assert_eq!(layout(1440., true), [248., 752., 440.]);
        assert_eq!(layout(1440., false), [248., 1192., 0.]);
        assert!((layout(1325., true).iter().sum::<f32>() - 1325.).abs() < 0.1);
    }
    #[test]
    fn animation_stays_inside_endpoints() {
        assert_eq!(spring(0.), 0.);
        assert_eq!(spring(1.), 1.);
        assert!(spring(0.5) > 0.5);
        for i in 1..=100 {
            assert!(spring(i as f32 / 100.) >= spring((i - 1) as f32 / 100.));
        }
    }
    #[test]
    fn index_replaces_previous_results_only_on_success() {
        index(r#"{"catalog":{"sessions":[{"provider":"pi","id":"a","created_ms":123},{"provider":"pi","id":"b","created_ms":456}]}, "providers":[]}"#).unwrap();
        assert!(index("oops").is_err());
        assert_eq!(filtered("", None, "", "Newest first"), [1, 0]);
        index(r#"{"catalog":{"sessions":[]},"providers":[]}"#).unwrap();
        assert!(filtered("", None, "", "").is_empty());
    }
}
