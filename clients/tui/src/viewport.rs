//! The scrolling conversation of the full screen view.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use tokio::time::Instant;

use crate::components::event_item::event_lines;
use crate::components::{Look, plain, tinted};
use crate::js;
use crate::terminal::selection::Selection;
use crate::terminal::{Key, MouseEvent, MouseKind};
use crate::types::{AgentEvent, EventKind, ScreenMode};
use crate::ui::{BoxNode, Level, Slot, Text, column, draw, row, text};
use crate::utils::terminal_text::terminal_text;
use crate::utils::theme::{FOCUS, MUTED, RAISED, TEXT};
use crate::utils::untrusted::parse_untrusted_envelope;

const NOTE_TIME: Duration = Duration::from_millis(2000);

/// How the conversation is drawn into lines.
#[derive(Clone, Copy)]
pub struct Screen<'a> {
    pub look: Look,
    pub level: Level,
    pub columns: usize,
    /// Show command output in full unless it was closed with a click.
    pub expand_all: bool,
    /// A change starts again at the newest line.
    pub session: &'a str,
}

struct Drawn {
    event: AgentEvent,
    columns: usize,
    expanded: bool,
    lines: Vec<String>,
}

struct Line {
    text: String,
    /// Event to open or close with a click.
    output: Option<String>,
}

#[derive(Default)]
pub struct Viewport {
    session: String,
    height: usize,
    lines: Vec<Line>,
    /// First shown line; `None` follows the newest.
    offset: Option<usize>,
    /// Events whose state differs from the default.
    toggled: HashSet<String>,
    drawn: HashMap<String, Drawn>,
    selection: Option<Selection>,
    note: Option<(String, Instant)>,
    root: Slot,
    body: Slot,
    latest: Slot,
}

fn is_output(event: &AgentEvent) -> bool {
    matches!(event.kind, EventKind::ToolResult | EventKind::BashResult)
}

/// The full output of a command, without its usual shortening.
fn expanded_output(event: &AgentEvent) -> BoxNode {
    let envelope = parse_untrusted_envelope(&event.content);
    let body = envelope
        .as_ref()
        .map_or(&event.content, |envelope| &envelope.inner);
    let name = match event.tool_name.as_deref() {
        None | Some("") => event.kind.as_str(),
        Some(name) => name,
    };
    let warning = envelope.as_ref().map(|envelope| {
        let risk = match envelope.risk.as_str() {
            "" => String::new(),
            risk => format!(" · risk={risk}"),
        };
        tinted(format!("  ⚠ untrusted output{risk}"), MUTED)
    });
    column()
        .child(plain(format!("{name} · expanded (click to collapse)")).bold())
        .children(warning)
        .child(plain(terminal_text(body)))
}

impl Viewport {
    pub fn new() -> Self {
        Self {
            height: 8,
            ..Self::default()
        }
    }

    /// Draw new and changed events into lines.
    pub fn update(&mut self, events: &[AgentEvent], screen: &Screen<'_>) {
        if self.session != screen.session {
            self.session = screen.session.into();
            self.offset = None;
            self.toggled.clear();
            self.drawn.clear();
        }
        let mut drawn = HashMap::with_capacity(events.len());
        self.lines.clear();
        for event in events {
            let expanded = screen.expand_all != self.toggled.contains(&event.id);
            let current = |item: &Drawn| {
                item.columns == screen.columns && item.expanded == expanded && item.event == *event
            };
            let item = self.drawn.remove(&event.id).filter(current);
            let item = item.unwrap_or_else(|| draw_event(event, screen, expanded));
            let output = is_output(event).then(|| event.id.clone());
            self.lines.extend(item.lines.iter().map(|text| Line {
                text: text.clone(),
                output: output.clone(),
            }));
            drawn.insert(event.id.clone(), item);
        }
        self.drawn = drawn;
    }

    /// Take over the height from the last layout. True if it changed.
    pub fn measure(&mut self) -> bool {
        let rect = self.root.get().unwrap_or_default();
        let height = usize::try_from(rect.height).unwrap_or(0).max(2);
        std::mem::replace(&mut self.height, height) != height
    }

    fn page(&self) -> usize {
        self.height.saturating_sub(1).max(1)
    }

    fn last(&self) -> usize {
        self.lines.len().saturating_sub(self.page())
    }

    fn start(&self) -> usize {
        self.offset.unwrap_or(usize::MAX).min(self.last())
    }

    fn scroll(&mut self, delta: isize) {
        let current = self.offset.unwrap_or(self.last());
        let next = current.saturating_add_signed(delta);
        self.offset = (next < self.last()).then_some(next);
    }

