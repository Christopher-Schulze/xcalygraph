//! The syntax of HCL as far as references need it: blocks with labels, attributes, and the
//! traversals (`aws_vpc.main.id`) of every expression, also inside `"${..}"` and heredocs. Names
//! that a `for` expression binds, keys of objects and function names are left out.

/// Brackets and templates inside each other.
const DEPTH: usize = 200;

#[derive(Debug, Default)]
pub(super) struct Body<'t> {
    pub attributes: Vec<Attribute<'t>>,
    pub blocks: Vec<Block<'t>>,
}

#[derive(Debug)]
pub(super) struct Attribute<'t> {
    pub name: &'t str,
    pub line: u32,
    pub end_line: u32,
    pub value: Expression<'t>,
}

#[derive(Debug)]
pub(super) struct Block<'t> {
    pub kind: &'t str,
    pub labels: Vec<&'t str>,
    pub line: u32,
    pub end_line: u32,
    /// The text up to the opening bracket.
    pub header: &'t str,
    pub body: Body<'t>,
}

#[derive(Debug, Default)]
pub(super) struct Expression<'t> {
    pub traversals: Vec<Traversal<'t>>,
    /// Texts with `${path.module}` in front, and plain texts, each with its line.
    pub texts: Vec<(&'t str, u32)>,
}

/// `module.network[0].subnet_ids`: the names without indexes.
#[derive(Debug)]
pub(super) struct Traversal<'t> {
    pub parts: Vec<&'t str>,
    pub line: u32,
}

pub(super) fn read(text: &str) -> Body<'_> {
    let mut reader = Reader {
        text,
        at: if text.starts_with('\u{feff}') { 3 } else { 0 },
        line: 1,
        depth: 0,
        bound: Vec::new(),
        loops: Vec::new(),
    };
    let mut body = Body::default();
    // A bracket too many must not hide the rest of the file.
    while reader.at < text.len() {
        reader.body(&mut body);
        reader.take(b'}');
    }
    body
}

struct Reader<'t> {
    text: &'t str,
    at: usize,
    line: u32,
    depth: usize,
    /// Names of the `for` expressions around.
    bound: Vec<&'t str>,
    /// How many names stood there before each open `%{ for }`.
    loops: Vec<usize>,
}

fn is_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_part(byte: u8) -> bool {
    is_start(byte) || byte.is_ascii_digit() || byte == b'-'
}

impl<'t> Reader<'t> {
    fn byte(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn starts(&self, text: &str) -> bool {
        self.text.as_bytes()[self.at.min(self.text.len())..].starts_with(text.as_bytes())
    }

    fn take(&mut self, byte: u8) -> bool {
        let found = self.byte() == Some(byte);
        self.at += usize::from(found);
        found
    }

    fn pass(&mut self, end: usize) {
        let end = end.min(self.text.len());
        self.line += memchr::memchr_iter(b'\n', &self.text.as_bytes()[self.at..end]).count() as u32;
        self.at = end;
    }

    fn line_end(&self) -> usize {
        memchr::memchr(b'\n', &self.text.as_bytes()[self.at..])
            .map_or(self.text.len(), |end| self.at + end)
    }

    /// Blanks and comments, with line breaks if `lines`.
    fn skip(&mut self, lines: bool) {
        while let Some(byte) = self.byte() {
            if byte == b'\n' && !lines {
                return;
            }
            if byte.is_ascii_whitespace() {
                self.pass(self.at + 1);
            } else if byte == b'#' || self.starts("//") {
                self.at = self.line_end();
            } else if self.starts("/*") {
                let end = memchr::memmem::find(&self.text.as_bytes()[self.at + 2..], b"*/");
                self.pass(end.map_or(self.text.len(), |end| self.at + end + 4));
            } else {
                return;
            }
        }
    }

    fn word(&mut self) -> Option<&'t str> {
        if !self.byte().is_some_and(is_start) {
            return None;
        }
        let rest = &self.text.as_bytes()[self.at..];
        let length = rest
            .iter()
            .position(|byte| !is_part(*byte))
            .unwrap_or(rest.len());
        let word = &self.text[self.at..self.at + length];
        self.at += length;
        Some(word)
    }

