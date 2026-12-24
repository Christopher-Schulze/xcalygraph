//! Terraform and HCL facts (`docs/documentation.md`, Facts and Resolution): blocks as symbols named
//! by their Terraform address (`var.region`, `local.tags`, `module.network`, `output.id`,
//! `aws_s3_bucket.logs`, `data.aws_ami.base`, `provider.aws.west`), the addresses that expressions
//! name as value references, arguments and results of local modules, and local `module` sources as
//! imports.

use super::hcl_syntax::{self, Block, Body, Expression, Traversal};
use crate::domain::facts::{
    self, FLAG_TEST, Facts, Import, MODULE_ARGUMENT, MODULE_RESULT, NO_ARITY, Ref, RefKind,
    SymKind, Symbol,
};
use crate::domain::hash::FastSet as HashSet;

/// First names of traversals that no block of the module declares.
const BUILT_IN: [&str; 8] = [
    "each",
    "count",
    "self",
    "path",
    "terraform",
    "null",
    "true",
    "false",
];

/// Settings of a `module` block that are no arguments.
const MODULE_SETTINGS: [&str; 6] = [
    "source",
    "version",
    "count",
    "for_each",
    "providers",
    "depends_on",
];

pub fn extract(path: &str, text: &str, facts: &mut Facts) {
    let body = hcl_syntax::read(text);
    let mut reader = Reader {
        // Tests in `tests/` name modules from the directory above.
        root: if path.starts_with("tests/") || path.contains("/tests/") {
            "../"
        } else {
            "./"
        },
        facts,
        iterators: Vec::new(),
        module: Module::Own,
        seen: HashSet::default(),
    };
    if path.ends_with(".tfvars") {
        for attribute in &body.attributes {
            reader.add(
                None,
                &format!("var.{}", attribute.name),
                attribute.line,
                None,
            );
            reader.expression(None, &attribute.value);
        }
        return;
    }
    for block in &body.blocks {
        reader.block(block);
    }
    for attribute in &body.attributes {
        reader.expression(None, &attribute.value);
    }
}

/// The module that the addresses of a block mean.
#[derive(Clone)]
enum Module {
    Own,
    /// The qualifier of the module that a `run` block of a test names.
    Named(String),
    /// A module that is not part of the tree.
    Outside,
}

struct Reader<'f, 't> {
    facts: &'f mut Facts,
    root: &'static str,
    /// Names that `dynamic` blocks around bind.
    iterators: Vec<&'t str>,
    module: Module,
    seen: HashSet<(Option<u32>, String, Option<String>)>,
}

