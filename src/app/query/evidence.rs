//! A bounded evidence bundle for a named configuration key or environment variable.
//! Definitions and documents are retained source sites; tests use graph relations.

use std::collections::BTreeMap;

use super::find::Hit;
use super::output::{OutputFact, Value, Writer, json_object};
use super::{Filter, Index, Node, impact, show};
use crate::domain::facts::SymKind;
use crate::domain::filetype::contains_word;
use crate::domain::graph::{
    ENV_SETUP_WRITE, EdgeKind, SiteKind, is_env_definition, is_env_read, is_env_write,
};
use crate::domain::role::Role;
use crate::infra::store::derived::{EdgeRecord, EnvRecord};

const MAX_BUNDLES: usize = 2;
/// Words of a query that are looked up as settings.
const MAX_NAMES: usize = 16;
const RANKED_HITS: usize = 32;

struct Site<'a> {
    path: &'a str,
    line: u32,
    exact: bool,
}

struct Test<'a> {
    path: &'a str,
    line: u32,
    exact: bool,
    reader_path: Option<&'a str>,
    intermediary_path: Option<&'a str>,
    intermediary_name: Option<std::borrow::Cow<'a, str>>,
    call_line: Option<u32>,
    reader_call: Option<(&'a str, u32)>,
    command: Option<String>,
}

impl Test<'_> {
    fn relation(&self) -> &'static str {
        if self.reader_call.is_some() {
            "t3"
        } else if self.intermediary_name.is_some() {
            "t2"
        } else {
            "t"
        }
    }
}

struct Bundle<'a> {
    name: &'a str,
    definition: Option<Site<'a>>,
    /// Further definitions: one per environment that a deployment describes.
    more_definitions: usize,
    read: Option<Site<'a>>,
    /// When the shown line reads: `else of os.environ.get("A")` says that A wins.
    when: Option<String>,
    /// The read names a value for the case that the setting is missing.
    default: bool,
    /// Files with further readers.
    more_readers: usize,
    writer: Option<Site<'a>>,
    test: Option<Test<'a>>,
    document: Option<Site<'a>>,
}