    /// `"name"` as the label of a block or the key of an object.
    fn label(&mut self) -> Option<&'t str> {
        if self.byte() != Some(b'"') {
            return self.word();
        }
        let start = self.at + 1;
        let mut unused = Expression::default();
        self.quoted(&mut unused);
        self.text.get(start..self.at.saturating_sub(1).max(start))
    }

    fn body(&mut self, body: &mut Body<'t>) {
        self.depth += 1;
        loop {
            self.skip(true);
            let (start, line) = (self.at, self.line);
            match self.byte() {
                None | Some(b'}') => break,
                Some(_) => {}
            }
            let Some(kind) = self.label() else {
                // Nothing that starts an item: on with the next sign.
                self.sign();
                continue;
            };
            self.skip(false);
            if self.byte() == Some(b'=') && !self.starts("==") || self.byte() == Some(b':') {
                self.at += 1;
                let mut value = Expression::default();
                self.expression(&mut value, false);
                body.attributes.push(Attribute {
                    name: kind,
                    line,
                    end_line: self.line,
                    value,
                });
                continue;
            }
            let mut labels = Vec::new();
            while self.byte() != Some(b'{') {
                let Some(label) = self.label() else { break };
                labels.push(label);
                self.skip(false);
            }
            let header = &self.text[start..self.at];
            if self.take(b'{') {
                let mut inside = Body::default();
                if self.depth < DEPTH {
                    self.body(&mut inside);
                } else {
                    self.at = self.text.len();
                }
                let end_line = self.line;
                self.take(b'}');
                body.blocks.push(Block {
                    kind,
                    labels,
                    line,
                    end_line,
                    header,
                    body: inside,
                });
            }
        }
        self.depth -= 1;
    }

    /// Passes one sign of any length.
    fn sign(&mut self) {
        let length = self.text[self.at..]
            .chars()
            .next()
            .map_or(1, char::len_utf8);
        self.pass(self.at + length);
    }

    /// An expression up to the end of the line, or up to a closing bracket or comma if `inside`.
    fn expression(&mut self, found: &mut Expression<'t>, inside: bool) {
        if self.depth >= DEPTH {
            self.at = self.text.len();
            return;
        }
        self.depth += 1;
        loop {
            self.skip(inside);
            let Some(byte) = self.byte() else { break };
            match byte {
                b'\n' | b'}' | b')' | b']' | b',' => break,
                b'<' if self.starts("<<") => self.heredoc(found),
                _ => self.operand(found, byte),
            }
        }
        self.depth -= 1;
    }

    /// A text, a bracket, a name or a sign.
    fn operand(&mut self, found: &mut Expression<'t>, byte: u8) {
        match byte {
            b'"' => self.quoted(found),
            b'(' => {
                self.at += 1;
                self.list(found, b')');
            }
            b'[' | b'{' => {
                self.at += 1;
                self.collection(found, if byte == b'[' { b']' } else { b'}' });
            }
            _ if is_start(byte) => return self.traversal(found),
            _ if byte.is_ascii_digit() => {
                let rest = &self.text.as_bytes()[self.at..];
                self.at += rest
                    .iter()
                    .position(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'.'))
                    .unwrap_or(rest.len());
                return;
            }
            _ => return self.sign(),
        }
        // `yamldecode(file("a.yml")).module.name`: names inside the value, no addresses.
        self.members(found, &mut Vec::new());
    }

    /// `a, b)`
    fn list(&mut self, found: &mut Expression<'t>, close: u8) {
        loop {
            self.expression(found, true);
            if self.take(close) || self.byte().is_none() {
                return;
            }
            // A comma, or a bracket that closes nothing here.
            if self.byte() == Some(b',') {
                self.at += 1;
            } else {
                return;
            }
        }
    }

    /// `[a, b]`, `{ key = a }`, `[for name in a : name.id if name.on]`
    fn collection(&mut self, found: &mut Expression<'t>, close: u8) {
        self.skip(true);
        let start = (self.at, self.line);
        if self.word() == Some("for") && !self.byte().is_some_and(is_part) {
            let bound = self.bound.len();
            let mut names = self.names();
            // The source of the names does not see them.
            let mut source = Expression::default();
            self.until_colon(&mut source);
            found.traversals.append(&mut source.traversals);
            found.texts.append(&mut source.texts);
            self.bound.append(&mut names);
            self.list(found, close);
            self.bound.truncate(bound);
            return;
        }
        (self.at, self.line) = start;
        if close == b']' {
            self.list(found, close);
            return;
        }
        loop {
            self.skip(true);
            if self.take(close) || self.byte().is_none() {
                return;
            }
            let before = self.at;
            // A plain key names nothing, also `aws.west = aws.east`; `(var.name) = 1` and
            // `"id-${var.name}" = 1` do.
            let (at, line) = (self.at, self.line);
            let quoted = self.byte() == Some(b'"');
            let key = if quoted {
                self.quoted(found);
                true
            } else {
                let key = self.word().is_some();
                while key && self.take(b'.') {
                    self.word();
                }
                key
            };
            self.skip(false);
            if key && (self.byte() == Some(b'=') && !self.starts("==") || self.byte() == Some(b':'))
            {
                self.at += 1;
            } else if !quoted {
                (self.at, self.line) = (at, line);
            }
            self.skip(false);
            self.expression(found, false);
            self.take(b',');
            if self.at == before {
                self.sign();
            }
        }
    }

    /// The source of a `for` expression, up to its colon.
    fn until_colon(&mut self, found: &mut Expression<'t>) {
        if self.depth >= DEPTH {
            self.at = self.text.len();
            return;
        }
        self.depth += 1;
        loop {
            self.skip(true);
            match self.byte() {
                None | Some(b'}' | b']' | b')') => break,
                Some(b':') => {
                    self.at += 1;
                    break;
                }
                Some(byte) => self.operand(found, byte),
            }
        }
        self.depth -= 1;
    }

    fn traversal(&mut self, found: &mut Expression<'t>) {
        let line = self.line;
        let Some(first) = self.word() else {
            return self.sign();
        };
        // A function, or the condition of a `for` expression
        if self.byte() == Some(b'(') || self.starts("::") || first == "if" {
            return;
        }
        let mut parts = vec![first];
        self.members(found, &mut parts);
        if !self.bound.contains(&first) {
            found.traversals.push(Traversal { parts, line });
        }
    }

    /// `.name`, `.0`, `.*` and `[index]` behind a value.
    fn members(&mut self, found: &mut Expression<'t>, parts: &mut Vec<&'t str>) {
        loop {
            if self.byte() == Some(b'.') {
                self.at += 1;
                if self.byte() == Some(b'*') {
                    self.at += 1;
                } else if let Some(part) = self.word() {
                    parts.push(part);
                } else {
                    while self.byte().is_some_and(|byte| byte.is_ascii_digit()) {
                        self.at += 1;
                    }
                }
            } else if self.byte() == Some(b'[') {
                self.at += 1;
                if self.starts("*]") {
                    self.at += 2;
                } else {
                    self.list(found, b']');
                }
            } else {
                return;
            }
        }
    }

    /// The names between `for` and `in`.
    fn names(&mut self) -> Vec<&'t str> {
        let mut names = Vec::new();
        loop {
            self.skip(true);
            match self.word() {
                Some("in") | None => return names,
                Some(name) => names.push(name),
            }
            self.skip(true);
            self.take(b',');
        }
    }

    /// `"text ${name}"`
    fn quoted(&mut self, found: &mut Expression<'t>) {
        let line = self.line;
        self.at += 1;
        let start = self.at;
        let open = (self.bound.len(), self.loops.len());
        while let Some(byte) = self.byte() {
            match byte {
                b'"' => break,
                b'\\' => {
                    self.at += 1;
                    self.sign();
                }
                // A text ends with its line.
                b'\n' => break,
                _ => self.template(found),
            }
        }
        self.close_loops(open);
        let text = self.text.get(start..self.at).unwrap_or_default();
        if !text.is_empty() {
            found.texts.push((text, line));
        }
        self.take(b'"');
    }

    /// One sign of a text, or `${name}` and `%{ if name }`; `$${` is a text.
    fn template(&mut self, found: &mut Expression<'t>) {
        if self.starts("$${") || self.starts("%%{") {
            self.at += 3;
        } else if self.starts("${") || self.starts("%{") {
            let directive = self.starts("%{");
            self.at += 2;
            self.take(b'~');
            if directive {
                self.skip(true);
                let start = self.at;
                match self.word() {
                    // The names are bound from here to `%{ endfor }`, except in their source.
                    Some("for") => {
                        let mut names = self.names();
                        self.expression(found, true);
                        self.loops.push(self.bound.len());
                        self.bound.append(&mut names);
                    }
                    Some("endfor") => {
                        let bound = self.loops.pop().unwrap_or(self.bound.len());
                        self.bound.truncate(bound);
                    }
                    Some("if" | "else" | "endif") => {}
                    _ => self.at = start,
                }
            }
            loop {
                self.expression(found, true);
                match self.byte() {
                    Some(b'}') => {
                        self.at += 1;
                        return;
                    }
                    Some(_) => self.at += 1,
                    None => return,
                }
            }
        } else {
            self.sign();
        }
    }

    /// A `%{ for }` without an end stops with its text.
    fn close_loops(&mut self, (bound, loops): (usize, usize)) {
        if self.loops.len() > loops {
            self.bound.truncate(bound);
            self.loops.truncate(loops);
        }
    }

    /// `<<-EOT` up to the line that holds only the mark.
    fn heredoc(&mut self, found: &mut Expression<'t>) {
        self.at += 2;
        self.take(b'-');
        let Some(mark) = self.word() else { return };
        self.pass(self.line_end() + 1);
        let open = (self.bound.len(), self.loops.len());
        loop {
            let end = self.line_end();
            if self.text[self.at..end].trim() == mark {
                self.at = end;
                return self.close_loops(open);
            }
            if self.at >= self.text.len() {
                return self.close_loops(open);
            }
            while self.at < end {
                self.template(found);
            }
            if self.at == end {
                self.pass(end + 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(value: &str) -> Vec<String> {
        let source = format!("x = {value}\nlast = var.end\n");
        let body = read(&source);
        let ends = body.attributes.last().map(|last| last.name);
        assert_eq!(ends, Some("last"), "{value}");
        body.attributes[0]
            .value
            .traversals
            .iter()
            .map(|found| found.parts.join("."))
            .collect()
    }

    #[test]
    fn expressions_name_what_they_read() {
        for (value, expected) in [
            ("var.a + 10-var.b", &["var.a", "var.b"][..]),
            (
                "module.net[var.i].ids[*].id",
                &["var.i", "module.net.ids.id"],
            ),
            ("yamldecode(file(\"a.yml\")).module.name", &[]),
            ("(local.d).var.region", &["local.d"]),
            ("provider::aws::parse(var.a).id", &["var.a"]),
            (
                "{ aws.west = aws.east, \"${var.k}\" = 1, (var.p) = var.q }",
                &["aws.east", "var.k", "var.p", "var.q"],
            ),
            (
                "[for k, v in var.l : { a = v.id, b = var.c } if k != var.d]",
                &["var.l", "var.c", "var.d"],
            ),
            ("[for a in var.l : [for var in a.x : var.y]]", &["var.l"]),
            (
                "\"%{ for module in var.l }${module.name}%{ endfor }${module.a.b}\"",
                &["var.l", "module.a.b"],
            ),
            (
                "\"%{ if var.on ~}é\\é $${var.no} %%{ if var.no }%{ endif }\"",
                &["var.on"],
            ),
            (
                "<<-EOT\n  { ${var.a} %{ for x in var.l }${x.y}\n  %{ endfor } \"\n  EOT",
                &["var.a", "var.l"],
            ),
            (
                "var.a ? {\n  b = var.b // var.no\n} : /* var.no */ var.c",
                &["var.a", "var.b", "var.c"],
            ),
        ] {
            assert_eq!(names(value), expected, "{value}");
        }
    }

    /// Whatever is cut off, changed or nested, the reader comes to an end.
    #[test]
    fn broken_sources_end() {
        let source = "module \"é\" {\n  a = [for x in var.l : \"${x.y}\\é\"]\n  b = <<EOT\n%{ for z in w }${z}\nEOT\n  c = { \"${var.k}\" = (var.v)[0].id }\n}\n";
        for (at, _) in source.char_indices() {
            read(&source[..at]);
            read(&source[at..]);
            for sign in ["\"", "{", "}", "[", "(", "${", "\\", "<<A\n", "é"] {
                read(&format!("{}{sign}{}", &source[..at], &source[at..]));
            }
        }
        for nested in [
            "[for a in ",
            "x = [",
            "{\"${",
            "a {",
            "\"${",
            "x = <<A\n${<<B\n${",
        ] {
            read(&nested.repeat(20_000));
        }
    }
}
