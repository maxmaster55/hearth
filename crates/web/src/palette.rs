//! What Hearth's "go to" palette can go to: its pages and every app.

use hearth_ui::palette::Item;

use crate::with;

fn items() -> Vec<Item> {
    let mut all: Vec<Item> = [
        ("Home", "home"),
        ("Apps", "apps"),
        ("Store", "store"),
        ("Storage", "storage"),
        ("Activity", "activity"),
        ("Settings", "settings"),
    ]
    .into_iter()
    .map(|(label, hash)| (label.to_owned(), "Page", hash.to_owned()))
    .collect();
    with(|ui| {
        if ui.caps.files {
            all.push(("Files".into(), "Page", "files".into()));
        }
        if ui.caps.agent {
            all.push(("Agent".into(), "Page", "agent".into()));
        }
        if ui.caps.terminal {
            all.push(("Terminal".into(), "Page", "terminal".into()));
        }
        for app in &ui.snap.apps {
            all.push((app.name.clone(), "App", format!("app/{}", app.id)));
        }
    });
    all
}

pub(crate) fn wire() {
    hearth_ui::palette::wire(items);
}
