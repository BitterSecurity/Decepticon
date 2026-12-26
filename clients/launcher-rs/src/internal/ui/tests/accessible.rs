use std::io::Read;

use serde::Deserialize;

use super::forms::{Answered, choices, confirm, refuse, required};
use super::golden;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::ui::decepticon_theme;
use crate::internal::ui::form::{
    Answers, Confirm, EchoMode, Field, Input, MultiSelect, Note, Select, Theme,
};

#[derive(Deserialize)]
struct Golden {
    fields: Vec<FieldRun>,
    form: String,
    form_values: Vec<String>,
}

#[derive(Deserialize)]
struct FieldRun {
    field: usize,
    input: String,
    output: String,
    error: String,
    values: Vec<String>,
}

fn field(number: usize, a: &Answered) -> Box<dyn Field> {
    let theme: Theme = decepticon_theme(false).into();
    let letters = || choices("Alpha Beta Gamma");
    let mut field: Box<dyn Field> = match number {
        0 => Box::new(Input::new().title("Name").value(&a.name).validate(required)),
        1 => {
            let input = Input::new().echo_mode(EchoMode::Password);
            return Box::new(input.value(&a.secret));
        }
        2 => Box::new(
            Select::new()
                .title("Letter")
                .options(letters())
                .value(&a.choice)
                .validate(|letter: &String| refuse(letter == "beta", "not beta")),
        ),
        3 => return Box::new(Select::new().options(choices("Alpha"))),
        4 => Box::new(
            MultiSelect::new()
                .title("Many")
                .options(choices("a.example b.example"))
                .value(&a.many),
        ),
        5 => Box::new(Confirm::new().title("Sure?").value(&a.sure)),
        6 => return Box::new(Confirm::new()),
        _ => Box::new(Note::new().title("Note").description("some *text*")),
    };
    field.set_theme(&theme);
    field
}

#[test]
fn questions_on_a_dumb_terminal_match_the_original() {
    let golden: Golden = golden("accessible.json");
    for run in &golden.fields {
        let answers = Answered::new();
        let mut output = Vec::new();
        let mut input = run.input.as_bytes();
        let result = field(run.field, &answers)
            .run_accessible(&mut output, &mut Answers::Reader(&mut input));
        let error = result.err().map(|err| err.to_string()).unwrap_or_default();
        let place = format!("field {} with {:?}", run.field, run.input);
        assert_eq!(String::from_utf8(output).unwrap(), run.output, "{place}");
        assert_eq!(error, run.error, "{place}");
        assert_eq!(answers.dump(), run.values, "{place}");
    }

    let mut env = TestEnv::lock();
    env.set("TERM", "dumb");
    let answers = Answered::new();
    let mut output = Vec::new();
    let mut input: &[u8] = b"y\n";
    confirm(&answers)
        .run_accessible(&mut output, &mut Answers::Reader(&mut input))
        .unwrap();
    assert_eq!(String::from_utf8(output).unwrap(), golden.form);
    assert_eq!(answers.dump(), golden.form_values);
}

#[test]
fn input_that_ends_after_a_wrong_number_keeps_the_answer() {
    let answers = Answered::new();
    let mut output = Vec::new();
    let mut input: Box<dyn Read> = Box::new(&b"99\n"[..]);
    let result = field(2, &answers).run_accessible(&mut output, &mut Answers::Reader(&mut input));
    assert!(result.is_err());
    assert_eq!(answers.choice.get(), "gamma");
}