impl<'t> Reader<'_, 't> {
    fn block(&mut self, block: &Block<'t>) {
        let symbol = |reader: &mut Self, kind, name: &str| {
            Some(reader.symbol(kind, name, block.line, block.end_line, block.header))
        };
        let scope = match (block.kind, block.labels.as_slice()) {
            ("resource", [kind, name]) => symbol(self, SymKind::Struct, &format!("{kind}.{name}")),
            ("data" | "ephemeral" | "source", [kind, name]) => symbol(
                self,
                SymKind::Struct,
                &format!("{}.{kind}.{name}", block.kind),
            ),
            // Packer writes one local per block.
            ("local", [name]) => symbol(self, SymKind::Var, &format!("local.{name}")),
            // Variables of all runs of a test
            ("variables", []) => {
                for variable in &block.body.attributes {
                    self.add(None, &format!("var.{}", variable.name), variable.line, None);
                }
                None
            }
            ("variable", [name]) => symbol(self, SymKind::Var, &format!("var.{name}")),
            ("output", [name]) => symbol(self, SymKind::Const, &format!("output.{name}")),
            ("check" | "build", [name]) => {
                symbol(self, SymKind::Struct, &format!("{}.{name}", block.kind))
            }
            ("terraform", []) => symbol(self, SymKind::Struct, "terraform"),
            // Lock files name providers by their registry.
            ("provider", [name]) if !name.contains('/') => {
                let alias = text_of(&block.body, "alias");
                let name = alias.map_or_else(
                    || format!("provider.{name}"),
                    |alias| format!("provider.{name}.{alias}"),
                );
                symbol(self, SymKind::Struct, &name)
            }
            ("run", [name]) => {
                let run = self.symbol(
                    SymKind::Fn,
                    &format!("run.{name}"),
                    block.line,
                    block.end_line,
                    block.header,
                );
                self.facts.symbols[run as usize].flags = FLAG_TEST;
                self.run(block, run);
                return;
            }
            ("module", [name]) => {
                let module = symbol(self, SymKind::Mod, &format!("module.{name}"));
                self.module(block, name, module);
                return;
            }
            ("locals", []) => {
                for local in &block.body.attributes {
                    let header = format!("{} =", local.name);
                    let name = format!("local.{}", local.name);
                    let scope =
                        self.symbol(SymKind::Var, &name, local.line, local.end_line, &header);
                    self.expression(Some(scope), &local.value);
                }
                return;
            }
            _ => None,
        };
        // The type of a variable is built from words, not from addresses.
        let skipped: &[&str] = if block.kind == "variable" {
            &["type"]
        } else {
            &[]
        };
        self.settings(scope, block);
        self.body(scope, &block.body, skipped);
    }

    /// `run "net" { module { source = "./net" } variables { cidr = "10.0.0.0/8" } }`
    fn run(&mut self, block: &Block<'t>, run: u32) {
        let inside = |kind: &str| block.body.blocks.iter().find(|inside| inside.kind == kind);
        let source = inside("module").map(|module| text_of(&module.body, "source"));
        self.module = match source {
            None => Module::Own,
            Some(Some(source)) if source.starts_with("./") || source.starts_with("../") => {
                Module::Named(format!("{MODULE_ARGUMENT}{}{source}", self.root))
            }
            Some(_) => Module::Outside,
        };
        for variable in inside("variables")
            .into_iter()
            .flat_map(|variables| &variables.body.attributes)
        {
            self.named(Some(run), &format!("var.{}", variable.name), variable.line);
        }
        self.body(Some(run), &block.body, &[]);
        self.module = Module::Own;
    }

    /// An address in the module that the block means.
    fn named(&mut self, scope: Option<u32>, address: &str, line: u32) {
        match self.module.clone() {
            Module::Own => self.add(scope, address, line, None),
            Module::Named(module) => self.add(scope, address, line, Some(module)),
            Module::Outside => {}
        }
    }

    /// `provider = aws.west` and `providers = { aws = aws.west }` of a block, `sources` of a build.
    fn settings(&mut self, scope: Option<u32>, block: &Block<'t>) {
        for attribute in &block.body.attributes {
            match (block.kind, attribute.name) {
                (_, "provider" | "providers") => {
                    for named in &attribute.value.traversals {
                        let address = format!("provider.{}", named.parts.join("."));
                        self.add(scope, &address, named.line, None);
                    }
                }
                ("build", "sources") => {
                    for (text, line) in &attribute.value.texts {
                        let name = text.strip_prefix("source.").unwrap_or(text);
                        self.add(scope, &format!("source.{name}"), *line, None);
                    }
                }
                _ => {}
            }
        }
    }

    /// `module "net" { source = "./net", cidr = var.cidr }`: the argument sets `var.cidr` there.
    fn module(&mut self, block: &Block<'t>, name: &str, scope: Option<u32>) {
        let source = block
            .body
            .attributes
            .iter()
            .find(|attribute| attribute.name == "source");
        let path = source.and_then(|source| source.value.texts.first());
        let local = path.filter(|(path, _)| path.starts_with("./") || path.starts_with("../"));
        if let (Some((path, _)), Some(source)) = (local, source) {
            self.facts.imports.push(Import {
                spec: (*path).into(),
                alias: Some(name.into()),
                line: source.line,
                ..Import::default()
            });
            for argument in &block.body.attributes {
                if !MODULE_SETTINGS.contains(&argument.name) {
                    let address = format!("var.{}", argument.name);
                    self.add(
                        scope,
                        &address,
                        argument.line,
                        Some(format!("{MODULE_ARGUMENT}{path}")),
                    );
                }
            }
        }
        self.settings(scope, block);
        self.body(scope, &block.body, &["source", "version"]);
    }

    fn body(&mut self, scope: Option<u32>, body: &Body<'t>, skipped: &[&str]) {
        for attribute in &body.attributes {
            // `ignore_changes` lists names of the resource itself.
            let own = matches!(attribute.name, "ignore_changes" | "provider" | "providers");
            let addresses = attribute.name != "ignore_changes"
                && attribute
                    .value
                    .traversals
                    .iter()
                    .any(|named| matches!(named.parts[0], "var" | "local" | "module" | "data"));
            if !skipped.contains(&attribute.name) && (!own || addresses) {
                self.expression(scope, &attribute.value);
            }
        }
        for block in &body.blocks {
            let known = self.iterators.len();
            if let ("dynamic", [name]) = (block.kind, block.labels.as_slice()) {
                let iterator = block
                    .body
                    .attributes
                    .iter()
                    .find(|attribute| attribute.name == "iterator")
                    .and_then(|iterator| iterator.value.traversals.first())
                    .and_then(|iterator| iterator.parts.first().copied());
                // Its `for_each` stands outside of the names it binds.
                for attribute in &block.body.attributes {
                    if attribute.name != "iterator" {
                        self.expression(scope, &attribute.value);
                    }
                }
                self.iterators.push(iterator.unwrap_or(name));
                for content in &block.body.blocks {
                    self.body(scope, &content.body, &[]);
                }
            } else {
                self.body(scope, &block.body, &[]);
            }
            self.iterators.truncate(known);
        }
    }

    fn expression(&mut self, scope: Option<u32>, value: &Expression<'t>) {
        for traversal in &value.traversals {
            self.traversal(scope, traversal);
        }
        for (text, line) in &value.texts {
            // `file("${path.module}/user-data.sh")`
            let Some(path) = text.strip_prefix("${path.module}/") else {
                continue;
            };
            if !path.contains(['$', '%', '*']) && path.contains('.') {
                self.facts.refs.push(Ref {
                    kind: RefKind::Path,
                    name: format!("./{path}").as_str().into(),
                    qualifier: None,
                    scope,
                    line: *line,
                    arity: NO_ARITY,
                    byte: facts::NO_BYTE,
                });
            }
        }
    }

    fn traversal(&mut self, scope: Option<u32>, traversal: &Traversal<'t>) {
        let mut parts = traversal.parts.as_slice();
        if self.iterators.contains(&parts[0]) {
            return;
        }
        // `resource.aws_vpc.main` says the same as `aws_vpc.main`.
        if parts[0] == "resource" {
            parts = &parts[1..];
        }
        let address = match parts {
            [first, ..] if BUILT_IN.contains(first) => return,
            [group @ ("data" | "ephemeral" | "source"), kind, name, ..] => {
                format!("{group}.{kind}.{name}")
            }
            ["data" | "ephemeral" | "source", ..] => return,
            ["run", name, ..] => {
                return self.add(scope, &format!("run.{name}"), traversal.line, None);
            }
            [first, second, ..] => format!("{first}.{second}"),
            _ => return,
        };
        if let ["module", module, output, ..] = parts {
            self.add(
                scope,
                &format!("output.{output}"),
                traversal.line,
                Some(format!("{MODULE_RESULT}{module}")),
            );
        }
        self.named(scope, &address, traversal.line);
    }

    fn symbol(&mut self, kind: SymKind, name: &str, line: u32, end: u32, header: &str) -> u32 {
        self.facts.symbols.push(Symbol {
            kind: Some(kind),
            name: name.into(),
            line,
            end_line: end,
            signature: facts::clip_space(header, 160).into(),
            exported: true,
            ..Symbol::default()
        });
        (self.facts.symbols.len() - 1) as u32
    }

    fn add(&mut self, scope: Option<u32>, address: &str, line: u32, qualifier: Option<String>) {
        let own = qualifier.is_none()
            && scope.is_some_and(|scope| *self.facts.symbols[scope as usize].name == *address);
        if own
            || !self
                .seen
                .insert((scope, address.to_owned(), qualifier.clone()))
        {
            return;
        }
        self.facts.refs.push(Ref {
            kind: RefKind::Value,
            name: address.into(),
            qualifier: qualifier.map(|qualifier| qualifier.as_str().into()),
            scope,
            line,
            arity: NO_ARITY,
            byte: facts::NO_BYTE,
        });
    }
}

