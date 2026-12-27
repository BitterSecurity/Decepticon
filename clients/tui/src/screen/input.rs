//! Hands keys and mouse events to whatever is shown.

use super::{Screen, View};
use crate::composer::{Action, editor, keys::Press};
use crate::hooks::global_keys::{GlobalAction, GlobalContext};
use crate::js;
use crate::pickers::{PickerAction, QuestionAction};
use crate::terminal::keypress::parse_keypress;
use crate::terminal::selection::{clipboard_sequence, copy_with_clip_exe};
use crate::terminal::{Input, Key, MouseEvent};
use crate::types::ScreenMode;

/// What only the owner of the terminal can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Hand the terminal to the editor and call [`Screen::edit_draft`].
    Editor,
}

impl Screen {
    pub fn input(&mut self, input: &Input) -> Option<Request> {
        match input {
            Input::Key(sequence) => self.key(sequence),
            Input::Mouse(event) => {
                self.mouse(event);
                None
            }
        }
    }

    /// Something in the place of the conversation's controls takes the keys.
    fn has_menu(&self) -> bool {
        self.actions.local.picker().is_some() || self.draft_state().1
    }

    /// Whether the prompt has text and shows a menu.
    pub fn draft_state(&self) -> (bool, bool) {
        let composer = self.composer.as_ref();
        composer.map_or((false, false), |(.., composer)| {
            (!composer.draft.text().is_empty(), composer.is_modal())
        })
    }

    fn global_context(&self) -> GlobalContext {
        let agent = self.actions.agent.view();
        let question = agent.active_question.is_some() && !self.actions.question_hidden.get();
        GlobalContext {
            run_state: agent.run_state,
            has_queued: !agent.queued.is_empty(),
            modal_active: self.has_menu() || question,
            draft_has_text: self.draft_state().0,
            screen: self.mode,
        }
    }

    fn key(&mut self, sequence: &str) -> Option<Request> {
        let (input, key) = parse_keypress(sequence);
        // Every handler sees the state before this key.
        let context = self.global_context();
        let view = self.view();
        self.scroll_key(view, &key);
        if key.escape && view != View::Restoring && self.actions.agent.view().error.is_some() {
            self.actions.agent.clear_error();
        }
        let request = self.focused_key(view, sequence, &input, key);
        let now = js::now_ms();
        for action in self.global.handle(&input, key, context, now) {
            self.global_action(action);
        }
        request
    }

    fn scroll_key(&mut self, view: View, key: &Key) {
        let question = self.actions.agent.view().active_question.is_some();
        match view {
            _ if self.has_menu() => {}
            View::Fullscreen if !question => self.viewport.key(key),
            View::InlineTranscript => {
                let total = self.transcript().len();
                self.pager.key(key, total, self.size.rows);
            }
            _ => {}
        }
    }

    fn focused_key(
        &mut self,
        view: View,
        sequence: &str,
        input: &str,
        key: Key,
    ) -> Option<Request> {
        if let Some(picker) = &mut self.picker {
            let action = picker.key(input, key, self.size.rows);
            self.picker_action(action);
        } else if let Some(question) = &mut self.question {
            let action = question.key(input, key);
            self.question_action(action);
        } else if let Some((.., composer)) = &mut self.composer {
            let press = Press {
                input,
                key,
                raw: sequence,
            };
            match composer.key(press)? {
                Action::Submit(text) => self.submit(view, &text),
                Action::OpenEditor => return Some(Request::Editor),
            }
        }
        None
    }

    fn submit(&self, view: View, text: &str) {
        let agent = &self.actions.agent;
        if view == View::InlineTranscript {
            if js::trim(text).starts_with('/') {
                self.actions.submit_line(text);
            } else {
                agent.add_system_event("Use a /command here, or Esc to return to chat.");
            }
            return;
        }
        let active = agent.view().run_state.is_active();
        if active && !text.starts_with('/') {
            agent.enqueue(text);
        } else {
            self.actions.submit_line(text);
        }
    }

    fn picker_action(&self, action: Option<PickerAction>) {
        let Some(picker) = &self.picker else { return };
        match action {
            Some(PickerAction::Close) => self.actions.local.set_picker(None),
            Some(PickerAction::Choose(value)) => self.actions.choose(picker.request(), value),
            None => {}
        }
    }

    fn question_action(&self, action: Option<QuestionAction>) {
        match action {
            Some(QuestionAction::Answer(value)) => self.actions.agent.answer_question(value),
            Some(QuestionAction::Cancel) => self.actions.question_hidden.set(true),
            None => {}
        }
    }

    fn global_action(&mut self, action: GlobalAction) {
        let agent = &self.actions.agent;
        match action {
            GlobalAction::Interrupt => agent.interrupt(),
            GlobalAction::Cancel => agent.cancel(),
            GlobalAction::Exit => self.actions.exit.set(true),
            GlobalAction::ClearQueue => agent.clear_queued_message(),
            GlobalAction::ClearDraft => {
                if let Some((.., composer)) = &mut self.composer {
                    composer.clear();
                }
            }
            GlobalAction::ModelPicker => self.actions.submit_line("/model"),
            GlobalAction::ToggleTranscript => {
                self.mode = match self.mode {
                    ScreenMode::Prompt => ScreenMode::Transcript,
                    ScreenMode::Transcript => ScreenMode::Prompt,
                };
            }
            GlobalAction::ExitTranscript => self.mode = ScreenMode::Prompt,
            GlobalAction::Notice(text) => agent.add_system_event(text),
        }
    }

    /// Clicks and the wheel only work in the full screen; held keys leave them
    /// to the terminal.
    fn mouse(&mut self, event: &MouseEvent) {
        let held = event.shift || event.ctrl || event.alt;
        if held || self.view() != View::Fullscreen || !self.actions.modes.get().takes_mouse() {
            return;
        }
        let question = self.actions.agent.view().active_question.is_some();
        if !question
            && !self.has_menu()
            && let Some(text) = self.viewport.mouse(event)
        {
            let sequence = clipboard_sequence(&text);
            self.actions.writes.borrow_mut().push_str(&sequence);
            copy_with_clip_exe(&self.actions.host.env, &text);
        }
        if let Some(picker) = &mut self.picker {
            let action = picker.mouse(event, self.size.rows);
            self.picker_action(action);
        } else if let Some(question) = &mut self.question {
            let action = question.mouse(event, self.size.rows);
            self.question_action(action);
        } else if let Some((.., composer)) = &mut self.composer {
            composer.mouse(event, self.size.columns);
        }
        if event.is_click()
            && let Some(command) = self.footer.command_at(event.x, event.y)
        {
            self.actions.submit_line(command);
        }
    }

    /// Edit the draft while the terminal belongs to the editor.
    pub fn edit_draft(&mut self) {
        let Some((.., composer)) = &mut self.composer else {
            return;
        };
        let result = editor::edit_externally(&self.actions.host.env, composer.draft.text());
        composer.edited(result);
    }

    /// Take what must be written before the next frame.
    pub fn take_writes(&self) -> String {
        std::mem::take(&mut self.actions.writes.borrow_mut())
    }
}
