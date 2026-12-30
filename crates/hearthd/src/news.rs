//! What is worth a line in the activity list: how the app list changed, and
//! which updates were not there before.

use std::collections::HashSet;

use hearth_proto::App;

use crate::apps::app_id;
use crate::db::Db;
use crate::docker::Inspected;
use crate::Shared;

/// Where the images and the apps with an update waiting are kept, so that a
/// restart does not make them news again.
const IMAGES_KEY: &str = "updates_images";
const APPS_KEY: &str = "updates_apps";

/// What happened to an app between two lists.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    Added,
    Started,
    Stopped,
    Removed,
}

impl Change {
    pub fn text(self, app: &App) -> String {
        let what = match self {
            Change::Added => "was added",
            Change::Started => "started",
            Change::Stopped => "stopped",
            Change::Removed => "was removed",
        };
        format!("{} {what}", app.name)
    }
}

/// What changed between two app lists. That an app stopped is left out when
/// it `crashed`, which its alert says.
pub fn app_changes<'a>(
    previous: &'a [App],
    apps: &'a [App],
    crashed: impl Fn(&App) -> bool,
) -> Vec<(&'a App, Change)> {
    let mut news = Vec::new();
    for app in apps {
        match previous.iter().find(|p| p.id == app.id) {
            None => news.push((app, Change::Added)),
            // One that keeps restarting counts as running all the while.
            Some(old) if old.running() == app.running() => {}
            Some(_) if app.running() => news.push((app, Change::Started)),
            Some(_) if crashed(app) => {}
            Some(_) => news.push((app, Change::Stopped)),
        }
    }
    let gone = previous.iter().filter(|p| !apps.iter().any(|a| a.id == p.id));
    news.extend(gone.map(|old| (old, Change::Removed)));
    news
}

/// The images and the apps with an update, as last stored.
pub fn load_updates(db: &Db) -> (HashSet<String>, HashSet<String>) {
    let load = |key| {
        db.get(key)
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    };
    (load(IMAGES_KEY), load(APPS_KEY))
}

/// Stores which images and apps have an update now.
pub fn keep_updates(shared: &Shared) {
    for (key, set) in [(IMAGES_KEY, &shared.updatable), (APPS_KEY, &shared.store_updates)] {
        let set = set.read().unwrap();
        let mut sorted: Vec<&String> = set.iter().collect();
        sorted.sort();
        shared.db.set(key, &serde_json::to_string(&sorted).expect("text serialises"));
    }
}

/// Puts in the `images` or the `apps` that a look for updates found, and
/// returns the apps that have an update now and had none until then.
pub fn take_in(
    shared: &Shared,
    images: Option<HashSet<String>>,
    apps: Option<HashSet<String>>,
) -> HashSet<String> {
    // Whoever holds more than one of these locks takes them in this order.
    let containers = shared.containers.read().unwrap();
    let mut had_images = shared.updatable.write().unwrap();
    let mut had_apps = shared.store_updates.write().unwrap();
    replace(&containers, &mut had_images, &mut had_apps, images, apps)
}

/// Compares and replaces in one go, so of two looks at the same time only
/// one finds an app new.
fn replace(
    containers: &[Inspected],
    had_images: &mut HashSet<String>,
    had_apps: &mut HashSet<String>,
    images: Option<HashSet<String>>,
    apps: Option<HashSet<String>>,
) -> HashSet<String> {
    let before = with_update(containers, had_images, had_apps);
    if let Some(images) = images {
        *had_images = images;
    }
    if let Some(apps) = apps {
        *had_apps = apps;
    }
    &with_update(containers, had_images, had_apps) - &before
}

/// The apps with an update waiting: a newer image, or a new file in their
/// store.
fn with_update(
    containers: &[Inspected],
    images: &HashSet<String>,
    apps: &HashSet<String>,
) -> HashSet<String> {
    let newer = containers.iter().filter(|c| images.contains(c.update_key()));
    newer.map(app_id).chain(apps.iter().cloned()).collect()
}

