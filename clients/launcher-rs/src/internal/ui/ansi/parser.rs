//! The DEC VT500 state machine the Go UI libraries use to tell text from
//! escape sequences, including their UTF-8 and string-data extensions.

use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    Ground,
    CsiEntry,
    CsiIntermediate,
    CsiParam,
    DcsEntry,
    DcsIntermediate,
    DcsParam,
    DcsString,
    Escape,
    EscapeIntermediate,
    OscString,
    SosString,
    PmString,
    ApcString,
    Utf8,
}

const STATES: [State; 15] = [
    State::Ground,
    State::CsiEntry,
    State::CsiIntermediate,
    State::CsiParam,
    State::DcsEntry,
    State::DcsIntermediate,
    State::DcsParam,
    State::DcsString,
    State::Escape,
    State::EscapeIntermediate,
    State::OscString,
    State::SosString,
    State::PmString,
    State::ApcString,
    State::Utf8,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Ignore,
    Clear,
    Collect,
    Prefix,
    Dispatch,
    Execute,
    Start,
    Put,
    Param,
    Print,
}

type Rule = (State, u8, u8, Action, State);

/// Rules valid in every state; the per-state rules below override them.
const ANYWHERE: [(u8, u8, Action, State); 14] = [
    (0x18, 0x18, Action::Execute, State::Ground),
    (0x1a, 0x1a, Action::Execute, State::Ground),
    (0x99, 0x9a, Action::Execute, State::Ground),
    (0x80, 0x8f, Action::Execute, State::Ground),
    (0x90, 0x97, Action::Execute, State::Ground),
    (0x9c, 0x9c, Action::Execute, State::Ground),
    (0x1b, 0x1b, Action::Clear, State::Escape),
    (0x98, 0x98, Action::Start, State::SosString),
    (0x9e, 0x9e, Action::Start, State::PmString),
    (0x9f, 0x9f, Action::Start, State::ApcString),
    (0x9b, 0x9b, Action::Clear, State::CsiEntry),
    (0x90, 0x90, Action::Clear, State::DcsEntry),
    (0x9d, 0x9d, Action::Start, State::OscString),
    (0xc2, 0xf4, Action::Collect, State::Utf8),
];

