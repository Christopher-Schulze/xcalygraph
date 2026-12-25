//! What Python states for templates of Jinja (`src/extract/jinja.rs`): those that it renders, the
//! functions that they get, and the filters, tests and globals that it registers.

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::Lexer;
use super::jinja::{is_name, store};
use super::paired::Paired;
use crate::domain::facts::{Facts, JINJA_NAME, NO_ARITY, NO_BYTE, Ref, RefKind};

/// Calls that render a template named by one of their first two arguments.
const RENDERS: [&str; 8] = [
    "render_template",
    "TemplateResponse",
    "get_template",
    "select_template",
    "render",
    "render_to_string",
    "stream_template",
    "render_block",
];

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let mentions = ["template", "render", ".filters", ".globals", ".tests"];
    if !mentions
        .iter()
        .any(|word| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some())
    {
        return;
    }
    let code = Python(Paired::new(source, Lexer::new_py(source.as_bytes())));
    let scopes = Scopes::new(spans);
    let mut stated = Vec::new();
    for at in 0..code.count() {
        let word = code.at(at);
        if RENDERS.contains(&word) && code.at(at + 1) == "(" && code.before(at, 1) != "def" {
            code.render(at, scopes.at(code.start(at)), facts, &mut stated);
        }
        code.register(at, &mut stated);
    }
    store(facts, stated);
}

struct Python<'t>(Paired<'t>);

impl<'t> std::ops::Deref for Python<'t> {
    type Target = Paired<'t>;

    fn deref(&self) -> &Paired<'t> {
        &self.0
    }
}

