//! Go types and receiver expressions in the compact form the facts store.
//!
//! A type *shape* is one mark per layer around a nominal type, outermost first: `[]` for a slice,
//! array or map value, `<-` for a channel, `()` for a function result. Pointers change no member
//! lookup and are dropped: `map[string][]*pkg.T` is `[][]pkg.T`. Type arguments stay as shapes
//! where one of them can have members: `Box[int, []*T]` is `Box[int,[]T]`, `Box[int]` is `Box`.
//! An anonymous struct is its own base and lists the fields that can have members:
//! `[]struct{ name string; cmd *Command }` is `[]struct{cmd Command;}`.
//!
//! A receiver *expression* is `head step*`: the head is a name or `shape()` (a conversion,
//! assertion, `make`, `new` or a layered literal), a step is `.name`, `()` or `[]`. Arguments,
//! indexes, slicing, pointers and parentheses are dropped: `(*x).load(a, b)[i].Name` is
//! `x.load()[].Name`.

pub const ELEMENT: &str = "[]";
pub const CHANNEL: &str = "<-";
pub const CALL: &str = "()";

/// Longest recorded expression; a longer one names no type.
#[cfg(feature = "lang-go")]
const LONGEST_EXPRESSION: usize = 240;

/// How a declared value gets its type.
#[derive(Debug, PartialEq, Eq)]
pub enum Value {
    /// The expression fixes the type itself: a literal, conversion, assertion, `make` or `new`.
    Shape(String),
    /// The type of a receiver expression.
    Expression(String),
}

/// Head of an anonymous struct with recorded fields.
pub const ANONYMOUS: &str = "struct{";

/// Predeclared types; their values have no fields and no methods but `error.Error`.
const PREDECLARED: [&str; 23] = [
    "any",
    "bool",
    "byte",
    "complex128",
    "complex64",
    "error",
    "float32",
    "float64",
    "func",
    "int",
    "int16",
    "int32",
    "int64",
    "int8",
    "interface",
    "rune",
    "string",
    "struct",
    "uint",
    "uint16",
    "uint32",
    "uint64",
    "uint8",
];

/// Splits the base (`T`, `pkg.T[A]` or an anonymous struct) off the text behind its layer marks.
pub fn split_base(text: &str) -> (&str, &str) {
    let end = if text.starts_with(ANONYMOUS) {
        let mut scanner = Scanner::new(text);
        scanner.at = ANONYMOUS.len() - 1;
        scanner.balanced().map_or(0, |_| scanner.at)
    } else {
        text.find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '.')))
            .unwrap_or(text.len())
    };
    let (_, rest) = split_arguments(&text[end..]);
    text.split_at(text.len() - rest.len())
}

/// Type arguments at the start of `text` (`[A,[]B].run`) and the rest; `[]` is no list.
pub fn split_arguments(text: &str) -> (Vec<&str>, &str) {
    let mut scanner = Scanner::new(text);
    if !text.starts_with('[') || text.starts_with(ELEMENT) {
        return (Vec::new(), text);
    }
    match scanner.balanced() {
        Some(list) => (split_top(list), scanner.rest()),
        None => (Vec::new(), text),
    }
}

/// `Make` and `[pkg.T]` of the called path `Make[pkg.T]`.
pub fn called_path(path: &str) -> (&str, &str) {
    if !path.ends_with(']') || path.ends_with(ELEMENT) {
        return (path, "");
    }
    let mut depth = 0usize;
    for (at, byte) in path.bytes().enumerate().rev() {
        match byte {
            b']' => depth += 1,
            b'[' if depth == 1 => return path.split_at(at),
            b'[' => depth -= 1,
            _ => {}
        }
    }
    (path, "")
}

/// Shape of field `name` in an anonymous struct base.
pub fn anonymous_field<'a>(base: &'a str, name: &str) -> Option<&'a str> {
    let fields = base.strip_prefix(ANONYMOUS)?.strip_suffix('}')?;
    let mut scanner = Scanner::new(fields);
    loop {
        let field = scanner.word()?;
        let start = scanner.at + 1;
        while scanner.peek()? != b';' {
            scanner.skip_group()?;
        }
        if field == name {
            return fields.get(start..scanner.at);
        }
        scanner.at += 1;
    }
}

/// Shape of a type; the base of another anonymous type is its keyword, which names no declaration.
pub fn shape(text: &str) -> String {
    Scanner::new(text).type_shape().unwrap_or_default()
}