#[rustfmt::skip]
const RULES: [Rule; 71] = {
    use Action::*;
    use State::*;
    [
        (Ground, 0x20, 0x7e, Print, Ground),
        (Ground, 0x7f, 0x7f, Execute, Ground),
        (EscapeIntermediate, 0x20, 0x2f, Collect, EscapeIntermediate),
        (EscapeIntermediate, 0x7f, 0x7f, Ignore, EscapeIntermediate),
        (EscapeIntermediate, 0x30, 0x7e, Dispatch, Ground),
        (Escape, 0x7f, 0x7f, Ignore, Escape),
        (Escape, 0x30, 0x4f, Dispatch, Ground),
        (Escape, 0x51, 0x57, Dispatch, Ground),
        (Escape, 0x59, 0x5a, Dispatch, Ground),
        (Escape, 0x5c, 0x5c, Dispatch, Ground),
        (Escape, 0x60, 0x7e, Dispatch, Ground),
        (Escape, 0x20, 0x2f, Collect, EscapeIntermediate),
        (Escape, b'X', b'X', Start, SosString),
        (Escape, b'^', b'^', Start, PmString),
        (Escape, b'_', b'_', Start, ApcString),
        (Escape, b'P', b'P', Clear, DcsEntry),
        (Escape, b'[', b'[', Clear, CsiEntry),
        (Escape, b']', b']', Start, OscString),
        (SosString, 0x20, 0x7f, Put, SosString),
        (SosString, 0x1b, 0x1b, Dispatch, Escape),
        (SosString, 0x9c, 0x9c, Dispatch, Ground),
        (PmString, 0x20, 0x7f, Put, PmString),
        (PmString, 0x1b, 0x1b, Dispatch, Escape),
        (PmString, 0x9c, 0x9c, Dispatch, Ground),
        (ApcString, 0x20, 0x7f, Put, ApcString),
        (ApcString, 0x1b, 0x1b, Dispatch, Escape),
        (ApcString, 0x9c, 0x9c, Dispatch, Ground),
        (DcsEntry, 0x08, 0x0d, Put, DcsString),
        (DcsEntry, 0x1b, 0x1b, Put, DcsString),
        (DcsEntry, 0x7f, 0x7f, Ignore, DcsEntry),
        (DcsEntry, 0x20, 0x2f, Collect, DcsIntermediate),
        (DcsEntry, 0x30, 0x3b, Param, DcsParam),
        (DcsEntry, 0x3c, 0x3f, Prefix, DcsParam),
        (DcsEntry, 0x40, 0x7e, Start, DcsString),
        (DcsIntermediate, 0x20, 0x2f, Collect, DcsIntermediate),
        (DcsIntermediate, 0x7f, 0x7f, Ignore, DcsIntermediate),
        (DcsIntermediate, 0x30, 0x7e, Start, DcsString),
        (DcsParam, 0x30, 0x3b, Param, DcsParam),
        (DcsParam, 0x7f, 0x7f, Ignore, DcsParam),
        (DcsParam, 0x3c, 0x3f, Ignore, DcsParam),
        (DcsParam, 0x20, 0x2f, Collect, DcsIntermediate),
        (DcsParam, 0x40, 0x7e, Start, DcsString),
        (DcsString, 0x20, 0x7f, Put, DcsString),
        (DcsString, 0x80, 0xff, Put, DcsString),
        (DcsString, 0x1b, 0x1b, Dispatch, Escape),
        (DcsString, 0x9c, 0x9c, Dispatch, Ground),
        (CsiParam, 0x30, 0x3b, Param, CsiParam),
        (CsiParam, 0x7f, 0x7f, Ignore, CsiParam),
        (CsiParam, 0x3c, 0x3f, Ignore, CsiParam),
        (CsiParam, 0x40, 0x7e, Dispatch, Ground),
        (CsiParam, 0x20, 0x2f, Collect, CsiIntermediate),
        (CsiIntermediate, 0x20, 0x2f, Collect, CsiIntermediate),
        (CsiIntermediate, 0x7f, 0x7f, Ignore, CsiIntermediate),
        (CsiIntermediate, 0x40, 0x7e, Dispatch, Ground),
        (CsiIntermediate, 0x30, 0x3f, Ignore, Ground),
        (CsiEntry, 0x7f, 0x7f, Ignore, CsiEntry),
        (CsiEntry, 0x40, 0x7e, Dispatch, Ground),
        (CsiEntry, 0x20, 0x2f, Collect, CsiIntermediate),
        (CsiEntry, 0x30, 0x3b, Param, CsiParam),
        (CsiEntry, 0x3c, 0x3f, Prefix, CsiParam),
        (OscString, 0x20, 0xff, Put, OscString),
        (OscString, 0x1b, 0x1b, Dispatch, Escape),
        (OscString, 0x07, 0x07, Dispatch, Ground),
        (OscString, 0x9c, 0x9c, Dispatch, Ground),
        (OscString, 0x18, 0x18, Ignore, Ground),
        (OscString, 0x1a, 0x1a, Ignore, Ground),
        (SosString, 0x18, 0x18, Ignore, Ground),
        (PmString, 0x18, 0x18, Ignore, Ground),
        (ApcString, 0x18, 0x18, Ignore, Ground),
        (DcsString, 0x18, 0x18, Ignore, Ground),
        (DcsString, 0x1a, 0x1a, Ignore, Ground),
    ]
};

/// What a C0 control other than CAN, SUB and ESC does while staying in a state.
fn control_action(state: State) -> Option<Action> {
    match state {
        State::Utf8 => None,
        State::Ground
        | State::Escape
        | State::EscapeIntermediate
        | State::CsiEntry
        | State::CsiParam
        | State::CsiIntermediate => Some(Action::Execute),
        State::DcsEntry | State::DcsIntermediate | State::DcsParam | State::OscString => {
            Some(Action::Ignore)
        }
        State::DcsString | State::SosString | State::PmString | State::ApcString => {
            Some(Action::Put)
        }
    }
}

type Table = Vec<[(State, Action); 256]>;

static TABLE: LazyLock<Table> = LazyLock::new(build_table);

fn build_table() -> Table {
    let mut table: Table = vec![[(State::Ground, Action::Ignore); 256]; STATES.len()];
    for state in STATES {
        let row = &mut table[state as usize];
        for (start, end, action, next) in ANYWHERE {
            fill(row, start, end, (next, action));
        }
        if let Some(action) = control_action(state) {
            for (start, end) in [(0x00, 0x17), (0x19, 0x19), (0x1c, 0x1f)] {
                fill(row, start, end, (state, action));
            }
        }
    }
    for (state, start, end, action, next) in RULES {
        fill(&mut table[state as usize], start, end, (next, action));
    }
    for state in [State::SosString, State::PmString, State::ApcString] {
        table[state as usize][0x1a] = (State::Ground, Action::Ignore);
    }
    table
}

fn fill(row: &mut [(State, Action); 256], start: u8, end: u8, value: (State, Action)) {
    row[usize::from(start)..=usize::from(end)].fill(value);
}

pub fn transition(state: State, byte: u8) -> (State, Action) {
    TABLE[state as usize][usize::from(byte)]
}
