//! Objects that a call hands to a framework: `dispatch(new BanUser(..))`, `BanUser::dispatch(..)`,
//! `event($event)`, `mediator.Send(new GetOrders(..))`. The resolver finds the methods that the
//! framework runs with an object of that class (`src/resolve/messages.rs`).

use super::constant_reads::Scopes;
use super::engine::Spans;
use crate::domain::facts::{Facts, MESSAGE, NO_ARITY, Ref, RefKind};
use crate::domain::filetype::FileType;

/// Functions of Laravel and methods of MediatR and its like that take a message.
fn senders(file_type: FileType) -> &'static [&'static str] {
    match file_type {
        FileType::Php => &[
            "dispatch",
            "dispatchSync",
            "dispatchNow",
            "dispatchAfterResponse",
            "event",
        ],
        FileType::CSharp => &["Send", "Publish", "CreateStream"],
        _ => &[],
    }
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'\\')
}

/// The word that ends in front of `end`.
fn word_before(text: &str, end: usize) -> &str {
    let front = &text.as_bytes()[..end];
    let length = front
        .iter()
        .rev()
        .take_while(|byte| is_word(**byte))
        .count();
    text.get(end - length..end).unwrap_or("")
}

fn word_at(text: &str) -> &str {
    let length = text.bytes().take_while(|byte| is_word(*byte)).count();
    text.get(..length).unwrap_or("")
}

pub(super) fn add(file_type: FileType, text: &str, spans: &Spans, facts: &mut Facts) {
    let senders = senders(file_type);
    let mut found: Vec<(usize, String)> = Vec::new();
    for sender in senders {
        for at in memchr::memmem::find_iter(text.as_bytes(), sender.as_bytes()) {
            let end = at + sender.len();
            let rest = &text[end..];
            let own = at == 0 || !is_word(text.as_bytes()[at - 1]);
            // `Send<int>(..)`
            let open = match rest.starts_with('<') {
                true => rest.find(">(").map(|at| at + 1),
                false => Some(0),
            };
            let argument = open.and_then(|open| rest.get(open..)?.strip_prefix('('));
            let (Some(argument), true) = (argument, own) else {
                continue;
            };
            if let Some(object) = object(file_type, text, at, argument) {
                found.push((at, object));
            }
        }
    }
    if found.is_empty() {
        return;
    }
    found.sort();
    let scopes = Scopes::new(spans);
    let (mut line, mut counted) = (1_u32, 0_usize);
    for (at, object) in found {
        line += memchr::memchr_iter(b'\n', &text.as_bytes()[counted..at]).count() as u32;
        counted = at;
        facts.refs.push(Ref {
            kind: RefKind::Call,
            name: object.as_str().into(),
            qualifier: Some(MESSAGE.into()),
            scope: scopes.at(at),
            line,
            arity: NO_ARITY,
            byte: at as u32,
        });
    }
}

/// What a call sends: `BanUser` for a new object, `BanUser::fromRequest` for one that a method of
/// the class makes, `$job` or `command` for a variable.
fn object(file_type: FileType, text: &str, at: usize, argument: &str) -> Option<String> {
    let front = text[..at].trim_end();
    let class = |name: &str| {
        let last = name.rsplit('\\').next().unwrap_or(name);
        last.starts_with(|first: char| first.is_ascii_uppercase())
    };
    if file_type == FileType::Php {
        if front.ends_with("function") {
            return None;
        }
        if let Some(owner) = front.strip_suffix("::") {
            let owner = word_before(owner, owner.len());
            // `Bus::dispatch(new BanUser(..))` hands on its argument.
            if class(owner) && !matches!(owner, "Bus" | "Event") {
                return Some(owner.to_owned());
            }
        }
    } else if !front.ends_with('.') {
        return None;
    }
    let argument = argument.trim_start();
    if let Some(made) = argument.strip_prefix("new ") {
        let name = word_at(made.trim_start());
        return class(name).then(|| name.to_owned());
    }
    let variable = argument.starts_with('$');
    let name = word_at(argument.trim_start_matches('$'));
    let rest = &argument[name.len() + usize::from(variable)..];
    if let Some(method) = rest.strip_prefix("::").filter(|_| class(name)) {
        let method = word_at(method);
        return (method != "class").then(|| format!("{name}::{method}"));
    }
    let whole = rest.trim_start().starts_with([')', ',']);
    let named = !name.is_empty() && whole && (variable || file_type == FileType::CSharp);
    let plain = name.starts_with(|first: char| first.is_ascii_lowercase() || first == '_');
    (named && plain).then(|| format!("${name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_object_of_a_call_is_read() {
        use FileType::{CSharp, Php};
        for (file_type, source, expected) in [
            (Php, "$this->dispatchSync(new BanUser($a));", "BanUser"),
            (
                Php,
                "dispatch(\n    new \\App\\Jobs\\BanUser($a));",
                "\\App\\Jobs\\BanUser",
            ),
            (Php, "BanUser::dispatch($a);", "BanUser"),
            (Php, "Bus::dispatch(new BanUser);", "BanUser"),
            (
                Php,
                "$this->dispatch(BanUser::fromRequest($r));",
                "BanUser::fromRequest",
            ),
            (Php, "event($event);", "$event"),
            (Php, "$this->dispatch('BanUser');\n$job = new BanUser;", ""),
            (Php, "Event::assertDispatched(BanUser::class);", ""),
            (Php, "public function dispatch($job)", ""),
            (Php, "$this->event(BanUser::class);", ""),
            (Php, "$prevent(new BanUser)", ""),
            (CSharp, "_mediator.Send(new GetOrders(1))", "GetOrders"),
            (
                CSharp,
                "await mediator.Send<int>(command, token);",
                "$command",
            ),
            (CSharp, "mediator.Publish(notification)", "$notification"),
            (CSharp, "Send(new GetOrders(1))", ""),
            (CSharp, "mediator.Send(Make(1))", ""),
        ] {
            let mut facts = Facts::default();
            add(file_type, source, &Spans::default(), &mut facts);
            let names: Vec<&str> = facts.refs.iter().map(|it| it.name.as_str()).collect();
            assert_eq!(names.join(", "), expected, "{source}");
        }
    }
}
