//! Keys of an imported JSON file that a script reads: `config.server.port` behind
//! `import config from "./settings.json"` or `require("./settings.json")`. The resolver checks
//! them against the keys of that file.

use super::fast::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{Facts, JSON_READ, NO_ARITY, Ref, RefKind};

pub(super) fn add(source: &str, facts: &mut Facts) {
    let aliases: Vec<String> = facts
        .imports
        .iter()
        .filter(|import| import.spec.ends_with(".json"))
        .filter_map(|import| import.alias.as_deref().map(str::to_owned))
        .collect();
    if aliases.is_empty() {
        return;
    }
    let tokens: Vec<Token> = Lexer::new_ts(source.as_bytes())
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    let reader = Reader {
        source,
        tokens: &tokens,
    };
    let mut found: Vec<(usize, String, usize)> = Vec::new();
    for at in 0..tokens.len() {
        let Some(alias) = aliases.iter().position(|alias| alias == reader.text(at)) else {
            continue;
        };
        if at > 0 && matches!(reader.text(at - 1), "." | "import" | "as") {
            continue;
        }
        let (path, behind) = reader.path(at + 1);
        // `const { port, tls: { cert } } = config.server`
        let taken = at >= 2 && reader.text(at - 1) == "=" && reader.text(at - 2) == "}";
        if taken && matches!(reader.text(behind), ";" | "," | "" | ")") | reader.breaks(behind) {
            reader.pattern(at - 2, &path, &mut |name, key| {
                found.push((name, key, alias))
            });
        } else if !path.is_empty() {
            found.push((at, path, alias));
        }
    }
    for (at, key, alias) in found {
        let token = tokens[at];
        let scope = (0_u32..)
            .zip(&facts.symbols)
            .filter(|(_, symbol)| symbol.line <= token.line && token.line <= symbol.end_line)
            .min_by_key(|(_, symbol)| symbol.end_line - symbol.line)
            .map(|(symbol, _)| symbol);
        facts.refs.push(Ref {
            kind: RefKind::Value,
            name: key.into(),
            qualifier: Some(format!("{JSON_READ}{}", aliases[alias]).into()),
            scope,
            line: token.line,
            arity: NO_ARITY,
            byte: token.start,
        });
    }
}

struct Reader<'a> {
    source: &'a str,
    tokens: &'a [Token],
}

impl<'a> Reader<'a> {
    fn text(&self, at: usize) -> &'a str {
        self.tokens.get(at).map_or("", |token| {
            &self.source[token.start as usize..token.end as usize]
        })
    }

    /// Whether the token starts a line.
    fn breaks(&self, at: usize) -> bool {
        at > 0
            && self
                .tokens
                .get(at)
                .is_some_and(|token| token.line > self.tokens[at - 1].line)
    }

    /// `.server["port"]` from `at` on as `server.port`, and the token behind it. A method of the
    /// value (`list.map(...)`) and a computed key end the path.
    fn path(&self, mut at: usize) -> (String, usize) {
        let mut path = String::new();
        loop {
            let mut next = at;
            if matches!(self.text(next), "?" | "!") && self.text(next + 1) == "." {
                next += 1;
            }
            let (key, behind) = match self.text(next) {
                "." if self.text(next + 1) == "[" => {
                    at = next + 1;
                    continue;
                }
                "." => (self.text(next + 1), next + 2),
                "[" if self.text(next + 2) == "]" => {
                    let key = self.text(next + 1);
                    if !key.starts_with(['"', '\'']) {
                        return (path, at);
                    }
                    (key.trim_matches(['"', '\'']), next + 3)
                }
                _ => return (path, at),
            };
            if key.is_empty() || self.text(behind) == "(" {
                return (path, at);
            }
            if !path.is_empty() {
                path.push('.');
            }
            path.push_str(key);
            at = behind;
        }
    }

    /// The keys an object pattern takes out, from its closing brace at `close`.
    fn pattern(&self, close: usize, outer: &str, found: &mut dyn FnMut(usize, String)) {
        let mut depth = 0_usize;
        let mut open = close;
        loop {
            match self.text(open) {
                "}" => depth += 1,
                "{" => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            let Some(before) = open.checked_sub(1) else {
                return;
            };
            open = before;
        }
        let mut outer = vec![outer.to_owned()];
        let mut at = open + 1;
        while at < close {
            match self.text(at) {
                "}" => {
                    outer.pop();
                }
                // A default value names nothing of the file.
                "=" => {
                    while at < close && !matches!(self.text(at + 1), "," | "}") {
                        at += 1;
                    }
                }
                "." => at += 1,
                word if self.tokens[at].kind == Tok::Word => {
                    let around = outer.last().map_or("", String::as_str);
                    let key = if around.is_empty() {
                        word.to_owned()
                    } else {
                        format!("{around}.{word}")
                    };
                    if self.text(at + 1) == ":" && self.text(at + 2) == "{" {
                        outer.push(key);
                        at += 2;
                    } else {
                        found(at, key);
                        if self.text(at + 1) == ":" {
                            at += 2;
                        }
                    }
                }
                _ => {}
            }
            at += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::facts::Import;

    fn reads(source: &str) -> Vec<String> {
        let mut facts = Facts {
            imports: vec![Import {
                spec: "./settings.json".into(),
                alias: Some("config".into()),
                ..Import::default()
            }],
            ..Facts::default()
        };
        add(source, &mut facts);
        facts.refs.iter().map(|it| it.name.to_string()).collect()
    }

    #[test]
    fn member_paths_and_patterns_name_keys() {
        for (source, expected) in [
            ("listen(config.server.port)", &["server.port"][..]),
            ("x = config?.server?.['host']", &["server.host"]),
            ("config['a-b'].c.map(f)", &["a-b.c"]),
            ("config.server[name].x", &["server"]),
            (
                "const { port, tls: { cert = 1, key: k }, ...rest } = config.server;",
                &["server.port", "server.tls.cert", "server.tls.key"],
            ),
            ("const { name } = config\nnext()", &["name"]),
            ("other.config.port; import config from 'x'; f(config)", &[]),
        ] {
            assert_eq!(reads(source), expected, "{source}");
        }
        let source = "const { a: { b } } = config.c?.['d'].e";
        for end in 0..source.len() {
            reads(&source[..end]);
        }
    }
}