/// Type of the value of `text`; `None` for an expression without member access (operators,
/// constants).
pub fn value(text: &str) -> Option<Value> {
    let mut scanner = Scanner::new(text);
    let operand = scanner.operand()?;
    scanner.skip_space();
    if !scanner.rest().is_empty() {
        return None;
    }
    Some(
        operand
            .shape
            .map_or(Value::Expression(operand.text), Value::Shape),
    )
}

/// [`value`] of a declaration signature, which ends before a literal body or a line break.
pub fn cut_value(text: &str) -> Option<Value> {
    value(text)
        .or_else(|| value(&format!("{text}{{}}")))
        .or_else(|| {
            let open = text.find('(')?;
            value(&format!("{}{CALL}", &text[..open]))
        })
}

/// Receiver of a selector: the compact expression, or the clipped source text of another form.
#[cfg(feature = "lang-go")]
pub fn receiver(text: &str) -> String {
    if text
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
    {
        return text.to_owned();
    }
    let mut scanner = Scanner::new(text);
    if let Some(operand) = scanner.operand()
        && operand.text.len() <= LONGEST_EXPRESSION
    {
        scanner.skip_space();
        if scanner.rest().is_empty() {
            return operand.text;
        }
    }
    super::facts::clip_space(text, super::facts::QUALIFIER_TEXT_BUDGET)
}

/// Binding type of one declared name, as (type name, declared).
#[cfg(feature = "lang-go")]
pub fn binding_type(text: &str) -> (String, bool) {
    match value(text) {
        Some(Value::Shape(shape)) if !shape.is_empty() => (shape, true),
        Some(Value::Expression(expression)) if expression.len() <= LONGEST_EXPRESSION => (
            format!("{}{expression}", super::facts::TYPEOF_PREFIX),
            false,
        ),
        _ => (super::facts::PATTERN_BINDING.to_owned(), false),
    }
}

/// First name of a recorded expression; `None` when it starts with a type.
#[cfg(feature = "lang-go")]
pub fn head(expression: &str) -> Option<&str> {
    let end = expression
        .find(['.', '(', '[', '<', '{'])
        .unwrap_or(expression.len());
    (end > 0).then(|| &expression[..end])
}

/// The outer result starts after the receiver, type parameters and complete parameter list.
fn results<'a>(signature: &'a str, name: &str) -> Option<Scanner<'a>> {
    let mut scanner = Scanner::new(signature);
    scanner.eat("func ");
    scanner.skip_space();
    if scanner.peek() == Some(b'(') {
        scanner.balanced()?;
        scanner.skip_space();
    }
    if !scanner.eat(name) {
        return None;
    }
    scanner.skip_space();
    if scanner.peek() == Some(b'[') {
        scanner.balanced()?;
        scanner.skip_space();
    }
    if scanner.peek() != Some(b'(') {
        return None;
    }
    scanner.balanced()?;
    scanner.skip_space();
    Some(scanner)
}

/// Only a final outer slot of type `error` can establish caller error handling.
/// Shape alone cannot distinguish `*error` from `error`.
pub fn returns_error(signature: &str, name: &str) -> bool {
    if !signature
        .trim_end_matches(')')
        .trim_end()
        .ends_with("error")
    {
        return false;
    }
    let Some(mut scanner) = results(signature, name) else {
        return false;
    };
    if scanner.peek() != Some(b'(') {
        return scanner.rest() == "error";
    }
    let Some(list) = scanner.balanced() else {
        return false;
    };
    if !scanner.rest().is_empty() {
        return false;
    }
    let Some(last) = split_top(list).last().copied() else {
        return false;
    };
    let mut slot = Scanner::new(last.trim());
    let Some(word) = slot.word() else {
        return false;
    };
    slot.skip_space();
    (word == "error" && slot.rest().is_empty()) || (word != "chan" && slot.rest() == "error")
}

/// Shape of result `slot` of a function, method or interface method signature. `Some("")` for a
/// signature without that result, `None` for text that is no such signature.
pub fn result(signature: &str, name: &str, slot: usize) -> Option<String> {
    let mut scanner = results(signature, name)?;
    if scanner.peek() != Some(b'(') {
        return Some(if slot == 0 {
            scanner.type_shape().unwrap_or_default()
        } else {
            String::new()
        });
    }
    let list = scanner.balanced()?;
    Some(
        parameter_shapes(list)
            .into_iter()
            .nth(slot)
            .unwrap_or_default(),
    )
}