impl OutputFact for Bundle<'_> {
    fn text(&self) -> String {
        let mut text = format!("~ {}", self.name);
        for (role, marker, site) in [
            (
                "definition",
                if self.definition.as_ref().is_some_and(|site| !site.exact) {
                    "<definition?"
                } else {
                    "<definition"
                },
                self.definition.as_ref().map(|site| (site.path, site.line)),
            ),
            (
                "read",
                if self.read.as_ref().is_some_and(|site| !site.exact) {
                    "<read?"
                } else {
                    "<read"
                },
                self.read.as_ref().map(|site| (site.path, site.line)),
            ),
            (
                "write",
                "<write",
                self.writer.as_ref().map(|site| (site.path, site.line)),
            ),
            (
                "doc",
                "<doc?",
                self.document.as_ref().map(|site| (site.path, site.line)),
            ),
        ] {
            match site {
                Some((path, line)) => text.push_str(&format!(" {marker} {path}:{line}")),
                None => text.push_str(&format!(" -{role}")),
            }
            if role == "definition" && self.more_definitions > 0 {
                text.push_str(&format!(" +{}", self.more_definitions));
            }
            if role == "read" {
                if self.more_readers > 0 {
                    text.push_str(&format!(" +{} files", self.more_readers));
                }
                if self.default {
                    text.push_str(" default");
                }
                if let Some(when) = &self.when {
                    text.push_str(&format!(" {when}"));
                }
            }
        }
        match &self.test {
            Some(test) => {
                text.push_str(&format!(
                    " <{}{} {}:{}",
                    test.relation(),
                    if test.exact { "" } else { "?" },
                    test.path,
                    test.line
                ));
                if let Some(name) = &test.intermediary_name {
                    text.push_str(&format!(
                        " <via {} {}:{}",
                        name,
                        test.intermediary_path.unwrap_or(""),
                        test.call_line.unwrap_or(0),
                    ));
                }
                if let Some((path, line)) = test.reader_call {
                    text.push_str(&format!(" <via {path}:{line}"));
                }
            }
            None => text.push_str(" -t"),
        }
        if let Some(command) = self.test.as_ref().and_then(|test| test.command.as_ref()) {
            text.push_str(&format!(" <run {command}"));
        }
        text
    }

    fn json_line(&self) -> String {
        let mut fields = vec![
            ("t", Value::Str("evidence")),
            ("name", Value::Str(self.name)),
        ];
        let mut roles = Vec::new();
        for (role, site) in [
            ("definition", self.definition.as_ref()),
            ("read", self.read.as_ref()),
            ("write", self.writer.as_ref()),
        ] {
            if let Some(site) = site {
                let mut fields = vec![
                    ("role", Value::Str(role)),
                    ("path", Value::Str(site.path)),
                    ("line", Value::Int(u64::from(site.line))),
                    (
                        "confidence",
                        Value::Str(if site.exact { "exact" } else { "inferred" }),
                    ),
                ];
                if role == "definition" && self.more_definitions > 0 {
                    fields.push(("more", Value::Int(self.more_definitions as u64)));
                }
                if role == "read" {
                    if self.more_readers > 0 {
                        fields.push(("more_files", Value::Int(self.more_readers as u64)));
                    }
                    if self.default {
                        fields.push(("default", Value::Str("yes")));
                    }
                    if let Some(when) = &self.when {
                        fields.push(("when", Value::Str(when)));
                    }
                }
                roles.push(fields);
            }
        }
        if let Some(test) = &self.test {
            let mut role = vec![
                ("role", Value::Str("test")),
                ("relation", Value::Str(test.relation())),
                ("path", Value::Str(test.path)),
                ("line", Value::Int(u64::from(test.line))),
                (
                    "confidence",
                    Value::Str(if test.exact { "exact" } else { "inferred" }),
                ),
            ];
            if let Some(name) = &test.intermediary_name {
                role.push(("via", Value::Str(name)));
                role.push(("reader", Value::Str(test.reader_path.unwrap_or(""))));
                role.push((
                    "intermediary_path",
                    Value::Str(test.intermediary_path.unwrap_or("")),
                ));
                role.push((
                    "call_line",
                    Value::Int(u64::from(test.call_line.unwrap_or(0))),
                ));
            }
            if let Some((path, line)) = test.reader_call {
                role.push(("reader_call_path", Value::Str(path)));
                role.push(("reader_call_line", Value::Int(u64::from(line))));
            }
            roles.push(role);
            if let Some(command) = &test.command {
                roles.push(vec![
                    ("role", Value::Str("run")),
                    ("path", Value::Str(test.path)),
                    ("line", Value::Int(u64::from(test.line))),
                    (
                        "confidence",
                        Value::Str(if test.exact { "exact" } else { "inferred" }),
                    ),
                    ("command", Value::Str(command)),
                ]);
            }
        }
        if let Some(site) = &self.document {
            roles.push(vec![
                ("role", Value::Str("document")),
                ("relation", Value::Str("doc")),
                ("path", Value::Str(site.path)),
                ("line", Value::Int(u64::from(site.line))),
                ("confidence", Value::Str("inferred")),
            ]);
        }
        fields.push(("roles", Value::Objects(&roles)));
        let missing = [
            (self.definition.is_none(), "definition"),
            (self.read.is_none(), "read"),
            (self.writer.is_none(), "write"),
            (self.test.is_none(), "test"),
            (self.document.is_none(), "document"),
        ]
        .into_iter()
        .filter(|(missing, _)| *missing)
        .map(|(_, role)| role.to_owned())
        .collect::<Vec<_>>();
        if !missing.is_empty() {
            fields.push(("unavailable", Value::Strings(&missing)));
        }
        json_object(&fields)
    }
}

fn names(query: &str) -> Vec<&str> {
    let mut found = Vec::new();
    for raw in query
        .split(|character: char| !(character.is_alphanumeric() || matches!(character, '_' | '.')))
    {
        let word = raw.trim_matches('.');
        let valid = if word.contains('.') {
            word.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            })
        } else {
            word.len() >= 3
                && word.bytes().any(|byte| byte.is_ascii_uppercase())
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        };
        if valid && !found.contains(&word) {
            found.push(word);
        }
        if found.len() == MAX_NAMES {
            break;
        }
    }
    found
}

