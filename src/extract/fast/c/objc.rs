//! What Objective-C adds to the reader of C (`queries/objc.scm`): classes, categories and
//! protocols, methods and properties, messages, literals behind `@`, blocks, and the names that the
//! reads of constants need, as `tree_reads` finds them in the tree of the grammar.
//!
//! Where words alone do not decide: `[row add:(other) to:last]` has two arguments and no cast, a
//! list behind a class holds its protocols unless one of them is no bare name, and a list in front
//! of the superclass holds parameters of the class.

use super::{
    Bail, Base, Class, Conditions, Core, Declarator, Mode, Place, RawBinding, RawField, RawRef,
    Shape, Skim, Typed, Within, Wrap, is_macro_like,
};
use crate::domain::facts::{NO_ARITY, RefKind, SymKind};
use crate::extract::constant_reads::Role;
use crate::extract::fast::lexer::{Tok, Token};
use crate::extract::fast::{c_branches, c_tokens};
use smallvec::SmallVec;

/// The class of a word that C and C++ take for a name.
pub(super) fn added_class(word: &str) -> Class {
    match word {
        _ if word.starts_with('@') => Class::Object,
        _ if is_known_qualifier(word) || word == "NS_NOESCAPE" => Class::Qualifier,
        "CG_EXTERN"
        | "CG_INLINE"
        | "FOUNDATION_EXPORT"
        | "FOUNDATION_EXTERN"
        | "FOUNDATION_STATIC_INLINE"
        | "IBOutlet"
        | "IBInspectable"
        | "IB_DESIGNABLE"
        | "NS_INLINE"
        | "NS_VALID_UNTIL_END_OF_SCOPE"
        | "OBJC_EXPORT"
        | "OBJC_ROOT_CLASS"
        | "UIKIT_EXTERN" => Class::Storage,
        _ if is_annotation(word) => Class::Attribute,
        _ => Class::Name,
    }
}

/// Qualifiers that the grammar of Objective-C knows and that of C does not.
pub(super) fn is_known_qualifier(word: &str) -> bool {
    matches!(
        word,
        "_Complex"
            | "_Nonnull"
            | "_Nullable"
            | "_Nullable_result"
            | "_Null_unspecified"
            | "__autoreleasing"
            | "__block"
            | "__bridge"
            | "__bridge_retained"
            | "__bridge_transfer"
            | "__complex"
            | "__const"
            | "__kindof"
            | "__nonnull"
            | "__nullable"
            | "__strong"
            | "__unsafe_unretained"
            | "__unused"
            | "__weak"
    )
}

/// `NS_UNAVAILABLE`, `API_AVAILABLE(ios(10.0))`: what the grammar takes for an attribute.
fn is_annotation(word: &str) -> bool {
    matches!(
        word,
        "NS_AUTOMATED_REFCOUNT_UNAVAILABLE"
            | "NS_ROOT_CLASS"
            | "NS_UNAVAILABLE"
            | "NS_REQUIRES_NIL_TERMINATION"
            | "CF_RETURNS_RETAINED"
            | "CF_RETURNS_NOT_RETAINED"
            | "DEPRECATED_ATTRIBUTE"
            | "UI_APPEARANCE_SELECTOR"
            | "UNAVAILABLE_ATTRIBUTE"
    ) || takes_versions(word)
}

fn takes_versions(word: &str) -> bool {
    matches!(
        word,
        "CF_FORMAT_FUNCTION"
            | "NS_AVAILABLE"
            | "__IOS_AVAILABLE"
            | "NS_AVAILABLE_IOS"
            | "API_AVAILABLE"
            | "API_UNAVAILABLE"
            | "API_DEPRECATED"
            | "NS_ENUM_AVAILABLE_IOS"
            | "NS_DEPRECATED_IOS"
            | "NS_ENUM_DEPRECATED_IOS"
            | "NS_FORMAT_FUNCTION"
            | "DEPRECATED_MSG_ATTRIBUTE"
            | "__deprecated_msg"
            | "__deprecated_enum_msg"
            | "NS_SWIFT_NAME"
            | "NS_SWIFT_UNAVAILABLE"
            | "NS_EXTENSION_UNAVAILABLE_IOS"
            | "NS_CLASS_AVAILABLE_IOS"
            | "NS_CLASS_DEPRECATED_IOS"
            | "__OSX_AVAILABLE_STARTING"
    )
}

/// Words in front of a type in the parentheses of a method.
fn is_type_word(word: &str) -> bool {
    matches!(
        word,
        "in" | "out" | "inout" | "bycopy" | "byref" | "oneway" | "nullable"
    ) || is_unknown_type_word(word)
}

/// Those that the grammar takes for a type.
fn is_unknown_type_word(word: &str) -> bool {
    matches!(word, "nonnull" | "null_unspecified" | "null_resettable")
}

/// The type in the parentheses of a method, as far as the query asks for it.
#[derive(Clone, Copy)]
struct MethodType {
    typed: Typed,
    /// The grammar sees a second type in it.
    misread: bool,
}

/// Names.
impl<'a> Skim<'a> {
    /// Notes what a name does.
    pub(super) fn play(&mut self, index: usize, role: Role) {
        if self.objc {
            self.roles.push((self.tok(index), role));
        }
    }

    /// `#if LIMIT > 3 && !HAS(FEATURE)`: every name but those of calls is read.
    pub(super) fn condition_roles(&mut self, rest: &str, offset: usize) {
        let mut tokens = c_tokens::read(rest.as_bytes(), false, false)
            .tokens
            .into_iter()
            .peekable();
        while let Some(token) = tokens.next() {
            let word = rest
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default();
            let called = tokens
                .peek()
                .is_some_and(|next| rest.as_bytes()[next.start as usize] == b'(');
            if token.kind != Tok::Word || called || word == "defined" {
                continue;
            }
            let start = offset + token.start as usize;
            let read = Token {
                kind: Tok::Word,
                start: start as u32,
                end: (start + word.len()) as u32,
                line: self.line_at(start),
                bad: false,
            };
            self.written.roles.push((read, Role::Read));
        }
    }

    /// Any word, a keyword of C included, but none behind `@`.
    fn is_word(&self, index: usize) -> bool {
        self.tok(index).kind == Tok::Word && self.class(index) != Class::Object
    }