/// Place of the type parameter `name` in the declaration with this signature (of the function,
/// of its receiver or of the type) and the shape of its constraint, empty for a receiver.
pub fn type_parameter(signature: &str, name: &str) -> Option<(usize, String)> {
    if !signature.contains('[') {
        return None;
    }
    let mut scanner = Scanner::new(signature);
    let place = |list: &str| {
        let items = split_top(list);
        let at = items
            .iter()
            .position(|item| Scanner::new(item).word().is_some_and(|word| word == name))?;
        // `[K, V Shape]`: a lone name takes the next constraint.
        let constraint = items[at..].iter().find_map(|item| {
            let mut scanner = Scanner::new(item);
            scanner.word()?;
            scanner.skip_space();
            let shape = scanner.type_shape()?;
            scanner.skip_space();
            // `A | B` is a set of types, whose members nothing can call.
            Some(if scanner.rest().is_empty() {
                shape
            } else {
                String::new()
            })
        });
        Some((at, constraint.unwrap_or_default()))
    };
    if scanner.eat("func ") {
        scanner.skip_space();
        if scanner.peek() == Some(b'(') {
            let receiver = scanner.balanced()?;
            if let Some(open) = receiver.find('[')
                && let Some(list) = Scanner::new(&receiver[open..]).balanced()
                && let Some((at, _)) = place(list)
            {
                return Some((at, String::new()));
            }
        }
    } else if !scanner.eat("type ") {
        return None;
    }
    // Only a bracket right after the name opens type parameters: `type Row [4]Cell` has none.
    scanner.word()?;
    if scanner.peek() != Some(b'[') {
        return None;
    }
    place(scanner.balanced()?)
}

/// Right side of a type declaration signature, with whether it is an alias (`type A = B`).
pub fn declared_type<'a>(signature: &'a str, name: &str) -> Option<(&'a str, bool)> {
    let mut scanner = Scanner::new(signature);
    scanner.eat("type ");
    scanner.skip_space();
    if !scanner.eat(name) {
        return None;
    }
    if scanner.peek() == Some(b'[') {
        scanner.balanced()?;
    }
    scanner.skip_space();
    let alias = scanner.eat("=");
    Some((scanner.rest().trim(), alias))
}

/// Declared type and value text of a package variable signature (`var x T`, `var x = value`).
pub fn variable<'a>(signature: &'a str, name: &str) -> Option<(Option<String>, &'a str)> {
    let mut scanner = Scanner::new(signature);
    if !scanner.eat("var ") {
        return None;
    }
    loop {
        let word = scanner.word()?;
        scanner.skip_space();
        if !scanner.eat(",") {
            if word != name {
                return None;
            }
            break;
        }
    }
    let declared = (scanner.peek() != Some(b'='))
        .then(|| scanner.type_shape())
        .flatten();
    scanner.skip_space();
    scanner.eat("=");
    Some((declared, scanner.rest().trim()))
}

/// Shapes of a parameter or result list. In `(a, b T, c U)` a lone name takes the next type; in
/// `(T, U)` every item is a type.
fn parameter_shapes(list: &str) -> Vec<String> {
    let items = split_top(list);
    let typed = |item: &str| {
        let mut scanner = Scanner::new(item);
        scanner.word()?;
        scanner.skip_space();
        let shape = scanner.type_shape()?;
        scanner.skip_space();
        scanner.rest().is_empty().then_some(shape)
    };
    let whole = |item: &str| {
        let mut scanner = Scanner::new(item);
        let shape = scanner.type_shape()?;
        scanner.skip_space();
        scanner.rest().is_empty().then_some(shape)
    };
    if items.iter().all(|item| whole(item).is_some()) {
        return items.iter().filter_map(|item| whole(item)).collect();
    }
    let mut shapes: Vec<String> = Vec::with_capacity(items.len());
    let mut next = String::new();
    for item in items.iter().rev() {
        if let Some(shape) = typed(item) {
            next = shape;
        }
        shapes.push(next.clone());
    }
    shapes.reverse();
    shapes
}

/// Items between the top-level commas of a list; a trailing comma ends the last item.
fn split_top(list: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut scanner = Scanner::new(list);
    let mut start = 0;
    while let Some(byte) = scanner.peek() {
        if byte == b',' {
            items.push(&list[start..scanner.at]);
            scanner.at += 1;
            start = scanner.at;
        } else if scanner.skip_group().is_none() {
            return Vec::new();
        }
    }
    items.push(&list[start..]);
    items.retain(|item| {
        let mut scanner = Scanner::new(item);
        scanner.skip_space();
        !scanner.rest().is_empty()
    });
    items
}

struct Operand {
    text: String,
    /// The type when the expression fixes it.
    shape: Option<String>,
}