/// Whether a line that reads a setting names what counts without it: `get("KEY", x)`,
/// `env.KEY || x`, `env.KEY ?? x`, `get("KEY") or x`, `${KEY:-x}`. The value is not shown.
pub(super) fn has_default(line: &str, name: &str) -> bool {
    // `server.port` is written with its last part.
    let last = name.rsplit('.').next().unwrap_or(name);
    let Some(at) = line.find(last) else {
        return false;
    };
    let rest = &line[at + last.len()..];
    // `${server.port:80}`
    if rest.starts_with(':') && !rest.starts_with(":-") && line[..at].contains("${") {
        return true;
    }
    let quoted = rest.starts_with(['"', '\'', '`']);
    let rest = rest.trim_start_matches(['"', '\'', '`']).trim_start();
    if quoted && rest.starts_with(',') {
        return !rest[1..].trim_start().starts_with(')');
    }
    let rest = rest.trim_start_matches([')', ']']).trim_start();
    ["||", "??", "?:", "or ", ":-", ":="]
        .iter()
        .any(|sign| rest.starts_with(sign))
}

/// Setup is inferred from framework syntax. Only a unique writer in the test's own suite
/// is eligible; a nearby write in another suite or a teardown proves no connection.
fn setup_test<'a>(
    index: &'a Index,
    filter: &Filter,
    reader: u32,
    writers: &[&'a EnvRecord],
) -> Option<(&'a EnvRecord, show::TestLink<'a>, Option<&'a EdgeRecord>)> {
    if filter.exact || writers.is_empty() {
        return None;
    }
    let pair = |link: show::TestLink<'a>, outer: Option<&'a EdgeRecord>| {
        let Node::Symbol(test) = index.node(link.edge.node) else {
            return None;
        };
        let mut matching = writers
            .iter()
            .copied()
            .filter(|site| site.node == test.parent);
        let site = matching.next()?;
        (matching.next().is_none()).then_some((site, link, outer))
    };
    let direct = show::tests_of(index, filter, reader)
        .into_iter()
        .filter_map(|link| pair(link, None));
    let extended = index
        .derived
        .incoming(reader)
        .iter()
        .filter(|edge| edge.kind() == EdgeKind::Calls && filter.includes(index, edge.node))
        .take(RANKED_HITS)
        .flat_map(|edge| {
            show::tests_of(index, filter, edge.node)
                .into_iter()
                .filter_map(|link| pair(link, Some(edge)))
        });
    direct.chain(extended).min_by_key(|(site, link, outer)| {
        (
            !link.exact || outer.is_some_and(|edge| !edge.is_exact()),
            usize::from(link.caller.is_some()) + usize::from(outer.is_some()),
            index.path_of(site.node),
            site.line,
            link.edge.line,
        )
    })
}