/// Stores what a look for updates found, and says how many apps are `new`
/// among those with one.
pub fn updates_found(shared: &Shared, new: &HashSet<String>) {
    keep_updates(shared);
    match new.len() {
        0 => {}
        1 => shared.emit(None, "An update is ready for 1 app"),
        count => shared.emit(None, format!("Updates are ready for {count} apps")),
    }
}

#[cfg(test)]
mod tests {
    use hearth_proto::AppState;

    use super::*;

    fn app(id: &str, state: AppState) -> App {
        App {
            id: id.into(),
            name: id.to_uppercase(),
            state,
            ..App::default()
        }
    }

    fn texts(previous: &[App], apps: &[App]) -> Vec<String> {
        let changes = app_changes(previous, apps, |_| false);
        changes.into_iter().map(|(app, change)| change.text(app)).collect()
    }

    #[test]
    fn apps_that_start_stop_come_and_go_are_news() {
        let before = [app("a", AppState::Running), app("b", AppState::Stopped), app("c", AppState::Running)];
        let after = [app("a", AppState::Stopped), app("b", AppState::Running), app("d", AppState::Running)];
        assert_eq!(texts(&before, &after), ["A stopped", "B started", "D was added", "C was removed"]);
        assert!(texts(&after, &after).is_empty());
    }

    #[test]
    fn a_restart_loop_is_left_to_its_alert() {
        let rounds = [AppState::Running, AppState::Restarting, AppState::Partial, AppState::Restarting];
        for pair in rounds.windows(2) {
            assert!(texts(&[app("a", pair[0])], &[app("a", pair[1])]).is_empty(), "{pair:?}");
        }
    }

    #[test]
    fn a_restart_loop_that_is_stopped_is_news() {
        let (before, after) = ([app("a", AppState::Restarting)], [app("a", AppState::Stopped)]);
        assert_eq!(texts(&before, &after), ["A stopped"]);
    }

    #[test]
    fn a_crash_is_left_to_its_alert() {
        let (before, after) = ([app("a", AppState::Running)], [app("a", AppState::Stopped)]);
        assert!(app_changes(&before, &after, |_| true).is_empty());
        // That it runs again is not.
        assert_eq!(app_changes(&after, &before, |_| true), [(&before[0], Change::Started)]);
    }

    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn container(project: &str, image: &str) -> Inspected {
        Inspected {
            image: image.into(),
            labels: [("com.docker.compose.project".to_owned(), project.to_owned())].into(),
            ..Inspected::default()
        }
    }

    #[test]
    fn an_app_counts_once_however_many_of_its_images_are_newer() {
        let containers = [container("a", "web"), container("a", "db"), container("b", "db"), container("c", "other")];
        let found = with_update(&containers, &set(&["web", "db"]), &set(&["a", "d"]));
        assert_eq!(found, set(&["a", "b", "d"]));
    }

    #[test]
    fn an_update_is_new_to_one_look_only() {
        let containers = [container("a", "web"), container("b", "db")];
        let (mut images, mut apps) = (set(&[]), set(&["b"]));
        let mut look = |new_images: Option<&[&str]>, new_apps: Option<&[&str]>| {
            replace(&containers, &mut images, &mut apps, new_images.map(set), new_apps.map(set))
        };
        // Two looks that overlap, each of the stores and then of the images.
        assert_eq!(look(None, Some(&["b"])), set(&[]));
        assert_eq!(look(None, Some(&["b"])), set(&[]));
        assert_eq!(look(Some(&["web", "db"]), None), set(&["a"]));
        assert_eq!(look(Some(&["web", "db"]), None), set(&[]));
        // One that is over, and later has another.
        assert_eq!(look(Some(&["db"]), None), set(&[]));
        assert_eq!(look(Some(&["web", "db"]), None), set(&["a"]));
    }
}