struct Scanner<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, at: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn eat(&mut self, token: &str) -> bool {
        let found = self.rest().starts_with(token);
        if found {
            self.at += token.len();
        }
        found
    }

    /// Whitespace and comments.
    fn skip_space(&mut self) {
        loop {
            let rest = self.rest();
            let trimmed = rest.trim_start();
            self.at += rest.len() - trimmed.len();
            if !self.skip_comment() {
                return;
            }
        }
    }

    fn skip_comment(&mut self) -> bool {
        let rest = self.rest();
        let length = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            rest.find("*/").map_or(rest.len(), |end| end + 2)
        } else {
            return false;
        };
        self.at += length;
        true
    }

    fn word(&mut self) -> Option<&'a str> {
        self.skip_space();
        let rest = self.rest();
        let end = rest
            .find(|ch: char| !ch.is_alphanumeric() && ch != '_')
            .unwrap_or(rest.len());
        if end == 0 || rest.starts_with(|ch: char| ch.is_numeric()) {
            return None;
        }
        self.at += end;
        Some(&rest[..end])
    }

    /// Consumes one character, literal, comment or bracket group; `None` for an open one.
    fn skip_group(&mut self) -> Option<()> {
        match self.peek()? {
            b'(' | b'[' | b'{' => {
                self.balanced()?;
            }
            b')' | b']' | b'}' => return None,
            quote @ (b'"' | b'\'' | b'`') => {
                let bytes = self.text.as_bytes();
                self.at += 1;
                loop {
                    match *bytes.get(self.at)? {
                        b'\\' if quote != b'`' => self.at += 2,
                        byte => {
                            self.at += 1;
                            if byte == quote {
                                break;
                            }
                        }
                    }
                }
            }
            b'/' if self.skip_comment() => {}
            _ => self.at += self.rest().chars().next()?.len_utf8(),
        }
        Some(())
    }

    /// Content of the bracket group at the cursor, which moves behind it.
    fn balanced(&mut self) -> Option<&'a str> {
        let open = self.at;
        let mut closers: smallvec::SmallVec<[u8; 16]> = smallvec::SmallVec::new();
        loop {
            match self.peek()? {
                b'(' => closers.push(b')'),
                b'[' => closers.push(b']'),
                b'{' => closers.push(b'}'),
                byte @ (b')' | b']' | b'}') => {
                    if closers.pop()? != byte {
                        return None;
                    }
                    if closers.is_empty() {
                        let content = &self.text[open + 1..self.at];
                        self.at += 1;
                        return Some(content);
                    }
                }
                _ => {
                    if closers.is_empty() {
                        return None;
                    }
                    self.skip_group()?;
                    continue;
                }
            }
            self.at += 1;
        }
    }

    /// Shape of the type at the cursor, which moves behind it.
    fn type_shape(&mut self) -> Option<String> {
        let mut layers = String::new();
        loop {
            self.skip_space();
            match self.peek()? {
                b'*' => self.at += 1,
                b'(' => {
                    let inner = Scanner::new(self.balanced()?).type_shape()?;
                    return Some(layers + &inner);
                }
                b'[' => {
                    self.balanced()?;
                    layers.push_str(ELEMENT);
                }
                b'.' if self.eat("...") => layers.push_str(ELEMENT),
                b'<' if self.eat(CHANNEL) => {
                    if self.word()? != "chan" {
                        return None;
                    }
                    layers.push_str(CHANNEL);
                }
                _ => match self.word()? {
                    "chan" => {
                        self.skip_space();
                        self.eat(CHANNEL);
                        layers.push_str(CHANNEL);
                    }
                    "map" => {
                        self.skip_space();
                        self.balanced()?;
                        layers.push_str(ELEMENT);
                    }
                    keyword @ ("struct" | "interface") => {
                        self.skip_space();
                        let mut base = keyword.to_owned();
                        if self.peek() == Some(b'{') {
                            let body = self.balanced()?;
                            if keyword == "struct" {
                                base = anonymous_shape(body);
                            }
                        }
                        return Some(layers + &base);
                    }
                    "func" => return Some(layers + &self.function_shape()?),
                    base => return Some(layers + &self.nominal_shape(base)?),
                },
            }
        }
    }

    /// `func(...) R` behind its keyword: calling it gives `R`, ranging over an iterator function
    /// gives what it yields.
    fn function_shape(&mut self) -> Option<String> {
        self.skip_space();
        let parameters = self.balanced()?;
        self.skip_space();
        let result = match self.peek() {
            Some(b'(') => parameter_shapes(self.balanced()?).into_iter().next(),
            Some(b'*' | b'[' | b'<') => self.type_shape(),
            Some(byte) if byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80 => {
                self.type_shape()
            }
            _ => None,
        };
        if let Some(result) = result {
            return Some(format!("{CALL}{result}"));
        }
        Some(yielded_shape(parameters).unwrap_or_else(|| "func".to_owned()))
    }

    fn nominal_shape(&mut self, base: &str) -> Option<String> {
        let mut name = base.to_owned();
        if self.peek() == Some(b'.') && !self.rest().starts_with("...") {
            self.at += 1;
            name.push('.');
            name.push_str(self.word()?);
        }
        if self.peek() == Some(b'[') {
            let arguments = self.balanced()?;
            let last = || Scanner::new(split_top(arguments).last()?).type_shape();
            match name.as_str() {
                "iter.Seq" => return Some(format!("{CHANNEL}{}", last()?)),
                "iter.Seq2" => return Some(format!("{ELEMENT}{}", last()?)),
                _ => {}
            }
            let arguments = argument_shapes(arguments);
            // The value behind an atomic pointer is what `Load` gives.
            if name == "atomic.Pointer" && !arguments.is_empty() {
                let held = &arguments[1..arguments.len() - 1];
                return Some(format!("{ANONYMOUS}Load {CALL}{held};}}"));
            }
            name.push_str(&arguments);
        }
        Some(name)
    }

    /// The operand at the cursor with its selectors, calls and indexes.
    fn operand(&mut self) -> Option<Operand> {
        self.skip_space();
        match self.peek()? {
            b'&' | b'*' => {
                self.at += 1;
                return self.operand();
            }
            b'<' if self.eat(CHANNEL) => {
                let mut inner = self.operand()?;
                inner.text.push_str(ELEMENT);
                inner.shape = None;
                return Some(inner);
            }
            _ => {}
        }
        let operand = self.primary()?;
        self.postfix(operand)
    }

    fn primary(&mut self) -> Option<Operand> {
        let start = self.at;
        match self.peek()? {
            b'(' => {
                let mut inner = Scanner::new(self.balanced()?);
                let operand = inner.operand()?;
                inner.skip_space();
                return inner.rest().is_empty().then_some(operand);
            }
            b'[' => return self.typed_literal(),
            _ => {}
        }
        let word = self.word()?;
        match word {
            "map" | "chan" | "struct" | "interface" | "func" => {
                self.at = start;
                return self.typed_literal();
            }
            "make" | "new" | "append" => {
                let behind = self.at;
                self.skip_space();
                if self.peek() == Some(b'(') {
                    let arguments = split_top(self.balanced()?);
                    let mut first = Scanner::new(arguments.first()?);
                    if word == "append" {
                        let mut operand = first.operand()?;
                        operand.shape = operand.shape.filter(|shape| shape.starts_with(ELEMENT));
                        return Some(operand);
                    }
                    return Some(typed(first.type_shape()?));
                }
                self.at = behind;
            }
            _ => {}
        }
        Some(Operand {
            text: word.to_owned(),
            shape: None,
        })
    }

    /// A composite or function literal or a conversion that starts with its written type.
    fn typed_literal(&mut self) -> Option<Operand> {
        let shape = self.type_shape()?;
        self.skip_space();
        match self.peek() {
            Some(b'{' | b'(') => {
                self.balanced()?;
                Some(typed(shape))
            }
            _ => None,
        }
    }

    fn postfix(&mut self, mut operand: Operand) -> Option<Operand> {
        loop {
            let behind = self.at;
            self.skip_space();
            match self.peek() {
                Some(b'.') if !self.rest().starts_with("...") => {
                    self.at += 1;
                    self.skip_space();
                    if self.peek() == Some(b'(') {
                        let asserted = Scanner::new(self.balanced()?).type_shape()?;
                        if asserted == "type" {
                            return None;
                        }
                        operand = typed(asserted);
                        continue;
                    }
                    operand.text.push('.');
                    operand.text.push_str(self.word()?);
                    operand.shape = None;
                }
                Some(b'(') => {
                    self.balanced()?;
                    operand.text.push_str(CALL);
                    operand.shape = None;
                }
                Some(b'[') => {
                    let index = self.balanced()?;
                    let behind = self.at;
                    self.skip_space();
                    match self.peek() {
                        // `f[T](x)` and `Box[T]{}` instantiate.
                        Some(b'(' | b'{') if ends_with_name(&operand.text) => {
                            operand.text.push_str(&argument_shapes(index));
                        }
                        _ if slices(index) => operand.shape = None,
                        _ => {
                            operand.text.push_str(ELEMENT);
                            operand.shape = None;
                        }
                    }
                    self.at = behind;
                }
                Some(b'{') if is_type_path(&operand.text) => {
                    self.balanced()?;
                    operand.shape = Some(operand.text.clone());
                }
                _ => {
                    self.at = behind;
                    return Some(operand);
                }
            }
        }
    }
}