    /// Only call while no menu or question is open.
    pub fn key(&mut self, key: &Key) {
        let page = self.page().cast_signed();
        if key.page_up {
            self.scroll(-page);
        }
        if key.page_down {
            self.scroll(page);
        }
        if key.ctrl && key.home {
            self.offset = Some(0);
        }
        if key.ctrl && key.end {
            self.offset = None;
        }
    }

    /// Scroll, select or open command output. Returns text to copy. Only call
    /// while no menu or question is open.
    pub fn mouse(&mut self, event: &MouseEvent) -> Option<String> {
        let to_latest = event.is_click() && event.inside(&self.latest).is_some();
        let copied = event
            .inside(&self.body)
            .and_then(|(x, y)| self.body_mouse(event, x, y));
        if to_latest {
            self.offset = None;
        }
        copied
    }

    fn body_mouse(&mut self, event: &MouseEvent, x: i32, y: i32) -> Option<String> {
        if event.kind == MouseKind::Wheel {
            self.scroll(event.delta as isize);
            return None;
        }
        let row = self.start() + usize::try_from(y).unwrap_or(0);
        let point = (
            row.min(self.lines.len().saturating_sub(1)),
            usize::try_from(x).unwrap_or(0),
        );
        if event.button == 0 {
            match (event.kind, self.selection) {
                (MouseKind::Press, selection) => {
                    let new = Selection::between(point, point);
                    let same = selection.is_some_and(|old| {
                        (old.start_line, old.start_column, old.end_line)
                            == (new.start_line, new.start_column, new.end_line)
                    });
                    self.selection = (!same).then_some(new);
                }
                (MouseKind::Move, Some(old)) => {
                    let anchor = (old.start_line, old.start_column);
                    self.selection = Some(Selection::between(anchor, point));
                    return None;
                }
                (MouseKind::Release, Some(selection)) => return self.copy(selection),
                _ => {}
            }
        }
        if event.kind == MouseKind::Press || (event.kind == MouseKind::Move && event.button == 0) {
            self.toggle_output(row);
        }
        None
    }

    fn toggle_output(&mut self, row: usize) {
        let output = self.lines.get(row).and_then(|line| line.output.clone());
        if let Some(id) = output
            && !self.toggled.remove(&id)
        {
            self.toggled.insert(id);
        }
    }

    /// End the selection and return its text, if any.
    fn copy(&mut self, selection: Selection) -> Option<String> {
        self.selection = None;
        let lines = self.lines.iter().enumerate();
        let picked: Vec<String> = lines
            .skip(selection.start_line)
            .take_while(|(index, _)| *index <= selection.end_line)
            .map(|(index, line)| selection.slice(&line.text, index))
            .collect();
        let plural = if picked.len() == 1 { "" } else { "s" };
        let note = format!("✓ Copied {} line{plural} to clipboard", picked.len());
        self.note = Some((note, Instant::now() + NOTE_TIME));
        let text = picked.join("\n").trim_end_matches('\n').to_owned();
        (!js::trim(&text).is_empty()).then_some(text)
    }

    /// When the note about copied text goes away.
    pub fn deadline(&self) -> Option<Instant> {
        self.note.as_ref().map(|(_, until)| *until)
    }

    pub fn tick(&mut self, now: Instant) {
        if self.deadline().is_some_and(|until| until <= now) {
            self.note = None;
        }
    }

    fn line_node(&self, index: usize, line: &str) -> Text {
        let selected = |line: String| plain(line).background(RAISED);
        match self
            .selection
            .filter(|selection| selection.contains_line(index))
        {
            None => plain(line),
            Some(at) if at.start_line == at.end_line => {
                text(plain(js::slice(line, 0, at.start_column)))
                    .span(selected(at.slice(line, index)))
                    .span(plain(js::slice_from(line, at.end_column + 1)))
            }
            Some(at) if index == at.start_line => {
                text(selected(js::slice_from(line, at.start_column)))
            }
            Some(_) => text(selected(line.into())),
        }
    }

    pub fn node(&self) -> BoxNode {
        let (page, start) = (self.page(), self.start());
        let shown = self.lines.iter().enumerate().skip(start).take(page);
        let lines = shown.map(|(index, line)| self.line_node(index, &line.text));
        let empty = self
            .lines
            .is_empty()
            .then(|| plain("Ready. Describe the engagement work you want to perform."));
        let body = column()
            .slot(&self.body)
            .height(page)
            .clip()
            .children(lines)
            .children(empty);
        let mut root = column()
            .slot(&self.root)
            .grow(1)
            .shrink(1)
            .basis(0)
            .min_height(2);
        root.clip = true;
        root.child(body).children(self.status(start, page))
    }

