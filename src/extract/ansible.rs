//! Ansible sources: the variables of a role or an inventory as declarations, and the templates
//! that a task renders. Templates themselves are read by `src/extract/jinja.rs`.

use super::yaml::Entry;
use crate::domain::facts::{
    self, Facts, JINJA_NAME, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind, Symbol, ValueKind,
};

/// Modules that render a template.
const TEMPLATES: [&str; 4] = [
    "template",
    "ansible.builtin.template",
    "win_template",
    "ansible.windows.win_template",
];
const FACTS: [&str; 2] = ["set_fact", "ansible.builtin.set_fact"];

/// Folders of a role whose files declare variables at their top.
const DECLARES: [&str; 2] = ["defaults", "vars"];

pub(super) fn extract(path: &str, text: &str, facts: &mut Facts) {
    let declares = declares(path, text);
    let mentions = ["template", "set_fact", "register:"];
    if !declares && !mentions.iter().any(|word| text.contains(word)) || path.starts_with('.') {
        return;
    }
    let (entries, _) = super::yaml::parse(text);
    if declares {
        for entry in entries.iter().filter(|entry| entry.path.is_empty()) {
            declare(facts, entry);
        }
        return;
    }
    for (at, entry) in entries.iter().enumerate() {
        // One task: a mapping in a list, but not in the list of a loop.
        let own = &entry.path;
        let listed = own.last().is_some_and(|part| part == "[]");
        let looped = own.len() > 1 && is_loop(&own[own.len() - 2]);
        if !entry.key.is_empty() || !listed || looped || entry.kind != Some(ValueKind::Object) {
            continue;
        }
        let inside = entries[at + 1..]
            .iter()
            .take_while(|it| it.path.starts_with(own) && !(it.path == *own && it.key.is_empty()));
        task(facts, own.len(), &inside.collect::<Vec<_>>());
    }
}

/// Whether a file declares the variables of a role or an inventory: below `roles/`, at the top of
/// a repository that is a role, or in the folders of hosts and groups. Manifests of other tools
/// can lie in folders of the same name.
fn declares(path: &str, text: &str) -> bool {
    let folders: Vec<&str> = path.split('/').collect();
    let near = &folders[folders.len().saturating_sub(3)..folders.len() - 1];
    let inventory = near
        .iter()
        .any(|folder| matches!(*folder, "host_vars" | "group_vars"));
    let role = near.iter().any(|folder| DECLARES.contains(folder))
        && (folders.contains(&"roles")
            || DECLARES.contains(&folders[0])
            || folders.last().is_some_and(|name| name.starts_with("main.")));
    let manifest = text.lines().any(|line| {
        ["apiVersion:", "openapi:", "swagger:"]
            .iter()
            .any(|key| line.starts_with(key))
    });
    (inventory || role) && !manifest
}

fn is_loop(key: &str) -> bool {
    key == "loop" || key.starts_with("with_")
}

fn declare(facts: &mut Facts, entry: &Entry) {
    if entry.key.is_empty() {
        return;
    }
    // Values can be secrets; only the name of a template says where to look.
    let template = [".j2", ".jinja", ".jinja2"]
        .iter()
        .any(|suffix| entry.value.ends_with(suffix));
    let value = match entry.kind {
        _ if template => entry.value.as_str(),
        Some(ValueKind::Object) => "{..}",
        Some(ValueKind::Array) => "[..]",
        Some(ValueKind::String) => "text",
        Some(ValueKind::Number) => "number",
        Some(ValueKind::Bool) => "bool",
        _ => "?",
    };
    facts.symbols.push(Symbol {
        kind: Some(SymKind::Var),
        name: entry.key.as_str().into(),
        line: entry.line,
        end_line: entry.end.max(entry.line),
        signature: facts::clip_space(&format!("{}: {value}", entry.key), 160).into(),
        exported: true,
        ..Symbol::default()
    });
}

fn task(facts: &mut Facts, depth: usize, inside: &[&Entry]) {
    for entry in inside {
        let direct = entry.path.len() == depth;
        let parent = (entry.path.len() == depth + 1).then(|| entry.path[depth].as_str());
        if direct && entry.key == "register" {
            facts.symbols.push(Symbol {
                kind: Some(SymKind::Var),
                name: entry.value.as_str().into(),
                line: entry.line,
                end_line: entry.line,
                signature: format!("register: {}", entry.value).into(),
                exported: true,
                ..Symbol::default()
            });
        } else if parent.is_some_and(|parent| FACTS.contains(&parent)) && entry.key != "cacheable" {
            declare(facts, entry);
        } else if direct && TEMPLATES.contains(&entry.key.as_str()) {
            // `template: src=site.conf.j2 dest=/etc/site.conf`
            if let Some(source) = argument(&entry.value) {
                render(facts, source, entry.line, depth, inside);
            }
        } else if parent.is_some_and(|parent| TEMPLATES.contains(&parent)) && entry.key == "src" {
            render(facts, &entry.value, entry.line, depth, inside);
        }
    }
}

fn argument(text: &str) -> Option<&str> {
    let at = text
        .match_indices("src=")
        .find(|(at, _)| *at == 0 || text.as_bytes()[at - 1].is_ascii_whitespace())?
        .0;
    let value = &text[at + 4..];
    match value.chars().next()? {
        quote @ ('"' | '\'') => value[1..].split(quote).next(),
        _ => value.split_whitespace().next(),
    }
}

fn render(facts: &mut Facts, source: &str, line: u32, depth: usize, inside: &[&Entry]) {
    let mut push = |form: &str, name: &str| {
        facts.refs.push(Ref {
            kind: RefKind::Path,
            name: name.into(),
            qualifier: Some(format!("{JINJA_NAME}{form}").into()),
            scope: None,
            line,
            arity: NO_ARITY,
            byte: NO_BYTE,
        });
    };
    let Some((before, rest)) = source.split_once("{{") else {
        push("role", source);
        return;
    };
    let Some((inner, behind)) = rest.split_once("}}") else {
        return;
    };
    let inner = inner.trim();
    if behind.contains("{{") {
        return;
    }
    // `src: "{{ item }}.j2"` over a list that is written out, `{{ item.src }}` over mappings.
    if inner == "item" || inner.starts_with("item.") {
        let key = inner.strip_prefix("item.").unwrap_or("");
        for entry in inside.iter().filter(|entry| {
            let list = entry.path.len() >= depth + 2 && is_loop(&entry.path[depth]);
            list && entry.key == key && entry.path.len() == depth + 2
        }) {
            if entry.kind == Some(ValueKind::String) {
                push("role", &format!("{before}{}{behind}", entry.value));
            }
        }
    } else if before.is_empty()
        && behind.is_empty()
        && inner
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        push("role-variable", inner);
    }
}
