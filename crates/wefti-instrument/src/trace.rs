//! Convert instrumentation snippets to Chrome Trace Event Format.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::Path;

use wefti_base::BString;
use wefti_host::path;
use wefti_json::{Value, write_styled_expanded};

use crate::{InstrumentError, invalid};

struct Event {
    start: u64,
    duration: u64,
    role: BString,
    name: BString,
    args: Value,
}

fn number(value: Option<&Value>) -> Option<u64> {
    match value {
        Some(Value::UInt(n)) => Some(*n),
        Some(Value::Int(n)) => u64::try_from(*n).ok(),
        _ => None,
    }
}

impl Event {
    fn from_snippet(args: Value) -> Result<Self, InstrumentError> {
        let Value::Object(fields) = &args else {
            return Err(invalid("A trace snippet must be an object."));
        };
        let field = |key: &str| fields.get(key.as_bytes());
        let text = |key| match field(key) {
            Some(Value::String(text)) => Some(text.clone()),
            _ => None,
        };
        let role = text("role").ok_or_else(|| invalid("The trace snippet has no role."))?;
        let start = number(field("timeStart"))
            .ok_or_else(|| invalid("The trace snippet has no start time."))?;
        let duration = number(field("duration"))
            .ok_or_else(|| invalid("The trace snippet has no duration."))?;
        let detail = match role.as_slice() {
            b"compile" => text("source"),
            b"link" => text("target"),
            b"custom" => text("command"),
            b"test" => text("testName"),
            b"install" => text("workingDir").and_then(|dir| {
                let dir = path::to_native(&dir);
                dir.file_name()
                    .map(|name| path::from_native(Path::new(name)))
            }),
            _ => None,
        };
        let mut name = role.clone();
        if let Some(detail) = detail {
            name.extend_from_slice(b": ");
            name.extend_from_slice(&detail);
        }
        Ok(Self {
            start,
            duration,
            role,
            name,
            args,
        })
    }

    fn json(self, thread: u64) -> Value {
        Value::object_from([
            ("name", Value::String(self.name)),
            ("cat", Value::String(self.role)),
            ("ph", Value::string("X")),
            ("ts", Value::UInt(self.start.saturating_mul(1000))),
            ("dur", Value::UInt(self.duration.saturating_mul(1000))),
            ("pid", Value::UInt(0)),
            ("tid", Value::UInt(thread)),
            ("args", self.args),
        ])
    }
}

/// Serialize trace events in the CMake trace file layout.
///
/// CMake writes each event at the top level and joins the events with `,`
/// inside `[` and `]`, for example `[{\n\t"args" : ...\n},{\n...\n}]\n`.
pub(crate) fn trace_bytes(events: &[Value]) -> BString {
    let mut out = BString::from("[");
    for (index, event) in events.iter().enumerate() {
        if index != 0 {
            out.push(b',');
        }
        out.extend_from_slice(&write_styled_expanded(event, "\t"));
    }
    out.extend_from_slice(b"]\n");
    out
}

pub(crate) fn trace_events(
    snippets: impl IntoIterator<Item = Value>,
) -> Result<Vec<Value>, InstrumentError> {
    let mut events = snippets
        .into_iter()
        .map(Event::from_snippet)
        .collect::<Result<Vec<_>, _>>()?;
    events.sort_by_key(|event| event.start);
    let mut busy = BinaryHeap::<Reverse<(u64, u64)>>::new();
    let mut free = BinaryHeap::<Reverse<u64>>::new();
    let mut next_thread = 1;
    let events = events
        .into_iter()
        .map(|event| {
            while busy
                .peek()
                .is_some_and(|Reverse((end, _))| *end <= event.start)
            {
                if let Some(Reverse((_, thread))) = busy.pop() {
                    free.push(Reverse(thread));
                }
            }
            let thread = free.pop().map_or_else(
                || {
                    let thread = next_thread;
                    next_thread += 1;
                    thread
                },
                |Reverse(thread)| thread,
            );
            busy.push(Reverse((
                event.start.saturating_add(event.duration),
                thread,
            )));
            event.json(thread)
        })
        .collect();
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_bytes_join_top_level_events() {
        // CMake 4.5.1 writes `[{` ... `},{` ... `}]` and expands each non-empty array.
        let event = |tid| {
            Value::object_from([
                ("outputs", Value::Array(vec![Value::string("libfoo.a")])),
                ("tid", Value::UInt(tid)),
            ])
        };
        assert_eq!(
            trace_bytes(&[event(1), event(2)]).as_slice(),
            b"[{\n\t\"outputs\" : \n\t[\n\t\t\"libfoo.a\"\n\t],\n\t\"tid\" : 1\n},{\n\t\"outputs\" : \n\t[\n\t\t\"libfoo.a\"\n\t],\n\t\"tid\" : 2\n}]\n"
        );
        assert_eq!(trace_bytes(&[]).as_slice(), b"[]\n");
    }
}
