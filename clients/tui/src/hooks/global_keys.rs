//! Shortcuts that work anywhere: transcript, pause, cancel and exit.

use super::agent::RunState;
use crate::terminal::key::Key;
use crate::types::ScreenMode;

const DOUBLE_CTRL_C_MS: i64 = 500;
const DOUBLE_CTRL_D_MS: i64 = 800;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlobalAction {
    Interrupt,
    Cancel,
    Exit,
    ClearQueue,
    ClearDraft,
    ModelPicker,
    ToggleTranscript,
    ExitTranscript,
    Notice(&'static str),
}

/// What the shortcuts depend on.
#[derive(Clone, Copy, Debug, Default)]
pub struct GlobalContext {
    pub run_state: RunState,
    pub has_queued: bool,
    pub modal_active: bool,
    pub draft_has_text: bool,
    pub screen: ScreenMode,
}

#[derive(Debug, Default)]
pub struct GlobalKeys {
    last_ctrl_c: Option<i64>,
    last_ctrl_d: Option<i64>,
}

impl GlobalKeys {
    pub fn handle(
        &mut self,
        input: &str,
        key: Key,
        context: GlobalContext,
        now: i64,
    ) -> Vec<GlobalAction> {
        use GlobalAction::*;
        let transcript = context.screen == ScreenMode::Transcript;
        let idle = context.run_state == RunState::Idle;
        if context.modal_active {
            return Vec::new();
        }
        if key.meta && input == "p" {
            return vec![ModelPicker];
        }
        if key.ctrl
            && input == "d"
            && idle
            && !context.draft_has_text
            && !context.has_queued
            && !transcript
        {
            return vec![self.ctrl_d(now)];
        }
        self.last_ctrl_d = None;
        if key.ctrl && input == "o" {
            vec![ToggleTranscript]
        } else if transcript && key.escape {
            vec![ExitTranscript]
        } else if key.escape && context.run_state.is_active() {
            vec![Interrupt]
        } else if key.escape && context.has_queued {
            vec![ClearQueue]
        } else if key.ctrl && input == "c" {
            self.ctrl_c(context, now)
        } else {
            Vec::new()
        }
    }

    fn ctrl_d(&mut self, now: i64) -> GlobalAction {
        match self.last_ctrl_d.replace(now) {
            Some(last) if now - last < DOUBLE_CTRL_D_MS => GlobalAction::Exit,
            _ => GlobalAction::Notice("Press Ctrl+D again within 800ms to exit."),
        }
    }

    /// Pause, then cancel on a quick second press. When idle, clear the draft or
    /// queue before exiting.
    fn ctrl_c(&mut self, context: GlobalContext, now: i64) -> Vec<GlobalAction> {
        use GlobalAction::*;
        let double = self
            .last_ctrl_c
            .replace(now)
            .is_some_and(|last| now - last < DOUBLE_CTRL_C_MS);
        let transcript = context.screen == ScreenMode::Transcript;
        let mut actions = match context.run_state {
            RunState::Connecting | RunState::Streaming if !double => {
                vec![
                    Interrupt,
                    Notice("Press Ctrl+C again within 500ms to cancel the run."),
                ]
            }
            RunState::Connecting | RunState::Streaming | RunState::Paused => vec![Cancel],
            RunState::Idle if context.draft_has_text => return vec![ClearDraft],
            RunState::Idle if context.has_queued => return vec![ClearQueue],
            RunState::Idle if transcript => return vec![ExitTranscript],
            RunState::Idle => return vec![Exit],
        };
        if transcript {
            actions.push(ExitTranscript);
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use GlobalAction::*;

    const ESCAPE: Key = Key {
        escape: true,
        up: false,
        down: false,
        left: false,
        right: false,
        page_up: false,
        page_down: false,
        home: false,
        end: false,
        enter: false,
        ctrl: false,
        shift: false,
        tab: false,
        backspace: false,
        delete: false,
        meta: false,
    };

    fn ctrl() -> Key {
        Key {
            ctrl: true,
            ..Key::default()
        }
    }

    fn press(input: &str, key: Key, context: GlobalContext) -> Vec<GlobalAction> {
        GlobalKeys::default().handle(input, key, context, 0)
    }

    #[test]
    fn pauses_with_escape_without_discarding_queued_messages() {
        for run_state in [RunState::Streaming, RunState::Connecting] {
            let context = GlobalContext {
                run_state,
                has_queued: true,
                ..Default::default()
            };
            assert_eq!(press("", ESCAPE, context), [Interrupt]);
        }
    }

    #[test]
    fn first_ctrl_c_at_clock_zero_pauses_then_cancels_without_clearing_the_queue() {
        let mut keys = GlobalKeys::default();
        let context = GlobalContext {
            run_state: RunState::Streaming,
            has_queued: true,
            ..Default::default()
        };
        let notice = Notice("Press Ctrl+C again within 500ms to cancel the run.");
        assert_eq!(keys.handle("c", ctrl(), context, 0), [Interrupt, notice]);
        assert_eq!(keys.handle("c", ctrl(), context, 200), [Cancel]);
        assert_eq!(keys.handle("c", ctrl(), context, 700), [Interrupt, notice]);
    }

    #[test]
    fn leaves_escape_to_the_focused_menu_while_a_run_is_active() {
        let context = GlobalContext {
            run_state: RunState::Streaming,
            modal_active: true,
            ..Default::default()
        };
        assert_eq!(press("", ESCAPE, context), []);
    }

    #[test]
    fn opens_the_model_picker_with_alt_p() {
        assert_eq!(
            press(
                "p",
                Key {
                    meta: true,
                    ..Key::default()
                },
                GlobalContext::default()
            ),
            [ModelPicker]
        );
    }

    #[test]
    fn exits_with_a_confirmed_empty_ctrl_d_without_cancelling_a_run() {
        let mut keys = GlobalKeys::default();
        let context = GlobalContext::default();
        assert_eq!(
            keys.handle("d", ctrl(), context, 0),
            [Notice("Press Ctrl+D again within 800ms to exit.")]
        );
        assert_eq!(keys.handle("d", ctrl(), context, 200), [Exit]);
    }

    #[test]
    fn does_not_exit_on_ctrl_d_with_editing_or_active_work() {
        let base = GlobalContext::default();
        for context in [
            GlobalContext {
                draft_has_text: true,
                ..base
            },
            GlobalContext {
                run_state: RunState::Streaming,
                ..base
            },
            GlobalContext {
                modal_active: true,
                ..base
            },
        ] {
            let mut keys = GlobalKeys::default();
            assert_eq!(keys.handle("d", ctrl(), context, 0), []);
            assert_eq!(keys.handle("d", ctrl(), context, 0), []);
        }
    }

    #[test]
    fn idle_ctrl_c_clears_before_it_exits() {
        let base = GlobalContext::default();
        let transcript = GlobalContext {
            screen: ScreenMode::Transcript,
            ..base
        };
        for (context, action) in [
            (
                GlobalContext {
                    draft_has_text: true,
                    has_queued: true,
                    ..base
                },
                ClearDraft,
            ),
            (
                GlobalContext {
                    has_queued: true,
                    ..base
                },
                ClearQueue,
            ),
            (transcript, ExitTranscript),
            (base, Exit),
        ] {
            assert_eq!(press("c", ctrl(), context), [action]);
        }
        let paused = GlobalContext {
            run_state: RunState::Paused,
            ..transcript
        };
        assert_eq!(press("c", ctrl(), paused), [Cancel, ExitTranscript]);
        assert_eq!(press("", ESCAPE, transcript), [ExitTranscript]);
        assert_eq!(press("o", ctrl(), base), [ToggleTranscript]);
    }
}