/// `[A,[]B]` for type arguments of which one can have members, else empty.
fn argument_shapes(list: &str) -> String {
    let mut telling = false;
    let mut shapes = String::from("[");
    for item in split_top(list) {
        let mut scanner = Scanner::new(item);
        let Some(shape) = scanner.type_shape() else {
            return String::new();
        };
        scanner.skip_space();
        if !scanner.rest().is_empty() {
            return String::new();
        }
        telling |= !is_predeclared(&shape);
        if shapes.len() > 1 {
            shapes.push(',');
        }
        shapes.push_str(&shape);
    }
    if !telling {
        return String::new();
    }
    shapes.push(']');
    shapes
}

/// Whether nothing below the layers of a shape can have members.
fn is_predeclared(shape: &str) -> bool {
    let base = shape.trim_start_matches(['[', ']', '<', '-', '(', ')']);
    base.is_empty() || PREDECLARED.contains(&base)
}

/// Shape of an anonymous struct with this body.
fn anonymous_shape(body: &str) -> String {
    let mut fields = String::new();
    let mut lines = Scanner::new(body);
    let mut start = 0;
    loop {
        let end = lines.at;
        let more = match lines.peek() {
            Some(b'\n' | b';') => {
                lines.at += 1;
                true
            }
            Some(_) if lines.skip_group().is_some() => continue,
            _ => false,
        };
        push_fields(&body[start..end], &mut fields);
        if !more {
            break;
        }
        start = lines.at;
    }
    if fields.is_empty() {
        "struct".to_owned()
    } else {
        format!("{ANONYMOUS}{fields}}}")
    }
}