impl<'t> Python<'t> {
    fn string(&self, index: usize) -> Option<&'t str> {
        let (_, text) = self.quoted(index)?;
        (!text.contains(['"', '\'', '{', '\\'])).then_some(text)
    }

    /// Names of templates in an argument: a text, a list, both sides of a condition.
    fn templates(&self, part: std::ops::Range<usize>) -> Vec<(&'t str, u32)> {
        let part = if self.at(part.start + 1) == "=" {
            part.start + 2..part.end
        } else {
            part
        };
        let mut condition = false;
        let mut found = Vec::new();
        for at in part.clone() {
            let before = if at == part.start {
                ""
            } else {
                self.before(at, 1)
            };
            let after = if at + 1 == part.end {
                ""
            } else {
                self.at(at + 1)
            };
            match self.at(at) {
                "if" => condition = true,
                "else" => condition = false,
                _ if !condition
                    && matches!(before, "" | "[" | "(" | "," | "else")
                    && matches!(after, "" | "]" | ")" | "," | "if") =>
                {
                    found.extend(self.string(at).map(|name| (name, self.line(at))));
                }
                _ => {}
            }
        }
        found
    }

    /// `helpers.money` if the whole part is one dotted name, `fmt` of `partial(fmt, 1)`.
    fn named(&self, part: std::ops::Range<usize>) -> Option<String> {
        let mut path = String::new();
        for at in part.clone() {
            let word = self.at(at);
            let odd = (at - part.start) % 2 == 1;
            if odd && word == "." || !odd && is_name(word) {
                path.push_str(word);
                continue;
            }
            let partial = odd && word == "(" && self.before(at, 1) == "partial";
            return partial
                .then(|| self.arguments(at).first().cloned())
                .flatten()
                .and_then(|inner| self.named(inner));
        }
        (!path.is_empty() && !path.ends_with('.')).then_some(path)
    }

    /// Whether the file gives a name a function: declared at its top or imported, and hidden by
    /// nothing in the function around.
    fn is_function(facts: &Facts, scope: Option<u32>, path: &str) -> bool {
        let name = path.split('.').next().unwrap_or("");
        let declared = facts.symbols.iter().any(|it| {
            it.parent.is_none()
                && *it.name == *name
                && (it.kind().is_callable() || it.kind().is_type())
        });
        let imported = facts
            .imports
            .iter()
            .any(|import| match import.alias.as_deref() {
                Some(alias) => alias == name,
                None => {
                    import.names.iter().any(|known| **known == *name)
                        || import.names.is_empty() && import.spec.split('.').next() == Some(name)
                }
            });
        let parameter = scope.is_some_and(|scope| {
            let signature = facts.symbols[scope as usize].signature.as_str();
            let list = signature.split_once('(').map_or("", |(_, list)| list);
            list.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                .any(|word| word == name)
        });
        let local = facts
            .bindings
            .iter()
            .any(|it| it.scope == scope && scope.is_some() && *it.name == *name);
        (declared || imported) && !parameter && !local
    }

    fn render(&self, at: usize, scope: Option<u32>, facts: &mut Facts, stated: &mut Vec<String>) {
        let parts = self.arguments(at + 1);
        let named = parts.iter().take(2).enumerate().find_map(|(index, part)| {
            let keyword = self.at(part.start + 1) == "=";
            if keyword && !matches!(self.at(part.start), "name" | "template_name") {
                return None;
            }
            let found = self.templates(part.clone());
            (!found.is_empty()).then_some((index, found))
        });
        let Some((index, names)) = named else { return };
        // `asset=asset`, `{"asset": asset}`
        let mut handed: Vec<(&str, String)> = Vec::new();
        for part in parts.into_iter().skip(index + 1) {
            if self.at(part.start + 1) == "=" {
                let value = self.named(part.start + 2..part.end);
                handed.extend(value.map(|value| (self.at(part.start), value)));
            }
            let display = part.end.saturating_sub(1);
            let open = self.partner.get(display).map_or(display, |&at| at as usize);
            if self.at(open) == "{" && open < display {
                for entry in self.arguments(open) {
                    if self.at(entry.start + 1) == ":"
                        && let Some(key) = self.string(entry.start)
                    {
                        let value = self.named(entry.start + 2..entry.end);
                        handed.extend(value.map(|value| (key, value)));
                    }
                }
            }
        }
        for (name, line) in names {
            facts.refs.push(Ref {
                kind: RefKind::Path,
                name: name.into(),
                qualifier: Some(format!("{JINJA_NAME}view").into()),
                scope,
                line,
                arity: NO_ARITY,
                byte: NO_BYTE,
            });
            for (key, value) in &handed {
                if Self::is_function(facts, scope, value) {
                    stated.push(format!("hand\t{name}\t{key}\t{value}"));
                }
            }
        }
    }

    /// `@app.template_filter("money")`, `env.filters["money"] = money`,
    /// `env.globals.update(money=money)`, `app.add_template_global(money, "money")`
    fn register(&self, at: usize, stated: &mut Vec<String>) {
        let word = self.at(at);
        let kind = ["filter", "test", "global"]
            .into_iter()
            .find(|kind| word.contains(kind) && self.before(at, 1) == ".");
        let Some(kind) = kind else { return };
        let mut put = |name: &str, value: Option<String>| {
            if let Some(value) = value {
                stated.push(format!("{kind}\t{name}\t{value}"));
            }
        };
        let decorator = word
            .strip_prefix("app_template_")
            .or_else(|| word.strip_prefix("template_"));
        if decorator == Some(kind) {
            let mut behind = at + 1;
            let mut name = None;
            if self.at(behind) == "(" {
                name = self
                    .arguments(behind)
                    .into_iter()
                    .find_map(|part| self.string(part.end - 1));
                behind = self.partner[behind] as usize + 1;
            }
            // The function stands behind the other decorators.
            let function = (behind..self.count().min(behind + 64))
                .find(|&at| self.at(at) == "def")
                .map(|at| self.at(at + 1));
            if let Some(function) = function {
                put(name.unwrap_or(function), Some(function.to_owned()));
            }
        } else if let Some(added) = word
            .strip_prefix("add_app_template_")
            .or_else(|| word.strip_prefix("add_template_"))
        {
            if added == kind && self.at(at + 1) == "(" {
                let parts = self.arguments(at + 1);
                let function = parts.first().and_then(|part| self.named(part.clone()));
                let name = parts.get(1).and_then(|part| self.string(part.end - 1));
                let own = function.clone().unwrap_or_default();
                put(
                    name.unwrap_or(own.rsplit('.').next().unwrap_or("")),
                    function,
                );
            }
        } else if word.strip_suffix('s') == Some(kind) {
            match (self.at(at + 1), self.at(at + 2)) {
                ("[", _) if self.at(at + 3) == "]" && self.at(at + 4) == "=" => {
                    if let Some(name) = self.string(at + 2) {
                        let line = self.line(at + 5);
                        // The expression goes to the end of its line or its bracket.
                        let mut end = at + 5;
                        while end < self.count() && self.line(end) == line {
                            end = if self.opens(end) {
                                self.behind(end)
                            } else {
                                end + 1
                            };
                        }
                        put(name, self.named(at + 5..end));
                    }
                }
                (".", "update") if self.at(at + 3) == "(" => {
                    for part in self.arguments(at + 3) {
                        if self.at(part.start + 1) == "=" {
                            put(self.at(part.start), self.named(part.start + 2..part.end));
                        } else if self.at(part.start) == "{" {
                            for entry in self.arguments(part.start) {
                                if let Some(name) = self.string(entry.start) {
                                    put(name, self.named(entry.start + 2..entry.end));
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_states_templates_and_filters() {
        let mut facts = Facts::default();
        facts.imports.push(crate::domain::facts::Import {
            spec: "h".into(),
            alias: None,
            names: ["asset", "f", "g"].map(Into::into).to_vec(),
            line: 1,
            reexport: false,
            type_only: false,
        });
        add(
            "from h import asset, f, g\n# it's\n@app.template_filter('money')\n@other\ndef fmt(x): pass\n@bp.app_template_test()\ndef vip(x): pass\nenv.filters['cut'] = helpers.cut\nenv.filters['half'] = functools.partial(fmt, 1)\nenv.filters['made'] = make(1)\nenv.globals.update(url=url_for, **more)\nenv.tests.update({'odd': is_odd})\nrender_template('a.html' if x else 'b.html', asset=asset, title='t', user=user)\nrender(request, 'c.html', {'f': f, 'g': g(1)})\nrender(f'{x}.html')\napp.add_template_global(now, 'today')\ndef render(x): pass\n",
            &Spans::default(),
            &mut facts,
        );
        let lines = facts.source_identities.take().unwrap_or_default();
        let refs: Vec<String> = facts
            .refs
            .iter()
            .map(|it| format!("{} {}", it.name, it.line))
            .collect();
        assert_eq!(refs, ["a.html 13", "b.html 13", "c.html 14"]);
        assert_eq!(
            lines[0].identity,
            "filter\tmoney\tfmt\ntest\tvip\tvip\nfilter\tcut\thelpers.cut\nfilter\thalf\tfmt\nglobal\turl\turl_for\ntest\todd\tis_odd\nhand\ta.html\tasset\tasset\nhand\tb.html\tasset\tasset\nhand\tc.html\tf\tf\nglobal\ttoday\tnow"
        );
    }
}
