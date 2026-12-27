use std::collections::BTreeMap;

use serde::Deserialize;

use super::{golden, messages, sent};
use crate::internal::ui::COLOR_TEXT;
use crate::internal::ui::style::Style;
use crate::internal::ui::tea::Msg;
use crate::internal::ui::widget::binding::Binding;
use crate::internal::ui::widget::list::{Item, List};

struct Entry(usize);

impl Item for Entry {
    fn title(&self) -> String {
        format!("engagement-{}", self.0)
    }

    fn description(&self) -> String {
        let number = self.0;
        format!("target {number}.example.com with a description that is rather long\nsecond")
    }
}

#[derive(Deserialize)]
struct State {
    input: String,
    index: usize,
    page: usize,
    quit: bool,
    view: String,
}

fn list(count: usize) -> List<Entry> {
    let extra = match count {
        7 => vec![Binding::new(&["d"], "d", "delete")],
        _ => Vec::new(),
    };
    let mut list = List::new("Engagements", (0..count).map(Entry).collect(), extra);
    list.styles.normal_title = list.styles.normal_title.foreground(COLOR_TEXT);
    if count == 7 {
        list.styles.title = Style::new().bold(true).foreground(COLOR_TEXT);
    }
    list
}

#[test]
fn list_moves_and_shows_like_the_original() {
    for (count, states) in golden::<BTreeMap<String, Vec<State>>>("list.json") {
        let mut list = list(count.parse().unwrap());
        for (step, state) in states.iter().enumerate() {
            let mut quit = false;
            for msg in messages(&state.input) {
                match msg {
                    Msg::WindowSize { width, height } => list.set_size(width, height),
                    msg => quit |= sent(list.update(&msg)).contains(&Msg::Quit),
                }
            }
            let place = format!("{count} entries, step {step} ({})", state.input);
            assert_eq!(
                (list.index(), list.page(), quit),
                (state.index, state.page, state.quit),
                "{place}"
            );
            let view = list.view();
            assert!(
                view == state.view,
                "{place}\ngot:\n{view}\nwant:\n{}\n{:?}\n{:?}",
                state.view,
                view,
                state.view
            );
        }
    }
}