fn bundles<'a>(
    index: &'a Index,
    filter: &Filter,
    writer: &mut Writer,
    query: &'a str,
    hits: &[Hit],
) -> Vec<Bundle<'a>> {
    let rank = |node| {
        hits.iter()
            .take(RANKED_HITS)
            .position(|hit| hit.node == node)
            .unwrap_or(usize::MAX)
    };
    let mut found = Vec::new();
    for name in names(query) {
        let sites = index.derived.sites();
        let start = sites.partition_point(|site| index.string(site.name) < name);
        let sites = &sites[start..];
        let envs = index.derived.envs();
        let start = envs.partition_point(|env| index.string(env.name) < name);
        let envs = envs[start..]
            .iter()
            .take_while(|env| index.string(env.name) == name);
        let definitions = envs
            .clone()
            .filter(|env| is_env_definition(env.source) && filter.includes(index, env.node));
        let more_definitions = definitions.clone().count().saturating_sub(1);
        let application =
            |env: &EnvRecord| !matches!(index.file_of(env.node).role(), Role::Test | Role::Fixture);
        let reader = envs
            .clone()
            .filter(|env| {
                is_env_read(env.source) && filter.includes(index, env.node) && application(env)
            })
            .min_by_key(|env| (rank(env.node), index.path_of(env.node), env.line));
        let setup_writers: Vec<_> = envs
            .clone()
            .filter(|env| env.source == ENV_SETUP_WRITE && filter.includes(index, env.node))
            .collect();
        let paired = reader.and_then(|env| setup_test(index, filter, env.node, &setup_writers));
        let writer_site = paired
            .as_ref()
            .map(|&(writer, _, _)| writer)
            .or_else(|| {
                envs.clone()
                    .filter(|env| {
                        is_env_write(env.source)
                            && application(env)
                            && filter.includes(index, env.node)
                    })
                    .min_by_key(|env| (rank(env.node), index.path_of(env.node), env.line))
            })
            .map(|env| Site {
                path: index.path_of(env.node),
                line: env.line,
                exact: true,
            });
        let mut config = sites
            .iter()
            .take_while(|site| index.string(site.name) == name)
            .filter(|site| {
                site.kind() == Some(SiteKind::Definition) && filter.includes(index, site.node)
            });
        let definition = if envs.clone().count() != 0 {
            definitions
                .min_by_key(|env| (rank(env.node), index.path_of(env.node), env.line))
                .map(|env| (env.node, env.line))
        } else {
            config
                .next()
                .filter(|_| config.next().is_none())
                .map(|site| (site.node, site.line))
        }
        .filter(|_| !filter.exact || reader.is_none())
        .map(|(node, line)| Site {
            path: index.path_of(node),
            line,
            exact: reader.is_none(),
        });
        let mut reads: Vec<(u32, u32)> = envs
            .clone()
            .filter(|env| {
                is_env_read(env.source) && filter.includes(index, env.node) && application(env)
            })
            .map(|env| (env.node, env.line))
            .collect();
        let mut certain = true;
        for (kind, proven) in [(SiteKind::Read, true), (SiteKind::NamedRead, false)] {
            if !reads.is_empty() || filter.exact && !proven {
                continue;
            }
            certain = proven;
            let named = sites
                .iter()
                .take_while(|site| index.string(site.name) == name);
            reads = named
                .filter(|site| {
                    site.kind() == Some(kind)
                        && filter.includes(index, site.node)
                        && index.file_of(site.node).role() != Role::Test
                })
                .map(|site| (site.node, site.line))
                .collect();
        }
        let first = reads
            .iter()
            .copied()
            .min_by_key(|&(node, line)| (rank(node), index.path_of(node), line));
        let reading: std::collections::BTreeSet<u32> = reads
            .iter()
            .map(|&(node, _)| index.file_index_of(node))
            .collect();
        let when =
            first.and_then(|(node, line)| show::condition_at(index, writer, node, &[line], name));
        let default = first.is_some_and(|(node, line)| {
            let source = writer.source(index.path_of(node));
            let text = source.and_then(|source| source.lines().nth(line as usize - 1));
            text.is_some_and(|text| has_default(text, name))
        });
        let read = first.map(|(node, line)| Site {
            path: index.path_of(node),
            line,
            exact: certain,
        });
        let document = (!filter.exact)
            .then(|| {
                let mentions = sites
                    .iter()
                    .take_while(|site| index.string(site.name) == name)
                    .filter(|site| {
                        site.kind() == Some(SiteKind::Document) && filter.includes(index, site.node)
                    })
                    .map(|site| (site.node, site.line));
                let headings = hits.iter().take(RANKED_HITS).filter_map(|hit| {
                    let Node::Symbol(symbol) = index.node(hit.node) else {
                        return None;
                    };
                    (symbol.kind() == SymKind::Heading
                        && contains_word(index.string(symbol.name), name))
                    .then_some((hit.node, symbol.line))
                });
                mentions
                    .chain(headings)
                    .min_by_key(|&(node, line)| (rank(node), index.path_of(node), line))
            })
            .flatten()
            .map(|(node, line)| Site {
                path: index.path_of(node),
                line,
                exact: false,
            })
            .or_else(|| {
                if filter.exact || reader.is_none() {
                    return None;
                }
                index
                    .derived
                    .symbols_iter()
                    .enumerate()
                    .filter(|(_, symbol)| {
                        symbol.kind() == crate::domain::facts::SymKind::Heading
                            && filter.symbol(index, symbol)
                            && contains_word(index.string(symbol.name), name)
                    })
                    .min_by_key(|(node, _)| index.path_of(*node as u32))
                    .map(|(node, symbol)| Site {
                        path: index.path_of(node as u32),
                        line: symbol.line,
                        exact: false,
                    })
            });
        if definition.is_none()
            && read.is_none()
            && writer_site.is_none()
            && !(document.is_some() && !name.contains('.'))
        {
            continue;
        }
        let reader = reader.map(|env| env.node);
        let test = reader.and_then(|reader| {
            let paired = paired.map(|(_, link, outer)| (link, outer, true));
            paired
                .or_else(|| {
                    show::tests_of(index, filter, reader)
                        .into_iter()
                        .min_by_key(|link| {
                            (
                                !link.exact,
                                link.caller.is_some(),
                                index.path_of(link.edge.node),
                                link.edge.line,
                            )
                        })
                        .map(|link| (link, None, false))
                })
                .map(
                    |(
                        show::TestLink {
                            edge: test,
                            caller,
                            exact,
                            ..
                        },
                        outer,
                        setup,
                    )| {
                        let intermediary = caller.or(outer);
                        let second = caller.and(outer);
                        let exact = exact && !setup;
                        Test {
                            path: index.path_of(test.node),
                            line: test.line,
                            exact,
                            reader_path: Some(index.path_of(reader)),
                            intermediary_path: intermediary.map(|edge| index.path_of(edge.node)),
                            intermediary_name: intermediary
                                .map(|edge| index.short_label(edge.node)),
                            call_line: intermediary.map(|edge| edge.line),
                            reader_call: second.map(|edge| (index.path_of(edge.node), edge.line)),
                            command: impact::run_lines(
                                index,
                                &BTreeMap::from([(test.node, exact)]),
                            )
                            .into_iter()
                            .next()
                            .map(|(command, _)| command),
                        }
                    },
                )
        });
        found.push(Bundle {
            name,
            definition,
            more_definitions,
            read,
            when,
            default,
            more_readers: reading.len().saturating_sub(1),
            writer: writer_site,
            test,
            document,
        });
    }
    // A word that only heads a section never takes the place of a setting of the code.
    found.sort_by_key(|it| it.definition.is_none() && it.read.is_none() && it.writer.is_none());
    found.truncate(MAX_BUNDLES);
    found
}