    fn word(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_word(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    /// `id`, `BOOL`: types that the grammar has a word for.
    pub(super) fn is_object_type(&self, index: usize) -> bool {
        self.objc
            && self.is_name(index)
            && matches!(self.txt(index), "id" | "BOOL" | "SEL" | "IMP" | "Class")
    }

    pub(super) fn at_object_typeof(&self) -> bool {
        self.objc
            && matches!(self.txt(self.pos), "typeof" | "__typeof__" | "__typeof")
            && self.sign(self.pos + 1, "(")
    }

    /// Whether the word behind a value goes on with the selector of a message.
    pub(super) fn is_selector(&self, index: usize) -> bool {
        let ends = self.sign(index + 1, ":")
            || self.within == Within::Receiver && self.sign(index + 1, "]");
        self.within != Within::Value && ends && self.is_word(index)
    }

    pub(super) fn at_selector(&self) -> bool {
        self.is_selector(self.pos)
    }

    /// Whether the bracket at `open` holds a receiver with a selector behind it.
    pub(super) fn holds_message(&self, open: usize) -> bool {
        let Ok(close) = self.matching(open) else {
            return false;
        };
        let mut at = open + 1;
        while at < close {
            let behind = match self.matching(at) {
                Ok(partner) if partner > at => partner + 1,
                _ => at + 1,
            };
            let last = at - 1;
            let value = match self.class(last) {
                Class::Sign => matches!(self.txt(last), ")" | "]" | "}" | ">"),
                Class::Name | Class::Number | Class::Text | Class::Character | Class::Literal => {
                    true
                }
                Class::Key => self.word_is(last, "this"),
                // `[self.class run]`
                Class::Tag => self.word_is(last, "class") && self.sign(last - 1, "."),
                _ => false,
            };
            if last > open
                && value
                && self.is_word(at)
                && (behind == close || self.sign(behind, ":"))
            {
                return true;
            }
            at = behind;
        }
        false
    }
}

/// Types.
impl<'a> Skim<'a> {
    /// `id`, `id<Saving, Loading>`
    pub(super) fn object_type(&mut self) -> Bail<Typed> {
        let start = self.name()?;
        let mut base = Base::Certain;
        if self.at("<")
            && let Some(first) = self.attempt(|skim| skim.protocols(None))
        {
            base = Base::Conforms(first);
        }
        Ok(Typed {
            start,
            end: self.pos,
            base,
            certain: true,
        })
    }

    /// `typeof(self)`
    pub(super) fn object_typeof(&mut self) -> Bail<Typed> {
        let start = self.pos;
        let close = self.matching(start + 1)?;
        self.pos += 2;
        self.enclosed(|skim| {
            // The grammar takes a name for a value here.
            let value = skim.attempt(|skim| {
                skim.assignment()?;
                (skim.pos == close).then_some(()).ok_or(())
            });
            if value.is_none() {
                skim.type_name()?;
            }
            (skim.pos == close).then_some(()).ok_or(())
        })?;
        self.pos = close + 1;
        Ok(Typed {
            start,
            end: self.pos,
            base: Base::Typeof(start + 2, close),
            certain: true,
        })
    }

    /// `<Row *, id<Saving>>`
    pub(super) fn object_arguments(&mut self) -> Bail<()> {
        self.expect("<")?;
        let angle = std::mem::replace(&mut self.angle, true);
        loop {
            self.type_name()?;
            if !self.eat(",") {
                break;
            }
        }
        self.angle = angle;
        self.expect(">")
    }

    /// `<Saving, Loading>` with the token of the first name. `kind`: what the class around it does
    /// with them.
    fn protocols(&mut self, kind: Option<RefKind>) -> Bail<usize> {
        self.expect("<")?;
        let first = self.pos;
        loop {
            let name = self.name()?;
            if let Some(kind) = kind {
                let arity = if kind == RefKind::Type { NO_ARITY } else { 0 };
                self.emit(kind, name, None, arity);
            }
            if !self.eat(",") {
                break;
            }
        }
        self.expect(">")?;
        Ok(first)
    }

    /// `(nonnull Row *)` of a method.
    fn method_type(&mut self) -> Bail<MethodType> {
        self.expect("(")?;
        self.enclosed(|skim| {
            skim.attributes()?;
            let mut misread = false;
            while skim.is_name(skim.pos)
                && is_type_word(skim.txt(skim.pos))
                && !skim.sign(skim.pos + 1, ")")
                && !skim.sign(skim.pos + 1, "*")
            {
                if is_unknown_type_word(skim.txt(skim.pos)) {
                    misread = true;
                    skim.misread(skim.pos, skim.pos + 1);
                }
                skim.pos += 1;
            }
            let plain = skim.attempt(Self::type_descriptor);
            let typed = match plain {
                Some((typed, _)) => typed,
                None => skim.annotated_type()?,
            };
            skim.expect(")")?;
            Ok(MethodType { typed, misread })
        })
    }

    /// `Row *MAYBE_NIL`: a macro behind the pointer names nothing.
    fn annotated_type(&mut self) -> Bail<Typed> {
        let typed = self.specifiers()?.typed.ok_or(())?;
        let declared = self.declarator(Mode::Parameter)?;
        let Core::Name(name) = declared.core else {
            return Err(());
        };
        self.beyond();
        is_macro_like(self.txt(name)).then_some(typed).ok_or(())
    }

    /// The name of a type that a value has, for the patterns of the query.
    fn stated_type(&self, typed: Typed) -> Option<String> {
        match typed.base {
            Base::Plain(name) | Base::Conforms(name) => Some(self.type_text(name, name + 1)),
            // Only Objective-C++ has these, and the query of C++ takes all of them.
            Base::Scoped(..) | Base::Global(_) => Some(self.type_text(typed.start, typed.end)),
            _ => None,
        }
    }
}

/// Classes.
impl<'a> Skim<'a> {
    /// Whether something with an `@` starts here, behind attributes and macros perhaps.
    pub(super) fn opens_object(&self) -> bool {
        let mut at = self.pos;
        loop {
            match self.class(at) {
                Class::Object => {
                    return at == self.pos
                        || matches!(self.txt(at), "@interface" | "@implementation" | "@protocol");
                }
                Class::Attribute | Class::Storage | Class::Qualifier => {
                    at = self.behind_brackets(at + 1);
                }
                Class::Name if is_macro_like(self.txt(at)) => at = self.behind_brackets(at + 1),
                _ => return false,
            }
        }
    }

    /// What macros leave at the level of the file: a method whose class a macro opens, as in
    /// `SpecBegin(Row)`, `REGISTER(row, (void));` and `ImplementationEnd` on a line of its own.
    pub(super) fn loose_item(&mut self, place: Place) -> Bail<bool> {
        let start = self.pos;
        if self.at("@") && self.is_name(start + 1) && self.sign(start + 2, "{") {
            // `@onExit { .. };`: a macro that ends in a block.
            self.beyond();
            self.pos += 2;
            self.block()?;
            self.eat(";");
            return Ok(true);
        }
        if place == Place::Block {
            return Ok(false);
        }
        if (self.at("-") || self.at("+")) && self.sign(start + 1, "(") {
            self.beyond();
            if self.attempt(|skim| skim.method(true)).is_none() {
                self.method(false)?;
            }
            return Ok(true);
        }
        if !self.is_name(start) || !self.on_new_line(start) {
            return Ok(false);
        }
        let next = start + 1;
        let behind = self.behind_brackets(next);
        let closes = |behind: usize| self.sign(behind, ";") || behind == self.sig.len();
        // `SpecBegin(Row)` in front of the first method
        let opens = self.on_new_line(behind)
            && (self.sign(behind, "-") || self.sign(behind, "+"))
            && self.sign(behind + 1, "(");
        let called = self.sign(next, "(") && (closes(behind) || opens);
        let ends = next == self.sig.len()
            || self.on_new_line(next)
                && self.is_name(next)
                && self.sign(next + 1, "(")
                && closes(self.behind_brackets(next + 1));
        if called || ends {
            self.stray_macro()?;
            self.eat(";");
        }
        Ok(called || ends)
    }

    /// A class, a statement or a value that a word with `@` opens.
    pub(super) fn object_item(&mut self, place: Place) -> Bail<()> {
        let mut start = self.pos;
        while self.class(self.pos) != Class::Object {
            if self.is_name(self.pos) {
                self.stray_macro()?;
                start = self.pos;
            } else if !self.attribute()? {
                self.pos += 1;
            }
        }
        match self.txt(self.pos) {
            "@interface" | "@implementation" => self.class_item(start),
            "@protocol" if self.is_name(self.pos + 1) => self.class_item(start),
            "@class" => {
                self.pos += 1;
                loop {
                    self.name()?;
                    if self.at("<") {
                        self.object_arguments()?;
                    }
                    if !self.eat(",") {
                        return self.expect(";");
                    }
                }
            }
            "@import" => {
                self.pos += 1;
                self.word()?;
                while self.eat(".") {
                    self.word()?;
                }
                self.expect(";")
            }
            "@compatibility_alias" => {
                self.pos += 1;
                self.name()?;
                self.name()?;
                self.expect(";")
            }
            "@autoreleasepool" => {
                self.pos += 1;
                self.block()
            }
            "@synchronized" => {
                self.pos += 1;
                self.expect("(")?;
                self.enclosed(Self::expression)?;
                self.expect(")")?;
                self.block()
            }
            "@throw" => {
                self.pos += 1;
                if !self.at(";") {
                    self.assignment()?;
                }
                self.expect(";")
            }
            "@try" => self.try_statement(),

            _ => self.expression_statement(place),
        }
    }

    fn try_statement(&mut self) -> Bail<()> {
        self.pos += 1;
        self.block()?;
        let mut handled = false;
        while self.eat_word("@catch") {
            if self.eat("(") {
                self.enclosed(|skim| {
                    if !skim.eat("...") {
                        skim.caught()?;
                    }
                    skim.expect(")")
                })?;
            }
            self.block()?;
            handled = true;
        }
        if self.eat_word("@finally") {
            self.block()?;
            handled = true;
        }
        handled.then_some(()).ok_or(())
    }

    /// `NSException *error`
    fn caught(&mut self) -> Bail<()> {
        self.specifiers()?.typed.ok_or(())?;
        let declared = self.declarator(Mode::Parameter)?;
        if let Core::Name(name) = declared.core
            && declared.wraps.is_empty()
        {
            // `id error`: the grammar takes the name for a type.
            self.misread(name, name + 1);
        }
        Ok(())
    }

    /// `@interface Row : Base <Saving> { .. } .. @end`, a category, an extension or a protocol.
    fn class_item(&mut self, start: usize) -> Bail<()> {
        if start != self.pos {
            // The query wants the name right behind the word.
            self.beyond();
        }
        let word = self.txt(self.pos);
        self.pos += 1;
        let name = self.name()?;
        let kind = if word == "@protocol" {
            if self.at(",") || self.at(";") {
                while self.eat(",") {
                    self.name()?;
                }
                return self.expect(";");
            }
            if self.at("<") {
                self.protocols(Some(RefKind::Inherit))?;
            }
            SymKind::Iface
        } else {
            self.class_head(word == "@interface")?;
            SymKind::Class
        };
        let (owner, local) = (self.owner, self.local);
        (self.owner, self.local) = (Some(name), false);
        let read = self.deeper(|skim| {
            if kind == SymKind::Class && skim.at("{") {
                skim.class_variables()?;
            }
            skim.class_body(word)
        });
        (self.owner, self.local) = (owner, local);
        read?;
        let doc = self.doc_for(start, false);
        let name = (self.txt(name).to_owned(), self.byte_of(name));
        self.define_at(start, name, kind, None, None, doc);
        Ok(())
    }

    /// What stands between the name of a class and its members. `states`: an interface tells what
    /// the class inherits, an implementation repeats it.
    fn class_head(&mut self, states: bool) -> Bail<()> {
        self.eat(";");
        if self.at("<") {
            let behind = self.behind_angles(self.pos).ok_or(())?;
            if self.sign(behind, ":") || self.sign(behind, "(") {
                self.class_parameters()?;
            }
        }
        if self.eat("(") {
            // `(Saving)`, `()`
            if self.is_word(self.pos) {
                self.pos += 1;
            }
            self.expect(")")?;
        } else if self.eat(":") {
            let base = self.name()?;
            if states {
                self.emit(RefKind::Inherit, base, None, 0);
            }
            if self.at("<") && self.holds_arguments()? {
                // The grammar takes these for protocols.
                let from = self.pos;
                self.object_arguments()?;
                self.misread(from, self.pos);
            }
        }
        if self.at("<") {
            self.protocols(Some(if states {
                RefKind::Implement
            } else {
                RefKind::Type
            }))?;
        }
        Ok(())
    }

    /// Whether the list behind the superclass holds its arguments: another list follows, or one of
    /// them is no bare name.
    fn holds_arguments(&self) -> Bail<bool> {
        let behind = self.behind_angles(self.pos).ok_or(())?;
        let bare = (self.pos + 1..behind - 1).all(|index| {
            self.is_name(index) && !self.is_object_type(index) || self.sign(index, ",")
        });
        Ok(self.sign(behind, "<") || !bare)
    }

    /// `<__covariant Key : id<NSCopying>, Value>`
    fn class_parameters(&mut self) -> Bail<()> {
        let from = self.pos;
        self.pos += 1;
        let angle = std::mem::replace(&mut self.angle, true);
        loop {
            if matches!(self.txt(self.pos), "__covariant" | "__contravariant") {
                self.pos += 1;
            }
            let name = self.name()?;
            self.type_of(name);
            if self.eat(":") {
                self.type_name()?;
            }
            if !self.eat(",") {
                break;
            }
        }
        self.angle = angle;
        self.expect(">")?;
        self.misread(from, self.pos);
        Ok(())
    }

    /// `{ @private Row *row; int count; }`
    fn class_variables(&mut self) -> Bail<()> {
        let close = self.matching(self.pos)?;
        self.pos += 1;
        let mut open = Conditions::new();
        loop {
            self.turns(&mut open);
            if self.pos >= close {
                break;
            }
            match self.txt(self.pos) {
                "@private" | "@protected" | "@public" | "@package" => self.pos += 1,
                ";" => {
                    self.beyond();
                    self.pos += 1;
                }
                _ => {
                    self.attributes()?;
                    self.class_variable(None)?;
                }
            }
        }
        if self.pos != close {
            return Err(());
        }
        self.pos += 1;
        self.eat(";");
        Ok(())
    }

    /// `__weak Row *row, *next;`, for a property with the token where it starts.
    fn class_variable(&mut self, property: Option<usize>) -> Bail<()> {
        let first = self.pos;
        let typed = self.specifiers()?.typed.ok_or(())?;
        for index in first..typed.start {
            if self.class(index) == Class::Storage {
                // `IBOutlet` is a type to the grammar here.
                self.misread(index, index + 1);
            }
        }
        let mut found = None;
        loop {
            let declared = self.declarator(Mode::Field)?;
            if self.eat(":") {
                if property.is_some() || !declared.wraps.is_empty() {
                    return Err(());
                }
                self.conditional()?;
                if let Core::Name(name) = declared.core {
                    // `BOOL done : 1;`: the grammar takes the name for a type.
                    self.misread(name, name + 1);
                }
            } else if declared.core == Core::Nothing {
                return Err(());
            }
            found = self.class_field(typed, &declared).or(found);
            if !self.eat(",") {
                break;
            }
        }
        loop {
            match self.class(self.pos) {
                Class::Attribute => {
                    self.attribute()?;
                }
                Class::Qualifier => self.pos += 1,
                Class::Name if is_macro_like(self.txt(self.pos)) => self.stray_macro()?,
                _ => break,
            }
        }
        self.expect(";")?;
        if let (Some(start), Some((name, type_name))) = (property, found) {
            self.fields.push(RawField {
                position: self.byte_of(start),
                name,
                type_name,
            });
        }
        Ok(())
    }

    /// Notes a variable of a class. The query knows those that are one object or a pointer to one.
    fn class_field(&mut self, typed: Typed, declared: &Declarator) -> Option<(String, String)> {
        let Core::Name(name) = declared.core else {
            return None;
        };
        if !declared.wraps.is_empty() {
            self.play(name, Role::Declared);
        }
        let known = match declared.wraps.as_slice() {
            [] => true,
            [Wrap::Pointer] => !matches!(typed.base, Base::Conforms(_)),
            _ => false,
        };
        let type_name = self.stated_type(typed).filter(|_| known)?;
        Some((self.txt(name).to_owned(), type_name))
    }

    /// The members up to `@end`.
    fn class_body(&mut self, word: &str) -> Bail<()> {
        let implements = word == "@implementation";
        let mut open = Conditions::new();
        loop {
            self.turns(&mut open);
            if !open.is_empty() && (self.at_word("@property") || self.at("-") || self.at("+")) {
                self.note_guarded(&open);
            }
            match self.class(self.pos) {
                Class::Object => match self.txt(self.pos) {
                    "@end" => {
                        self.pos += 1;
                        return Ok(());
                    }
                    "@optional" | "@required" if word == "@protocol" => self.pos += 1,
                    "@property" if !implements => self.property()?,
                    "@synthesize" if implements => self.synthesized(true)?,
                    "@dynamic" if implements => self.synthesized(false)?,
                    _ => return Err(()),
                },
                Class::Sign if self.at("-") || self.at("+") => self.method(implements)?,
                Class::Sign if self.at(";") => {
                    self.beyond();
                    self.pos += 1;
                }
                _ => self.other_member(implements)?,
            }
        }
    }

    /// The grammar has methods and properties behind `#if`, but not behind `#ifdef`.
    fn note_guarded(&mut self, open: &Conditions) {
        let guarded = open.iter().any(|around| {
            let line = self.toks[self.plan.conditions[around.condition].start];
            let text = self.text.get(line.start as usize..line.end as usize);
            c_branches::directive(text.unwrap_or_default())
                .0
                .ends_with("def")
        });
        if guarded {
            self.beyond();
        }
    }

    /// `@property (nonatomic, setter=setRow:) Row *row;`
    fn property(&mut self) -> Bail<()> {
        let start = self.pos;
        self.pos += 1;
        if self.eat("(") {
            while !self.at(")") {
                self.word()?;
                if self.eat("=") {
                    self.word()?;
                    self.eat(":");
                }
                if self.eat(",") == self.at(")") {
                    return Err(());
                }
            }
            self.pos += 1;
        }
        self.attributes()?;
        self.class_variable(Some(start))
    }

    /// `@synthesize row = _row, next;`, `@dynamic row;`
    fn synthesized(&mut self, stored: bool) -> Bail<()> {
        self.pos += 1;
        if !stored && self.eat("(") {
            // `@dynamic (class) row;`
            self.word()?;
            self.expect(")")?;
        }
        loop {
            self.word()?;
            if stored && self.eat("=") {
                self.word()?;
            }
            if !self.eat(",") {
                return self.expect(";");
            }
        }
    }

    /// Functions, variables, types and macros between methods.
    fn other_member(&mut self, implements: bool) -> Bail<()> {
        let start = self.pos;
        if self.is_name(start) {
            if !implements {
                // `- (void)run; Row row;`: the grammar goes on with the method.
                self.beyond();
            }
            let call = self.sign(start + 1, "(");
            let behind = if call {
                self.matching(start + 1)? + 1
            } else {
                start + 1
            };
            if call && self.sign(behind, "{") {
                return self.macro_method(start);
            }
            let member = self.class(behind) == Class::Object
                || self.sign(behind, "-")
                || self.sign(behind, "+");
            let alone = is_macro_like(self.txt(start)) && self.on_new_line(behind);
            // `PROPERTY(row);`, `EXPORT_MODULE()` in front of a method or on a line of its own.
            if call && self.sign(behind, ";") || member || call && alone {
                self.stray_macro()?;
                self.eat(";");
                return Ok(());
            }
        }
        match self.class(start) {
            Class::Statement | Class::Bad => return Err(()),
            Class::Sign if !self.cpp => return Err(()),
            Class::Key if self.at_word("typedef") => return self.typedef(),
            Class::Tag if !self.at_word("struct") => {
                // The grammar has no `enum kind { .. };` among members.
                let mut end = start + 1;
                while self.is_name(end) {
                    end += 1;
                }
                if self.sign(self.behind_brackets(end), ";") {
                    self.beyond();
                }
            }
            _ => {}
        }
        if self.cpp || self.stores_macro(start) {
            return self.item(Place::Listed);
        }
        self.declaration(Place::Listed)
    }

    /// `EXPORT_METHOD(add:(Row *)row to:(int)place) { .. }`: a method that a macro declares.
    fn macro_method(&mut self, start: usize) -> Bail<()> {
        self.stray_macro()?;
        let first = start + 2;
        let selects =
            self.is_word(first) && (self.sign(first + 1, ":") || self.sign(first + 1, ")"));
        let name = if selects { first } else { start };
        let current = self.current.take();
        let body = self.pos;
        let read = self.block();
        self.current = current;
        read?;
        let doc = self.doc_for(start, false);
        let name = (self.txt(name).to_owned(), self.byte_of(name));
        self.define_at(start, name, SymKind::Method, None, Some(body), doc);
        Ok(())
    }

    /// `- (Row *)add:(Row *)row to:(int)place;` or with a body.
    fn method(&mut self, implements: bool) -> Bail<()> {
        let start = self.pos;
        self.pos += 1;
        let result = if self.at("(") {
            Some(self.method_type()?)
        } else {
            None
        };
        let attributed = self.class(self.pos) == Class::Attribute;
        self.attributes()?;
        let first = self.pos;
        let mut selector = String::new();
        loop {
            let part = self.pos;
            let leads = part == first;
            if self.is_word(part) && (leads || self.sign(part + 1, ":")) {
                self.pos += 1;
                selector.push_str(self.txt(part));
            } else if leads || self.at(":") {
                // `- (void)add:(int)a :(int)b;`: the grammar loses a part without a word.
                self.beyond();
            }
            if !self.at(":") {
                if self.pos == first {
                    return Err(());
                }
                break;
            }
            selector.push(':');
            self.method_parameter()?;
        }
        if self.eat(",") && !self.eat("...") {
            // `, int count`: parameters like those of C, which the query does not know.
            self.beyond();
            loop {
                self.parameter()?;
                if !self.eat(",") || self.eat("...") {
                    break;
                }
            }
        }
        loop {
            match self.class(self.pos) {
                Class::Attribute => {
                    self.attribute()?;
                }
                Class::Qualifier => self.pos += 1,
                Class::Name if is_macro_like(self.txt(self.pos)) => self.stray_macro()?,
                _ => break,
            }
        }
        if implements {
            self.eat(";");
            let current = self.current.take();
            let read = self.block();
            self.current = current;
            read?;
            self.eat(";");
            if let Some(result) = result {
                self.method_result(start, result);
            }
        } else {
            self.expect(";")?;
            while self.eat(";") {}
        }
        if !self.is_word(first) {
            return Ok(());
        }
        if attributed {
            // The query wants the name right behind the type.
            self.beyond();
        }
        let doc = self.doc_for(start, false);
        let name = (self.txt(first).to_owned(), self.byte_of(first));
        self.define_at(start, name, SymKind::Method, None, None, doc);
        if let Some(def) = self.defs.last_mut().filter(|_| result.is_some()) {
            def.identity = Some(selector);
        }
        Ok(())
    }

    /// What `return` of the method gives.
    fn method_result(&mut self, start: usize, result: MethodType) {
        if result.misread {
            self.beyond();
        }
        match result.typed.base {
            Base::Plain(name) | Base::Scoped(_, _, name) | Base::Global(name) => {
                self.result(start, name);
            }
            _ => {}
        }
    }

    /// `:(Row *)row`
    fn method_parameter(&mut self) -> Bail<()> {
        let colon = self.pos;
        self.pos += 1;
        let typed = if self.at("(") {
            Some(self.method_type()?.typed)
        } else {
            None
        };
        loop {
            match self.class(self.pos) {
                Class::Attribute => {
                    self.attribute()?;
                }
                Class::Qualifier => self.pos += 1,
                Class::Name
                    if is_macro_like(self.txt(self.pos))
                        && self.is_name(self.pos + 1)
                        && !self.sign(self.pos + 2, ":") =>
                {
                    // `:(int)UNUSED place`
                    self.stray_macro()?;
                }
                _ => break,
            }
        }
        let name = self.word()?;
        self.play(name, Role::Declared);
        loop {
            match self.class(self.pos) {
                Class::Attribute => {
                    self.attribute()?;
                }
                Class::Qualifier => self.pos += 1,
                _ => break,
            }
        }
        if let Some(type_name) = typed.and_then(|typed| self.stated_type(typed)) {
            self.bindings.push(RawBinding {
                position: self.byte_of(colon),
                line: self.tok(colon).line,
                name: self.txt(name).to_owned(),
                type_name,
            });
        }
        Ok(())
    }

    /// `@defs(Row)` in a struct.
    pub(super) fn class_fields(&mut self) -> Bail<()> {
        if !self.eat_word("@defs") {
            return Err(());
        }
        self.expect("(")?;
        self.name()?;
        self.expect(")")
    }
}

/// Statements and values.
impl<'a> Skim<'a> {
    /// `int run(row) {`: the grammar takes the word for the name of a parameter.
    pub(super) fn note_bare_parameters(&mut self, declared: &Declarator) {
        let Core::Name(name) = declared.core else {
            return;
        };
        let close = self.behind_brackets(name + 1).saturating_sub(1);
        let bare = (name + 2..close).all(|index| self.is_name(index) || self.sign(index, ","));
        if self.objc && bare {
            self.misread(name + 1, close);
        }
    }

    /// `Row *row in rows` behind `for (`.
    pub(super) fn each_head(&mut self) -> Bail<bool> {
        let close = self.matching(self.pos - 1)?;
        let mut word = self.pos + 1;
        while word < close && !(self.is_name(word) && self.txt(word) == "in") {
            if self.sign(word, ";") {
                return Ok(false);
            }
            word = match self.matching(word) {
                Ok(partner) if partner > word => partner + 1,
                _ => word + 1,
            };
        }
        if word >= close {
            return Ok(false);
        }
        // No name goes on with it.
        self.class[word] = Class::Key;
        let start = self.pos - 2;
        if word == self.pos + 1 {
            if self.is_object_type(self.pos) {
                self.beyond();
            }
            let name = self.name()?;
            self.play(name, Role::Declared);
        } else {
            let typed = self.specifiers()?.typed.ok_or(())?;
            let declared = self.declarator(Mode::Plain)?;
            if declared.wraps.as_slice() == [Wrap::Pointer] {
                self.bind_declared(start, typed, &declared, true);
            }
        }
        if self.pos != word {
            return Err(());
        }
        self.pos += 1;
        self.assignment()?;
        Ok(true)
    }

    /// `[row add:other to:1, 2]`
    pub(super) fn message(&mut self) -> Bail<Shape> {
        let open = self.pos;
        let close = self.matching(open)?;
        self.pos += 1;
        let mut parts: SmallVec<[usize; 4]> = SmallVec::new();
        let mut count = 0usize;
        let mut doubtful = false;
        let end = self.enclosed(|skim| {
            skim.within = Within::Receiver;
            skim.receiver()?;
            let end = skim.pos;
            skim.within = Within::Argument;
            loop {
                let named = skim.is_word(skim.pos);
                if named {
                    parts.push(skim.pos);
                    skim.pos += 1;
                } else if parts.is_empty() {
                    // `[row :1]`
                    skim.beyond();
                }
                if !skim.eat(":") {
                    let alone = named && parts.len() == 1 && count == 0;
                    return (alone && skim.pos == close).then_some(end).ok_or(());
                }
                loop {
                    if skim.cpp && skim.at("{") {
                        // `[View newWithSize:{10, 10}]`
                        skim.beyond();
                        skim.list()?;
                    } else {
                        let at = skim.pos;
                        if skim.at("(")
                            && skim.is_name(at + 1)
                            && skim.sign(at + 2, ")")
                            && skim.is_name(at + 3)
                        {
                            // `b:(Key)c`: a value in brackets for the grammar.
                            skim.misread(at + 1, at + 4);
                        }
                        skim.assignment()?;
                    }
                    count += 1;
                    doubtful |= skim.pos < close && skim.ends_like_cast();
                    if !skim.eat(",") {
                        break;
                    }
                }
                if skim.pos == close {
                    return Ok(end);
                }
            }
        })?;
        self.pos = close + 1;
        let qualifier = self.qualifier(open + 1, end);
        let arity = u8::try_from(count).unwrap_or(NO_ARITY - 1);
        let mut selector = String::new();
        for &part in &parts {
            selector.push_str(self.txt(part));
            if count > 0 {
                selector.push(':');
            }
        }
        // `[row add:1, 2]` has more arguments than words.
        let selector = (count == 0 || parts.len() == count).then_some(selector);
        for part in parts {
            let token = self.tok(part);
            self.emitted.push(RawRef {
                kind: RefKind::Call,
                name: self.txt(part).to_owned(),
                qualifier: qualifier.clone(),
                byte: token.start as usize,
                line: token.line,
                arity,
                identity: selector.clone(),
            });
        }
        if doubtful {
            self.misread(open, close);
        }
        Ok(Shape::Fixed)
    }

    /// `add:(other) to:1`, `add:@(other) to:1`: the grammar casts `to`.
    fn ends_like_cast(&self) -> bool {
        let last = self.pos - 1;
        let before = last - 3;
        self.sign(last, ")")
            && self.is_name(last - 1)
            && self.sign(last - 2, "(")
            && self.class(before) == Class::Sign
            && !self.sign(before, "]")
    }

    /// The receiver of a message: a value or a type like `NSArray<Row *>`.
    fn receiver(&mut self) -> Bail<()> {
        if self.is_name(self.pos) && self.sign(self.pos + 1, "<") {
            let typed = self.attempt(|skim| {
                let name = skim.name()?;
                skim.type_of(name);
                skim.object_arguments()?;
                skim.at_selector().then_some(()).ok_or(())
            });
            if typed.is_some() {
                return Ok(());
            }
        }
        self.assignment().map(|_| ())
    }

    /// `@[a, b]`, `@{a: b}`, `@(a)`, `@1`, `@YES`
    pub(super) fn boxed(&mut self) -> Bail<Shape> {
        self.pos += 1;
        let index = self.pos;
        match self.class(index) {
            Class::Number | Class::Character | Class::Literal => self.pos += 1,
            Class::Text => {
                self.texts()?;
            }
            Class::Name => {
                // A macro writes the literal.
                self.pos += 1;
                self.play(index, Role::Read);
                if self.at("(") {
                    self.play(index, Role::Other);
                    let arity = self.arguments(true)?;
                    self.emit(RefKind::Call, index, None, arity);
                } else if self.operator().is_some() {
                    // `@LIMIT + 1`: the grammar boxes the sum.
                    self.misread(index, index + 1);
                }
            }
            Class::Sign => match self.txt(index) {
                "(" => {
                    self.pos += 1;
                    self.enclosed(Self::parenthesized)?;
                }
                "-" | "+" => {
                    self.pos += 1;
                    if self.class(self.pos) != Class::Number {
                        return Err(());
                    }
                    self.pos += 1;
                }
                "[" => {
                    self.collection(false)?;
                    return Ok(Shape::Fixed);
                }
                "{" => {
                    self.collection(true)?;
                    return Ok(Shape::Fixed);
                }
                _ => return Err(()),
            },
            _ => return Err(()),
        }
        if (self.at(".") || self.at("->")) && self.sign(self.pos + 2, "(") {
            // `@(a).run(b)`: the grammar boxes the whole call, so its receiver has no `@`.
            self.beyond();
        }
        Ok(Shape::Fixed)
    }

    /// The elements of an array, or the pairs of a dictionary.
    fn collection(&mut self, pairs: bool) -> Bail<()> {
        let close = self.matching(self.pos)?;
        self.pos += 1;
        let first = self.pos;
        if !pairs && self.sign(first, "(") && self.sign(first + 2, ")") && first + 4 == close {
            // `@[(Row)other]`: to the grammar the brackets hold a message.
            self.misread(first, close);
        }
        self.enclosed(|skim| {
            while skim.pos < close {
                skim.assignment()?;
                if pairs {
                    skim.expect(":")?;
                    skim.assignment()?;
                }
                if !skim.eat(",") && skim.pos != close {
                    return Err(());
                }
            }
            (skim.pos == close).then_some(()).ok_or(())
        })?;
        self.pos = close + 1;
        Ok(())
    }

    /// `^{ .. }`, `^(int a) { .. }`, `^Row *(int a) { .. }`
    pub(super) fn block_value(&mut self) -> Bail<Shape> {
        self.pos += 1;
        self.attributes()?;
        let behind = self.behind_brackets(self.pos);
        if self.at("(") && (self.sign(behind, "{") || self.class(behind) == Class::Attribute) {
            self.parameters()?;
        } else if !self.at("{") {
            if self.is_name(self.pos) && self.sign(self.pos + 1, "(") {
                // `^Order(int a) { .. }`: the grammar takes the type for a declared name.
                self.misread(self.pos, self.pos + 1);
            }
            // `^Row *(Key key) { .. }`
            let result = self.attempt(|skim| {
                skim.specifiers()?.typed.ok_or(())?;
                while skim.eat("*") {}
                let body = skim.behind_brackets(skim.pos);
                (skim.at("(") && skim.sign(body, "{"))
                    .then_some(())
                    .ok_or(())?;
                skim.parameters()
            });
            if result.is_none() {
                self.type_name()?;
            }
        }
        self.attributes()?;
        let current = self.current.take();
        let body = self.enclosed(Self::block);
        self.current = current;
        body?;
        Ok(Shape::Fixed)
    }

    /// `@selector(add:to:)`, `@encode(Row)`, `@protocol(Row)`, `@available(iOS 10, *)`
    pub(super) fn object_value(&mut self) -> Bail<Shape> {
        let start = self.pos;
        let open = start + 1;
        self.pos = open;
        match self.txt(start) {
            "@selector" => self.selector(start)?,
            "@encode" => {
                self.expect("(")?;
                self.enclosed(Self::type_name)?;
                self.expect(")")?;
            }
            "@protocol" => {
                self.expect("(")?;
                let name = self.name()?;
                self.type_of(name);
                self.expect(")")?;
                // The grammar calls a function of the name `protocol`.
                self.misread(name, name + 1);
                self.misreads.push(self.byte_of(start) + 1);
            }
            "@available" => self.versions()?,
            _ => return Err(()),
        }
        Ok(Shape::Fixed)
    }

    fn selector(&mut self, start: usize) -> Bail<()> {
        self.expect("(")?;
        let first = self.pos;
        let mut selector = String::new();
        while !self.at(")") {
            let named = self.is_word(self.pos);
            if named {
                selector.push_str(self.txt(self.pos));
                self.pos += 1;
            }
            // `::` is one sign in C++.
            let colons = if self.at(":") || self.at("::") {
                self.txt(self.pos)
            } else {
                ""
            };
            let alone = named && self.pos == first + 1 && self.at(")");
            if colons.is_empty() && !alone {
                return Err(());
            }
            selector.push_str(colons);
            self.pos += usize::from(!colons.is_empty());
        }
        self.pos += 1;
        let written = self.slice(start, self.pos);
        let text = written
            .strip_prefix("@selector(")
            .and_then(|text| text.strip_suffix(')'))
            .map(str::trim);
        let base = selector.split(':').next().unwrap_or_default();
        if text != Some(selector.as_str()) || base.is_empty() {
            // The engine keeps the text as it is written.
            self.misread(start, start + 1);
        }
        if base.is_empty() {
            return (!selector.is_empty()).then_some(()).ok_or(());
        }
        let token = self.tok(start);
        self.emitted.push(RawRef {
            kind: RefKind::Value,
            name: base.to_owned(),
            qualifier: None,
            byte: token.start as usize,
            line: token.line,
            arity: NO_ARITY,
            identity: Some(selector),
        });
        Ok(())
    }

    /// `(iOS 10.3.1, macOS 10_12, *)`
    fn versions(&mut self) -> Bail<()> {
        self.expect("(")?;
        loop {
            if !self.eat("*") {
                self.name()?;
                if self.class(self.pos) == Class::Number {
                    self.version()?;
                }
            }
            if !self.eat(",") {
                return self.expect(")");
            }
        }
    }

    /// `10.3.1`
    fn version(&mut self) -> Bail<()> {
        let mut parts = self.txt(self.pos).split(['.', '_']);
        let known =
            parts.all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
        known.then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(())
    }

    /// Whether a word stands here that takes a type or versions like a call.
    pub(super) fn reads_type(&self) -> bool {
        matches!(self.txt(self.pos), "va_arg" | "__builtin_available")
            && self.sign(self.pos + 1, "(")
    }

    /// `va_arg(rest, Row *)`, `__builtin_available(iOS 11, *)`
    pub(super) fn type_reader(&mut self) -> Bail<Shape> {
        self.pos += 1;
        if self.txt(self.pos - 1) == "va_arg" {
            self.expect("(")?;
            self.enclosed(|skim| {
                skim.assignment()?;
                skim.expect(",")?;
                skim.type_name()
            })?;
            self.expect(")")?;
        } else {
            self.versions()?;
        }
        Ok(Shape::Place)
    }

    /// Behind `NS_UNAVAILABLE` or `API_AVAILABLE(ios(10.0), macos(10_12))`.
    pub(super) fn annotation(&mut self) -> Bail<()> {
        let word = self.txt(self.pos);
        self.pos += 1;
        if !takes_versions(word) {
            return Ok(());
        }
        let close = self.matching(self.pos)?;
        self.expect("(")?;
        let known = self.attempt(|skim| {
            loop {
                match skim.class(skim.pos) {
                    Class::Text => {
                        skim.texts()?;
                    }
                    Class::Number => skim.version()?,
                    _ => skim.annotated_name()?,
                }
                if !skim.eat(",") {
                    break;
                }
            }
            (skim.pos == close).then_some(()).ok_or(())
        });
        if known.is_none() {
            self.scrap(close)?;
        }
        self.pos = close + 1;
        Ok(())
    }

    /// `ios(10.0, 11.0)`, `add(_:to:)`, `Row`
    fn annotated_name(&mut self) -> Bail<()> {
        let platform = matches!(
            self.txt(self.pos),
            "ios" | "tvos" | "macos" | "macosx" | "watchos"
        );
        self.name()?;
        while self.eat(":") {
            if self.is_name(self.pos) {
                self.pos += 1;
            }
        }
        if !self.eat("(") {
            return Ok(());
        }
        while !self.at(")") {
            if platform {
                if self.is_name(self.pos) {
                    self.pos += 1;
                } else {
                    self.version()?;
                }
                if self.eat(",") == self.at(")") {
                    return Err(());
                }
            } else {
                self.name()?;
                self.expect(":")?;
            }
        }
        self.pos += 1;
        Ok(())
    }
}

/// Adds the reads of constants and the further names of declarations, as `tree_reads` does.
#[cfg(feature = "lang-objc")]
pub(super) fn read_constants(
    text: &str,
    mut roles: Vec<(Token, Role)>,
    parsed: &mut crate::extract::engine::Parsed,
) {
    crate::extract::declared_parts::add_from_declarations(
        crate::domain::filetype::FileType::ObjC,
        text,
        &parsed.spans,
        &mut parsed.facts,
    );
    roles.sort_by_key(|(token, _)| token.start);
    let mut reader = crate::extract::constant_reads::Reader::new(&parsed.spans, &parsed.facts);
    let mut roles = roles.into_iter().peekable();
    while let Some((token, role)) = roles.next() {
        if roles
            .peek()
            .is_some_and(|(next, _)| next.start == token.start)
        {
            continue;
        }
        let word = &text[token.start as usize..token.end as usize];
        if reader.matters(word) {
            reader.note(role, token.start, word, token.line);
        }
    }
    let found = reader.finish(false);
    found.apply(&mut parsed.facts);
}

#[cfg(all(test, feature = "lang-objc"))]
mod differential_oracle {
    use crate::domain::facts::SourceIdentityKind;
    use crate::domain::filetype::{Ambiguous, FileType, resolve_ambiguous};
    use crate::extract::engine::{self, Parsed};
    use crate::extract::fast::support::{first_difference, mutations_agree, probe};
    use std::path::Path;

    /// The bytes both paths read.
    fn readable(source: &[u8]) -> Vec<u8> {
        let masked = crate::extract::lang::c::mask_platform_macros(source)
            .unwrap_or_else(|| source.to_vec());
        crate::extract::c_specifiers::rewrite(&masked, true).map_or(masked, |(bytes, _)| bytes)
    }

    /// The engine side of the oracle, mirroring the dispatch: grammar pack plus the reads of
    /// constants and the SQL post-parse, before the shared tails both paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Result<Parsed, String> {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::ObjC, path, Some(source))
                .ok_or("no Objective-C pack")?;
        let reads = crate::extract::tree_reads::hook(FileType::ObjC).ok_or("no reads")?;
        let post_parse = [reads, crate::extract::sql::post_parse as engine::PostParse];
        Ok(engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &post_parse,
        ))
    }