/// The plain text that an attribute states.
fn text_of<'t>(body: &Body<'t>, name: &str) -> Option<&'t str> {
    let attribute = body
        .attributes
        .iter()
        .find(|attribute| attribute.name == name)?;
    attribute.value.texts.first().map(|(text, _)| *text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_addresses_and_local_module_sources() {
        let mut facts = Facts::default();
        extract(
            "main.tf",
            "variable \"region\" {\n  default = \"eu-west-1\"\n}\n\nlocals {\n  name = \"app-${var.region}\"\n  tags = { Name = local.name }\n}\n\nmodule \"network\" {\n  source = \"./modules/network\"\n  cidr   = var.cidr\n}\n\nresource \"aws_s3_bucket\" \"logs\" {\n  bucket = local.name\n  tags   = local.tags\n  vpc    = module.network.vpc_id\n}\n\noutput \"bucket\" {\n  value = aws_s3_bucket.logs.arn\n}\n",
            &mut facts,
        );
        let symbols: Vec<String> = facts
            .symbols
            .iter()
            .map(|symbol| format!("{}-{} {}", symbol.line, symbol.end_line, symbol.name))
            .collect();
        assert_eq!(
            symbols,
            [
                "1-3 var.region",
                "6-6 local.name",
                "7-7 local.tags",
                "10-13 module.network",
                "15-19 aws_s3_bucket.logs",
                "21-23 output.bucket"
            ]
        );
        let refs: Vec<String> = facts
            .refs
            .iter()
            .map(|reference| {
                let scope = reference.scope.map_or("-".to_owned(), |scope| {
                    facts.symbols[scope as usize].name.to_string()
                });
                format!("{} {scope} -> {}", reference.line, reference.name)
            })
            .collect();
        assert_eq!(
            refs,
            [
                "6 local.name -> var.region",
                "7 local.tags -> local.name",
                "12 module.network -> var.cidr",
                "12 module.network -> var.cidr",
                "16 aws_s3_bucket.logs -> local.name",
                "17 aws_s3_bucket.logs -> local.tags",
                "18 aws_s3_bucket.logs -> output.vpc_id",
                "18 aws_s3_bucket.logs -> module.network",
                "22 output.bucket -> aws_s3_bucket.logs",
            ]
        );
        assert_eq!(
            facts
                .imports
                .iter()
                .map(|import| import.spec.as_str())
                .collect::<Vec<_>>(),
            ["./modules/network"]
        );
    }
}