pub(super) fn write_bundles(
    index: &Index,
    filter: &Filter,
    writer: &mut Writer,
    query: &str,
    hits: &[Hit],
) {
    for bundle in bundles(index, filter, writer, query, hits) {
        writer.fact(&bundle);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_default_is_seen_but_no_other_argument() {
        for (line, expected) in [
            ("a = os.environ.get(\"KEY\", \"x\")", true),
            ("a = os.environ.get('KEY') or x", true),
            ("a = os.environ[\"KEY\"]", false),
            ("a = f(os.getenv(\"KEY\"), b)", false),
            ("const a = process.env.KEY || 1", true),
            ("const a = process.env['KEY'] ?? 1", true),
            ("f(process.env.KEY, 1)", false),
            ("if (process.env.KEY && b) {", false),
            ("A=${KEY:-x}", true),
            ("A=$KEY", false),
            ("@Value(\"${KEY:80}\") int a;", true),
            ("@Value(\"${KEY}\") int a;", false),
            ("a = ENV.fetch('KEY',)", false),
        ] {
            assert_eq!(super::has_default(line, "KEY"), expected, "{line}");
        }
        assert!(super::has_default(
            "open(config.server.port || 1)",
            "server.port"
        ));
    }

    #[test]
    fn names_are_bounded() {
        assert_eq!(
            super::names("APP_TOKEN APP_TOKEN OTHER_KEY"),
            ["APP_TOKEN", "OTHER_KEY"]
        );
        let many: Vec<String> = (0..40).map(|index| format!("KEY_{index}")).collect();
        assert_eq!(super::names(&many.join(" ")).len(), super::MAX_NAMES);
        assert!(super::names("app_token _ 123").is_empty());
    }
}