    fn reader_parsed(path: &str, source: &[u8]) -> Result<Option<Parsed>, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::ObjC, path, Some(source))
                .ok_or("no Objective-C pack")?;
        Ok(super::super::extract_objc(
            path,
            source,
            false,
            true,
            &pack.hooks,
        ))
    }

    /// Ok(true) when the reader produced identical facts, Ok(false) when it gave the file up.
    /// Headers of C and C++ are left to the oracle of those languages.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let ours = match path.rsplit('.').next() {
            Some("h") => {
                resolve_ambiguous(Ambiguous::Header, source, false) == Some(FileType::ObjC)
            }
            _ => true,
        };
        if !ours {
            return Ok(true);
        }
        let source = readable(source);
        let Some(fast) = reader_parsed(path, &source)? else {
            return Ok(false);
        };
        let engine = engine_parsed(path, &source)?;
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    fn read(path: &str, source: &str) -> Result<Parsed, String> {
        reader_parsed(path, &readable(source.as_bytes()))?
            .ok_or_else(|| format!("given up: {source}"))
    }

    /// One text per area. The mutation test grows with the square of their length.
    const MATCH_FIXTURES: &[(&str, &str)] = &[
        (
            "classes.m",
            "// License.\n#import <A/A.h>\n#include \"b.h\"\n@import C.D;\n@class Row, Set<T>;\n@protocol Late;\n/// Keeps rows.\n@protocol Saving <NSObject, Closing>\n// Saves.\n- (void)save;\n@optional\n@property (readonly) Row *last;\n@required\n+ (id<Late>)late;\n@end\n@interface Store : Base <Saving> {\n  @private Row *_row; int _a, *_b;\n  @public __weak id<Late> _late; void (^_done)(int);\n}\n@end\n@interface Store (Log) <Saving>\n@end\n@interface Store () { BOOL _open; }\n@end\n@interface StoreTests : XCTestCase\n- (void)testRow;\n@end\n",
        ),
        (
            "members.m",
            "@interface Row : NSObject\n@property (nonatomic, copy, getter=isA, setter=setA:) Row *a, *b;\n@property (class) id<Late> late; @property NSArray<Row *> *rows;\n@property (nullable) void (^done)(Row *row, BOOL ok);\n- (instancetype)initWithRow:(nullable Row *)row at:(int)place;\n- (Row * _Nullable)find:(id<Late>)key to:(Row **)out;\n+ (void)log:(NSString *)format, ...;\n- (NSArray<Row *> *)in:(out Row *__autoreleasing *)a for:(void (^)(Row *))b;\nextern int total;\n@end\n",
        ),
        (
            "bodies.m",
            "@implementation Row { int _x; }\n@synthesize a = _a, b; @dynamic late;\nstatic int LIMIT = 3, count;\n// Finds.\n- (Row *)find:(Row *)row at:(int)place {\n  return [self find:row at:LIMIT] ?: nil;\n}\n+ (id)make { return [[self alloc] init]; };\n- (void)old; { count = LIMIT; }\nint total(Row *a) { return a.size + LIMIT; }\n@end\n",
        ),
        (
            "messages.m",
            "void f(Row *a) {\n  [a b]; [[a b:c] d:e f:g, h, nil]; [A<Row *> make]; [(id)a b:(Row *)c];\n  [a.b c:@\"x\" d:@\"y\" @\"z\"]; [a in:LIMIT for:-1]; [super init]; [(a) b];\n  x = @selector(b:c:); y = [a b:@selector(d)]; z = [a b][c] + [d e].f;\n  [a b:c ? d : e f:^(int g) { [h i]; }]; b[[c d]] = [e f:&g];\n}\n",
        ),
        (
            "values.m",
            "void f(void) {\n  a = @[b, @1, @YES]; c = @{@\"d\": e, F: @[]}; g = @(h + 1); i = @encode(Row *);\n  j = ^{ k(); }; l = ^int(Row *m) { return N; }; o = ^Row *(void) { return p; };\n  if (@available(iOS 10, *)) q(^{ }, r); s = (__bridge id)t; u = (Row<P> *)v;\n}\n",
        ),
        (
            "locals.m",
            "void f(id self) {\n  __weak typeof(self) weak = self; __block Row *a = nil; NSArray<Row *> *b, **c;\n  id<P> d = e; id g; BOOL h = YES; void (^i)(int) = ^(int j) { }; Row *(^k)(void);\n  for (Row *m in b) { [m n]; } for (o in b) ; for (id p in [b q]) break;\n  @autoreleasepool { r(); } @synchronized(self) { s(); }\n  @try { t(); } @catch (Row *u) { @throw; } @finally { @throw v; }\n}\n",
        ),
        (
            "constants.m",
            "#define LIMIT 3\n#define ROW(NAME) NAME\n#if LIMIT > 2 && defined(DEBUG)\nstatic int SIZE = LIMIT;\n#endif\n@implementation Row\n#if FAST\n- (void)a:(int)LIMIT { b[LIMIT] = SIZE; }\n#endif\n- (void)c { int SIZE = 1; b[SIZE] = [d e:LIMIT]; f(^{ g[OTHER]; }); }\n@end\ntypedef enum Kind : NSInteger { KindA, KindB = LIMIT } Kind;\ntypedef void (^Done)(Row *row);\n",
        ),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in MATCH_FIXTURES {
            for source in [(*source).to_owned(), source.replace('\n', "\r\n")] {
                if !check(path, source.as_bytes())? {
                    return Err(format!("given up: {path}\n{source}"));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=.?:#,@", check)
    }

    /// Symbols as `owner.name kind`.
    fn symbols(parsed: &Parsed) -> Vec<String> {
        parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| format!("{}.{} {:?}", symbol.owner, symbol.name, symbol.kind()))
            .collect()
    }

    /// References in source order as `name kind`, with `<qualifier>` where one stands in front.
    fn references(parsed: &Parsed) -> Vec<String> {
        let mut refs = parsed.facts.refs.clone();
        refs.sort_by_key(|reference| reference.byte);
        refs.iter()
            .map(|reference| {
                let qualifier = reference.qualifier.as_ref();
                let object = qualifier.map_or_else(String::new, |object| format!("<{object}>"));
                format!("{} {:?}{object}", reference.name, reference.kind)
            })
            .collect()
    }

    /// The selectors of the methods.
    fn selectors(parsed: &Parsed) -> Vec<&str> {
        let identities = parsed
            .facts
            .source_identities
            .as_deref()
            .unwrap_or_default();
        identities
            .iter()
            .filter(|identity| identity.kind == SourceIdentityKind::Symbol)
            .map(|identity| identity.identity.as_str())
            .collect()
    }

    /// Where the grammar misreads the language, the language counts.
    #[test]
    fn the_language_wins_over_the_grammar() -> Result<(), String> {
        let cases: &[(&str, &[&str])] = &[
            // An argument in parentheses is no cast of the word behind it.
            (
                "void f(void) { [row add:(other) to:last]; }",
                &["add Call<row>", "to Call<row>"],
            ),
            // `protocol` is no function, and type arguments are no protocols.
            (
                "void f(void) { run(@protocol(Saving)); }",
                &["run Call", "Saving Type"],
            ),
            (
                "@interface Row<Key> : Base<Item *> <Saving>\n@end",
                &["Key Type", "Base Inherit", "Item Type", "Saving Implement"],
            ),
            // A caught name is no type.
            (
                "void f(void) { @try { run(); } @catch (id error) { } }",
                &["run Call"],
            ),
            (
                "@interface Row : Base\n- (nonnull Item *)next:(nonnull Key *)key;\n@end",
                &["Base Inherit", "Item Type", "Key Type"],
            ),
            // A parameter of a macro is no constant.
            ("#define ROW(NAME) NAME\n@class Row;", &[]),
        ];
        for (source, expected) in cases {
            assert_eq!(references(&read("x.m", source)?), *expected, "{source}");
        }
        Ok(())
    }

    /// Forms that the grammar rejects or loses.
    #[test]
    fn valid_forms_beyond_the_grammar_are_read() -> Result<(), String> {
        let cases: &[(&str, &[&str])] = &[
            ("NS_ROOT_CLASS @interface Row\n@end", &[".Row Class"]),
            (
                "@interface Row : Base\n#ifdef FAST\n@property int size;\n- (void)run;\n#endif\n@end",
                &[".Row Class", "Row.run Method"],
            ),
            (
                "@implementation Row\n#if FAST\n- (void)run:(int)a {\n#else\n- (void)run {\n#endif\n  go();\n}\n- (void)stop { }\n@end",
                &[".Row Class", "Row.run Method", "Row.stop Method"],
            ),
            (
                "@implementation Row\nEXPORT_ROWS();\nEXPORT_METHOD(add:(int)a) { go(); }\n- (void)stop { }\n@end",
                &[".Row Class", "Row.add Method", "Row.stop Method"],
            ),
            (
                "@interface Row : Base\n- (Row *MAYBE_NIL)next;\n@end",
                &[".Row Class", "Row.next Method"],
            ),
            (
                "void f(void) { [row :1]; id = 3; Row *a __unused = b; x = @selector (run); }",
                &[".f Fn"],
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(symbols(&read("x.m", source)?), *expected, "{source}");
        }
        let unnamed = read(
            "x.m",
            "@implementation Row\n- (void)move:(int)a :(int)b { }\n@end",
        )?;
        assert_eq!(selectors(&unnamed), ["move::"]);
        Ok(())
    }

    /// Variables between the members of a class are variables of the file, and a local of the same
    /// name hides them.
    #[test]
    fn constants_are_read_where_no_local_hides_them() -> Result<(), String> {
        let source = "@implementation Row\nstatic int LIMIT = 3;\n- (int)a { return b[LIMIT]; }\n- (int)c:(int)LIMIT { return b[LIMIT]; }\n@end";
        let parsed = read("x.m", source)?;
        let reads: Vec<u32> = parsed
            .facts
            .refs
            .iter()
            .filter(|reference| *reference.name == *"LIMIT")
            .map(|reference| reference.line)
            .collect();
        assert_eq!(reads, [3]);
        assert!(symbols(&parsed).contains(&".LIMIT Var".to_owned()));
        Ok(())
    }

    /// The grammar knows no C++, so only the reader has these.
    #[test]
    fn objective_cpp_is_read() -> Result<(), String> {
        let source = "namespace shop { class Row : public Base { void run() { [store_ add:row_]; } }; }\n@implementation Store\n- (void)add:(const shop::Row &)row {\n  for (const auto &next : rows_) { [self log:@(next.id)]; }\n  auto done = [self, row](int a) { [self add:rows_[a]]; };\n}\n@end\n";
        let parsed = read("x.mm", source)?;
        assert_eq!(
            symbols(&parsed),
            [
                ".shop Mod",
                ".Row Class",
                "Row.run Method",
                ".Store Class",
                "Store.add Method"
            ]
        );
        assert_eq!(
            references(&parsed),
            [
                "Base Inherit",
                "add Call<store_>",
                "Row Type<shop>",
                "log Call<self>",
                "add Call<self>"
            ]
        );
        assert_eq!(selectors(&parsed), ["add:"]);
        // `class Row;` declares no variable.
        let header = read(
            "x.h",
            "#import \"a.h\"\nclass Row;\nusing namespace shop;\nint count;\n",
        )?;
        assert_eq!(symbols(&header), [".count Var"]);
        // Without the ending of Objective-C++ it is no valid file.
        assert!(read("x.m", source).is_err());
        Ok(())
    }

    #[test]
    fn invalid_files_are_given_up() -> Result<(), String> {
        for source in [
            "@interface Row : Base\n- (void)run;\n",
            "@interface Row : Base\n- (void)run { }\n@end",
            "@implementation Row\n- (void)run;\n@end",
            "@implementation Row\n@property int a;\n@end",
            "@interface Row : Base\n- (void)run:;\n@end",
            "void f(void) { [row]; }",
            "void f(void) { [row add:]; }",
            "void f(void) { [row add to:1]; }",
            "void f(void) { a = @{b}; }",
            "void f(void) { @try { } }",
            "void f(void) { a = @selector(b c); }",
            "@end",
            "void f(void) { __weak }",
            "@implementation Row\n- (void)run { NS_UNAVAILABLE }\n@end",
        ] {
            assert!(
                reader_parsed("x.m", source.as_bytes())?.is_none(),
                "{source}"
            );
        }
        Ok(())
    }

    /// Every Objective-C file of the fixtures is read with the facts of the engine.
    #[test]
    fn corpus_matches_engine() -> Result<(), String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let mut pending = vec![root.join("languages/objc"), root.join("resolve/objc-app")];
        let mut files = 0;
        while let Some(path) = pending.pop() {
            if path.is_dir() {
                let entries = std::fs::read_dir(&path).map_err(|error| error.to_string())?;
                pending.extend(entries.flatten().map(|entry| entry.path()));
                continue;
            }
            let extension = path.extension().and_then(|extension| extension.to_str());
            if !matches!(extension, Some("m" | "mm" | "h")) {
                continue;
            }
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(&path).map_err(|error| error.to_string())?;
            if !check(&display, &source).map_err(|diff| format!("{display}: {diff}"))? {
                return Err(format!("given up: {display}"));
            }
            files += 1;
        }
        (files > 0)
            .then_some(())
            .ok_or_else(|| "no Objective-C files".to_owned())
    }

    /// Headers of other languages count as read here.
    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        for extension in ["m", "mm", "h"] {
            probe(extension, check);
        }
    }
}
