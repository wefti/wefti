// SPDX-License-Identifier: MIT OR Apache-2.0

//! Export the terminal cells before the renderer adds ANSI escape sequences.
//! Run `cargo test -p wefti-cli --lib motion::export::write_scenes -- --ignored --exact`.

use std::path::Path;

use wefti_host::{Host, HostResult, NativeHost, WriteMode};
use wefti_json::{Value, write_compact};

use super::canvas::{Canvas, Color};
use super::frame::{Art, Frame};
use super::generated_art::Role;
use super::{State, TICK};

const TOTAL: u32 = 12;
const TICKS_PER_JOB: u32 = 6;
const LAST: u32 = TOTAL * TICKS_PER_JOB;
const OUTPUT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../site/data/scenes.json");

fn sample(tick: u32, state: State) -> Frame<'static> {
    let done = (tick / TICKS_PER_JOB) as usize;
    Frame {
        task: "Build",
        width: 80,
        height: 24,
        done,
        previous: done.saturating_sub(1),
        state,
        total: TOTAL as usize,
        running: usize::from(state == State::Running),
        label: "",
        elapsed: TICK * tick,
        since_added: (done > 0).then_some(TICK * (tick % TICKS_PER_JOB)),
    }
}

struct Encoder {
    glyphs: Vec<char>,
    palette: Vec<Color>,
    previous: Vec<u32>,
}

fn index<T: PartialEq>(values: &mut Vec<T>, value: T) -> u32 {
    if let Some(i) = values.iter().position(|v| v == &value) {
        i as u32
    } else {
        values.push(value);
        (values.len() - 1) as u32
    }
}

impl Encoder {
    // Each change uses 12 bits for the cell number, 10 for the glyph
    // and 5 each for the foreground and background. Both themes share the cells.
    fn delta(&mut self, canvas: Canvas) -> Value {
        let mut changes = Vec::new();
        for (i, (cell, old)) in canvas.cells.into_iter().zip(&mut self.previous).enumerate() {
            let glyph = index(&mut self.glyphs, cell.glyph);
            let fg = index(&mut self.palette, cell.fg);
            let bg = index(&mut self.palette, cell.bg);
            let value = glyph << 10 | fg << 5 | bg;
            if *old != value {
                *old = value;
                changes.push(Value::UInt((i as u64) << 20 | u64::from(value)));
            }
        }
        Value::Array(changes)
    }

    fn colors(&self, light: bool) -> Value {
        Value::array_from(self.palette.iter().map(|color| {
            let [r, g, b] = color.rgb(light);
            Value::string(format!("#{r:02x}{g:02x}{b:02x}"))
        }))
    }
}

fn scene(art: Art, id: &str, title: &str, description: &str) -> Value {
    let (cols, rows) = art.size();
    let mut encoder = Encoder {
        glyphs: vec![' '],
        palette: vec![Color::Weaver(Role::Clear)],
        previous: vec![0; cols * rows],
    };
    let frames = Value::array_from((0..=LAST).map(|tick| {
        let state = if tick == LAST {
            State::Done
        } else {
            State::Running
        };
        encoder.delta(sample(tick, state).artwork(art, true))
    }));
    // A failure can occur at any count, including the final job.
    encoder.previous.fill(0);
    let failures =
        Value::array_from((0..=TOTAL).map(|done| {
            encoder.delta(sample(done * TICKS_PER_JOB, State::Failed).artwork(art, true))
        }));
    assert!(cols * rows <= 4096 && encoder.glyphs.len() <= 1024 && encoder.palette.len() <= 32);
    Value::object_from([
        ("id", Value::string(id)),
        ("title", Value::string(title)),
        ("description", Value::string(description)),
        ("cols", Value::UInt(cols as u64)),
        ("rows", Value::UInt(rows as u64)),
        ("dark", encoder.colors(false)),
        ("light", encoder.colors(true)),
        (
            "glyphs",
            Value::string(encoder.glyphs.iter().collect::<String>()),
        ),
        ("frames", frames),
        ("failures", failures),
    ])
}

fn export() -> Vec<u8> {
    let scenes = [
        scene(
            Art::Cat,
            "cat",
            "kitten",
            "A kitten unwinds a ball of yarn.",
        ),
        scene(
            Art::Cabin,
            "cabin",
            "cabin",
            "Lights come on inside a cabin and along the path.",
        ),
        scene(
            Art::Train,
            "train",
            "train",
            "A steam train moves along a growing track.",
        ),
        scene(
            Art::Weaver,
            "weaver",
            "weaver",
            "A weaver bird builds a hanging nest.",
        ),
    ];
    let counts = (0..=LAST).map(|tick| Value::UInt(sample(tick, State::Running).done as u64));
    let data = Value::object_from([
        ("tickMs", Value::UInt(TICK.as_millis() as u64)),
        ("total", Value::UInt(TOTAL.into())),
        ("counts", Value::array_from(counts)),
        ("scenes", Value::array_from(scenes)),
    ]);
    let mut json = write_compact(&data).to_vec();
    json.push(b'\n');
    json
}

#[test]
#[ignore = "Update the website preview after a change to the renderer"]
fn write_scenes() -> HostResult<()> {
    NativeHost::new()?.write(Path::new(OUTPUT), &export(), WriteMode::TruncateRegular)
}

#[test]
fn website_matches_the_terminal() {
    assert!(
        export() == include_bytes!("../../../../site/data/scenes.json"),
        "Run cargo test -p wefti-cli --lib motion::export::write_scenes -- --ignored --exact"
    );
}