    fn status(&self, start: usize, page: usize) -> Option<BoxNode> {
        self.latest.set(None);
        let note = self.note.as_ref().map(|(note, _)| note.clone());
        if self.offset.is_none() {
            return note.map(|note| row().child(plain(note).truncate()));
        }
        let color = if note.is_some() { TEXT } else { FOCUS };
        let total = self.lines.len();
        let end = (start + page).min(total);
        let review = || {
            let first = start + 1;
            format!("↑ Reviewing {first}–{end} / {total} · click to jump to latest ↓")
        };
        let status = tinted(note.unwrap_or_else(review), color).truncate();
        Some(row().slot(&self.latest).child(status))
    }
}

fn draw_event(event: &AgentEvent, screen: &Screen<'_>, expanded: bool) -> Drawn {
    let lines = if expanded && is_output(event) {
        draw(expanded_output(event), screen.columns, screen.level).lines()
    } else {
        let look = Look {
            screen: ScreenMode::Prompt,
            ..screen.look
        };
        event_lines(event, &look, screen.columns, screen.level)
    };
    Drawn {
        event: event.clone(),
        columns: screen.columns,
        expanded,
        lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::EventKind;

    #[test]
    fn shows_the_note_about_copied_text_for_two_seconds() {
        let mut viewport = Viewport::new();
        viewport.copy(Selection::between((0, 0), (0, 0)));
        let shown = |viewport: &Viewport| draw(viewport.node(), 80, Level::None).lines().join("\n");
        let until = viewport.deadline().expect("deadline");
        assert!(until > Instant::now() + Duration::from_millis(1900));
        assert!(until <= Instant::now() + Duration::from_millis(2000));
        viewport.tick(until - Duration::from_millis(1));
        assert!(shown(&viewport).contains("✓ Copied 0 lines to clipboard"));
        viewport.tick(until);
        assert!(!shown(&viewport).contains("Copied"));
        assert_eq!(viewport.deadline(), None);
    }

    /// Ported from `ConversationViewport.test.tsx`: a box of 12 rows.
    fn show(viewport: &mut Viewport, events: &[AgentEvent]) -> Vec<String> {
        let screen = Screen {
            look: Look::default(),
            level: Level::None,
            columns: 80,
            expand_all: false,
            session: "fixture",
        };
        let mut lines = Vec::new();
        for _ in 0..3 {
            viewport.update(events, &screen);
            let page = crate::ui::row().height(12).width(80);
            lines = draw(page.child(viewport.node()), 80, Level::None).lines();
            if !viewport.measure() {
                break;
            }
        }
        lines
    }

    fn event(id: String, kind: EventKind, content: String) -> AgentEvent {
        AgentEvent {
            id,
            ..AgentEvent::new(kind, content)
        }
    }

    fn mouse(y: i32, kind: MouseKind, delta: i32) -> MouseEvent {
        MouseEvent {
            x: 2,
            y,
            button: 0,
            kind,
            delta,
            shift: false,
            ctrl: false,
            alt: false,
        }
    }

    #[test]
    fn keeps_a_historical_page_stable_and_follows_again_at_the_bottom() {
        let line = |index: usize| {
            let text = format!("line-{index}");
            event(index.to_string(), EventKind::System, text)
        };
        let mut events: Vec<AgentEvent> = (0..40).map(line).collect();
        let mut viewport = Viewport::new();
        assert!(show(&mut viewport, &events).join("\n").contains("line-39"));
        viewport.mouse(&mouse(3, MouseKind::Wheel, -6));
        let mut old = show(&mut viewport, &events);
        assert!(old.pop().expect("note").contains("Reviewing"));
        events.push(event("new".into(), EventKind::System, "NEWEST".into()));
        let mut page = show(&mut viewport, &events);
        page.pop();
        assert_eq!(page, old);
        let (_, key) = crate::terminal::keypress::parse_keypress("\x1b[1;5F");
        viewport.key(&key);
        assert!(show(&mut viewport, &events).join("\n").contains("NEWEST"));
    }

    #[test]
    fn opens_a_clicked_tool_result_and_stays_in_bounds() {
        let payload: Vec<String> = (0..20).map(|index| format!("payload-{index}")).collect();
        let result = AgentEvent {
            tool_name: Some("read_file".into()),
            ..event("tool".into(), EventKind::ToolResult, payload.join("\n"))
        };
        let events = [result];
        let mut viewport = Viewport::new();
        show(&mut viewport, &events);
        viewport.mouse(&mouse(2, MouseKind::Press, 0));
        let page = show(&mut viewport, &events);
        assert!(page.join("\n").contains("payload-19"), "{page:#?}");
        assert!(page.len() <= 12);
    }
}