/// Appends `name shape;` for the fields of one line of a struct body.
fn push_fields(line: &str, fields: &mut String) {
    let mut scanner = Scanner::new(line);
    let mut names: smallvec::SmallVec<[&str; 4]> = smallvec::SmallVec::new();
    let glued = loop {
        let Some(name) = scanner.word() else {
            break false;
        };
        names.push(name);
        let glued = matches!(scanner.peek(), Some(b'[' | b'.'));
        scanner.skip_space();
        if !scanner.eat(",") {
            break glued;
        }
    };
    let embedded = names.is_empty() || glued || matches!(scanner.peek(), None | Some(b'"' | b'`'));
    if embedded {
        scanner.at = 0;
    }
    let Some(shape) = scanner.type_shape() else {
        return;
    };
    if is_predeclared(&shape) {
        return;
    }
    let mut push = |name: &str| {
        for part in [name, " ", &shape, ";"] {
            fields.push_str(part);
        }
    };
    if embedded {
        let named = shape.split('[').next().unwrap_or(&shape);
        push(named.rsplit('.').next().unwrap_or(named));
    } else {
        names.iter().copied().for_each(push);
    }
}

/// Element shape of an iterator function: its only parameter is `yield func(...) bool`.
fn yielded_shape(parameters: &str) -> Option<String> {
    let items = split_top(parameters);
    let &[item] = items.as_slice() else {
        return None;
    };
    let mut scanner = Scanner::new(item);
    if scanner.word()? != "func" && scanner.word()? != "func" {
        return None;
    }
    scanner.skip_space();
    let yielded = parameter_shapes(scanner.balanced()?);
    if scanner.word()? != "bool" {
        return None;
    }
    match yielded.as_slice() {
        [value] => Some(format!("{CHANNEL}{value}")),
        [_, value] => Some(format!("{ELEMENT}{value}")),
        _ => None,
    }
}

/// A value of a written type: a nominal type stands for its value, a layered one is `shape()`.
fn typed(shape: String) -> Operand {
    let layered = shape.starts_with(['[', '<', '(']);
    Operand {
        text: if layered {
            format!("{shape}{CALL}")
        } else {
            shape.clone()
        },
        shape: Some(shape),
    }
}

fn ends_with_name(text: &str) -> bool {
    text.ends_with(|ch: char| ch.is_alphanumeric() || ch == '_')
}

/// `T`, `pkg.T` or `T[A]`.
fn is_type_path(text: &str) -> bool {
    let (text, _) = called_path(text);
    ends_with_name(text)
        && text.split('.').count() <= 2
        && text
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.'))
}

