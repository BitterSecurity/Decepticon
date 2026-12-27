use std::fs::File;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use super::super::picker::{Outcome, Picker, PickerItem};
use super::super::workspace::scan_engagements;
use super::super::{ScopeSummary, engagement_dir};
use super::{APPROVED, rows, write_roe};
use crate::internal::platform::testenv::TestEnv;
use crate::internal::ui::set_disable_mouse;
use crate::internal::ui::tea::{Cmd, Key, Model as _, MouseButton, Msg};
use crate::internal::ui::widget::list::Item as _;

/// Engagements from the latest to the oldest: draft, locked, in progress, and
/// again.
fn home_with(count: u64) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let newest = SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_225_600);
    for i in 0..count {
        let root = engagement_dir(home.path(), &format!("work-{i:02}"));
        std::fs::create_dir_all(root.join("plan")).unwrap();
        let time = newest - Duration::from_secs(i * 3600);
        if i % 3 != 2 {
            write_roe(
                &root,
                format!(
                    r#"{{"machine_enforcement":{{"in_scope":["host-{i}.example.com","b"],"out_of_scope":["c"]}}}}"#
                ),
            );
            let document = File::options().write(true).open(root.join("plan/roe.json"));
            document.unwrap().set_modified(time).unwrap();
        }
        if i % 3 == 1 {
            std::fs::write(root.join("plan/.started"), "x").unwrap();
        }
        File::open(root).unwrap().set_modified(time).unwrap();
    }
    home
}

fn picker(home: &Path) -> Picker {
    Picker::new(home, scan_engagements(home).unwrap())
}

fn click(y: i64, button: MouseButton) -> Msg {
    Msg::Click { button, x: 4, y }
}

fn event(name: &str) -> Msg {
    if let Some(y) = name.strip_prefix("click ") {
        return click(y.parse().unwrap(), MouseButton::Left);
    }
    if let Some(size) = name.strip_prefix("size ") {
        let (width, height) = size.split_once('x').unwrap();
        let (width, height) = (width.parse().unwrap(), height.parse().unwrap());
        return Msg::WindowSize { width, height };
    }
    match name {
        "wheel up" => Msg::WheelUp,
        "wheel down" => Msg::WheelDown,
        "right click" => click(2, MouseButton::Right),
        _ if name.chars().count() == 1 => Msg::Key(Key::text(name)),
        _ => Msg::Key(Key::named(name)),
    }
}

fn check(mut picker: &mut Picker, command: &Cmd, step: &Value) {
    let view = picker.view();
    assert_eq!(view.content, step["view"], "{step}");
    assert_eq!(view.alt_screen, step["alt"], "{step}");
    assert_eq!(view.mouse, step["mouse"], "{step}");
    assert_eq!(picker.list.index(), step["index"], "{step}");
    let target = picker.delete_target.as_deref().unwrap_or_default();
    assert_eq!(target, step["confirm"], "{step}");
    let (result, chosen) = match &picker.outcome {
        Outcome::Pending => (0, ""),
        Outcome::Picked(item) => (1, item.slug().unwrap_or_default()),
        Outcome::Quit => (2, ""),
    };
    assert_eq!(result, step["result"], "{step}");
    assert_eq!(chosen, step["chosen"], "{step}");
    let quit = picker.outcome != Outcome::Pending && *command == Cmd::quit();
    assert_eq!(quit, step["quit"], "{step}");
}

#[test]
fn the_picker_behaves_as_in_go() {
    let mut env = TestEnv::lock();
    env.set("DECEPTICON_MOUSE", "1");
    for script in rows("picker.json") {
        let home = home_with(script["entries"].as_u64().unwrap());
        let mut picker = picker(home.path());
        for step in script["steps"].as_array().unwrap() {
            let mut command = Cmd::None;
            let name = step["event"].as_str().unwrap();
            if !name.is_empty() {
                command = (&mut picker).update(&event(name));
            }
            check(&mut picker, &command, step);
        }
    }
}

#[test]
fn entries_read_as_in_go() {
    let slug = || "a".to_owned();
    let ready = |started, scope| PickerItem::Ready {
        slug: slug(),
        started,
        scope,
    };
    let scope = ScopeSummary {
        target: "t".to_owned(),
        in_count: 2,
        deny_count: 1,
        ..ScopeSummary::default()
    };
    let items = [
        PickerItem::New,
        PickerItem::InProgress { slug: slug() },
        ready(false, ScopeSummary::default()),
        ready(true, scope),
        PickerItem::InProgress { slug: slug() },
    ];
    let rows = rows("picker_items.json");
    assert_eq!(items.len(), rows.len());
    for (item, row) in items.iter().zip(&rows) {
        assert_eq!(item.title(), row["title"]);
        assert_eq!(item.description(), row["description"]);
    }
}

#[test]
fn a_confirmed_deletion_removes_only_that_engagement() {
    let home = home_with(2);
    let mut picker = picker(home.path());
    for name in ["size 80x24", "down", "d", "y"] {
        (&mut picker).update(&event(name));
    }
    let left = scan_engagements(home.path()).unwrap();
    let left: Vec<_> = left.into_iter().map(|entry| entry.slug).collect();
    assert_eq!(left, ["work-01"]);
    assert_eq!(picker.list.items().len(), 2);
}

#[test]
fn the_mouse_can_be_turned_off() {
    let mut env = TestEnv::lock();
    env.set("DECEPTICON_MOUSE", "0");
    let home = tempfile::tempdir().unwrap();
    for slug in ["alpha", "beta"] {
        write_roe(&engagement_dir(home.path(), slug), APPROVED);
    }
    let mut picker = picker(home.path());
    let mut send = |name: &str| {
        (&mut picker).update(&event(name));
        ((&mut picker).view().mouse, picker.list.index())
    };
    assert_eq!(send("size 120x40"), (false, 0));
    assert_eq!(send("click 5"), (false, 0));
    assert_eq!(send("wheel down"), (false, 0));
    env.set("DECEPTICON_MOUSE", "1");
    assert_eq!(send("click 5"), (true, 1));
    set_disable_mouse(true);
    let ignored = send("click 2");
    set_disable_mouse(false);
    assert_eq!(ignored, (false, 1));
}