/// Whether the content of an index has a top-level `:`.
fn slices(index: &str) -> bool {
    let mut scanner = Scanner::new(index);
    while let Some(byte) = scanner.peek() {
        if byte == b':' {
            return true;
        }
        if scanner.skip_group().is_none() {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_keep_every_layer_and_drop_pointers_and_arguments() {
        for (text, expected) in [
            ("*Customer", "Customer"),
            ("[]*pkg.T", "[]pkg.T"),
            ("map[string][]*T", "[][]T"),
            ("map[[2]int]T", "[]T"),
            ("[...]T", "[]T"),
            ("...Group", "[]Group"),
            ("chan<- *T", "<-T"),
            ("<-chan []T", "<-[]T"),
            ("Box[map[K]V]", "Box[[]V]"),
            ("*Pair[int, []*pkg.T]", "Pair[int,[]pkg.T]"),
            ("Box[map[int]string]", "Box"),
            ("atomic.Pointer[Row]", "struct{Load ()Row;}"),
            ("atomic.Pointer[int]", "atomic.Pointer"),
            ("struct{ *pkg.Box[pkg.T] }", "struct{Box pkg.Box[pkg.T];}"),
            ("iter.Seq2[int, *Item]", "[]Item"),
            ("iter.Seq[Item]", "<-Item"),
            ("func(a int, b string) (*T, error)", "()T"),
            ("func() []T", "()[]T"),
            ("func(yield func(int, Item) bool)", "[]Item"),
            ("func(func(Item) bool)", "<-Item"),
            ("func(a int)", "func"),
            ("[]struct{ name string }", "[]struct"),
            (
                "map[string]struct{\n\ta, b *pkg.T // note; c D\n\tn int `json:\"n\"`\n\tCheck func() Box[int]; *Base\n\tpkg.Other `x`\n\trows [4]struct{ in Item }\n}",
                "[]struct{a pkg.T;b pkg.T;Check ()Box;Base Base;Other pkg.Other;rows []struct{in Item;};}",
            ),
            ("interface{ Run() }", "interface"),
            ("(T)", "T"),
        ] {
            assert_eq!(shape(text), expected, "{text}");
        }
    }

    #[test]
    fn anonymous_fields_keep_their_own_shape() {
        let base = shape("struct{ a []*T; in struct{ b, c U }; f func() (V, error) }");
        assert_eq!(anonymous_field(&base, "a"), Some("[]T"));
        assert_eq!(anonymous_field(&base, "f"), Some("()V"));
        assert_eq!(anonymous_field(&base, "b"), None);
        let inner = anonymous_field(&base, "in").unwrap_or_default();
        assert_eq!(anonymous_field(inner, "c"), Some("U"));
        assert_eq!(split_base("struct{a T;}()[].a"), ("struct{a T;}", "()[].a"));
        assert_eq!(split_base("pkg.T()"), ("pkg.T", "()"));
        assert_eq!(split_base("Box[[]T]()[]"), ("Box[[]T]", "()[]"));
        assert_eq!(
            split_arguments("[A,Box[B,C]].d"),
            (vec!["A", "Box[B,C]"], ".d")
        );
        assert_eq!(split_arguments("[].d"), (vec![], "[].d"));
        assert_eq!(called_path("a.Make[Box[b.T]]"), ("a.Make", "[Box[b.T]]"));
        assert_eq!(called_path("rows[]"), ("rows[]", ""));
    }

    #[test]
    fn values_reduce_to_their_type_or_receiver_expression() {
        let shaped = |text: &str| Some(Value::Shape(text.to_owned()));
        let expression = |text: &str| Some(Value::Expression(text.to_owned()));
        for (text, expected) in [
            ("&Disk{ID: 1}", shaped("Disk")),
            ("[]Info{{A: 1}, {}}", shaped("[]Info")),
            ("pkg.Box[int]{}", shaped("pkg.Box")),
            ("make(map[string]*T, 4)", shaped("[]T")),
            ("new(pkg.T)", shaped("pkg.T")),
            ("x.(*T)", shaped("T")),
            ("[]T(rows)", shaped("[]T")),
            ("func(a int) *T { return nil }", shaped("()T")),
            ("append(rows, row)", expression("rows")),
            ("query.Params[0]", expression("query.Params[]")),
            ("rows[1:n]", expression("rows")),
            ("(*x).load(a, \")\")[i].Name", expression("x.load()[].Name")),
            ("<-events", expression("events[]")),
            ("Map[int, T](xs)", expression("Map[int,T]()")),
            ("Map[int, string](xs)", expression("Map()")),
            ("handlers[1](xs)", expression("handlers()")),
            ("Box[T]{}.V", expression("Box[T].V")),
            ("New(). // it's\n\tDepth(1)", expression("New().Depth()")),
            ("T{}.Name", expression("T.Name")),
            ("[]T{a}[0]", expression("[]T()[]")),
            ("a + b", None),
            ("12", None),
            ("\"text\"", None),
            ("!ok", None),
            ("f(", None),
        ] {
            assert_eq!(value(text), expected, "{text}");
        }
    }

    #[test]
    fn results_read_named_grouped_and_layered_slots() {
        let signature =
            "func (s *Store) Load(ctx context.Context) (rows []*Row, a, b pkg.T, err error)";
        for (slot, expected) in [
            (0, "[]Row"),
            (1, "pkg.T"),
            (2, "pkg.T"),
            (3, "error"),
            (4, ""),
        ] {
            assert_eq!(result(signature, "Load", slot).as_deref(), Some(expected));
        }
        for (signature, name, slot, expected) in [
            ("func All() [][]Customer", "All", 0, Some("[][]Customer")),
            (
                "func Pair() (map[string]A, func() (B, error))",
                "Pair",
                1,
                Some("()B"),
            ),
            ("Next(limit int) *Cursor", "Next", 0, Some("Cursor")),
            ("func Run(a int)", "Run", 0, Some("")),
            ("func Map[T any](xs []T) []T", "Map", 0, Some("[]T")),
            ("func Other()", "Run", 0, None),
        ] {
            assert_eq!(
                result(signature, name, slot).as_deref(),
                expected,
                "{signature}"
            );
        }
    }

    #[test]
    fn type_parameters_are_no_declared_types() {
        for (signature, name, expected) in [
            ("func (b *Box[K, T]) Read() T", "T", Some((1, ""))),
            (
                "func Map[T any, U comparable](xs []T) U",
                "U",
                Some((1, "comparable")),
            ),
            ("func All[K, V Shape]()", "K", Some((0, "Shape"))),
            ("func Sum[N A | B]()", "N", Some((0, ""))),
            ("type Box[T any] struct", "T", Some((0, "any"))),
            ("func Read(xs [4]T) T", "T", None),
            ("type Row [N]Cell", "N", None),
            ("func Map[T any](x Item) Item", "Item", None),
        ] {
            let expected = expected.map(|(at, constraint)| (at, constraint.to_owned()));
            assert_eq!(type_parameter(signature, name), expected, "{signature}");
        }
    }

    #[test]
    fn declarations_and_variables_split_into_type_and_value() {
        assert_eq!(
            declared_type("type Group []Customer", "Group"),
            Some(("[]Customer", false))
        );
        assert_eq!(
            declared_type("type Set[T any] map[T]Item", "Set"),
            Some(("map[T]Item", false))
        );
        assert_eq!(
            declared_type("type Alias = pkg.T", "Alias"),
            Some(("pkg.T", true))
        );
        assert_eq!(
            variable("var a, b []*T", "b"),
            Some((Some("[]T".to_owned()), ""))
        );
        assert_eq!(variable("var x = load()", "x"), Some((None, "load()")));
        assert_eq!(
            variable("var x T = y", "x"),
            Some((Some("T".to_owned()), "y"))
        );
        assert_eq!(variable("var x = 1", "y"), None);
        let expression = |text: &str| Some(Value::Expression(text.to_owned()));
        assert_eq!(cut_value("&pkg.Command"), expression("pkg.Command"));
        assert_eq!(cut_value("New("), expression("New()"));
        assert_eq!(
            cut_value("map[string]T"),
            Some(Value::Shape("[]T".to_owned()))
        );
        assert_eq!(
            cut_value("func(a int) *T"),
            Some(Value::Shape("()T".to_owned()))
        );
    }

    #[test]
    fn truncated_and_mutated_text_ends() {
        let sources = [
            "(*x).load(a, \")\")[i].(*pkg.T).Name[K, V](func(a int) (b []T) { return `x` })",
            "func (s *Store[K]) Load[T any](ctx C) (rows map[string][]*Row, f func(yield func(int, T) bool))",
        ];
        for source in sources {
            for end in 0..=source.len() {
                for insert in ["", "(", "]", "\"", "/*", "é", "..."] {
                    let text = format!("{}{insert}{}", &source[..end], &source[end..]);
                    for text in [&text[..end + insert.len()], text.as_str()] {
                        let _ = (value(text), shape(text), result(text, "Load", 0));
                        assert!(shape(text).len() <= text.len() + 4);
                    }
                }
            }
        }
    }
}
