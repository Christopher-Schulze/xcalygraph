//! What the lists and hashes of a Ruby file hold: `@rows = [Row.new]`, `@rows << Row.new`,
//! `ROWS = { a: Row.new }`. The parameter of a block on such a list, `rows.first` and `rows[0]` are
//! one of its items. A list that anything else gets into says nothing.

use super::{
    Binding, Facts, FastMap, FastSet, NO_BYTE, Scopes, Stated, Words, is_constant, type_of,
};

/// An item can also come from elsewhere, so it is made by a call: an inferred type.
fn made(held: Held) -> String {
    held.item + ".new()"
}

/// Methods that give a list of the same items.
const SAME: [&str; 27] = [
    "compact",
    "concat",
    "drop",
    "drop_while",
    "dup",
    "each",
    "filter",
    "find_all",
    "freeze",
    "lazy",
    "reject",
    "reverse",
    "rotate",
    "select",
    "shuffle",
    "sort",
    "sort_by",
    "take",
    "take_while",
    "to_a",
    "to_set",
    "tap",
    "uniq",
    "values",
    "values_at",
    "clone",
    "each_entry",
];
/// Methods that give one item.
const ONE: [&str; 17] = [
    "at",
    "delete",
    "delete_at",
    "detect",
    "dig",
    "fetch",
    "find",
    "first",
    "last",
    "max",
    "max_by",
    "min",
    "min_by",
    "pop",
    "sample",
    "shift",
    "slice",
];
/// Methods that hand each item to their block.
const EACH: [&str; 34] = [
    "all?",
    "any?",
    "collect",
    "count",
    "detect",
    "each",
    "each_entry",
    "each_pair",
    "each_value",
    "each_with_index",
    "each_with_object",
    "filter",
    "filter_map",
    "find",
    "find_all",
    "find_index",
    "flat_map",
    "group_by",
    "map",
    "max_by",
    "min_by",
    "none?",
    "one?",
    "partition",
    "reject",
    "reverse_each",
    "select",
    "sort_by",
    "sum",
    "take_while",
    "tally_by",
    "to_h",
    "uniq",
    "drop_while",
];
/// Methods that put their argument into the list.
const PUT: [&str; 5] = ["add", "append", "prepend", "push", "unshift"];

/// Methods that change a list in a way that is not read here.
const CHANGE: [&str; 8] = [
    "collect!", "concat", "fill", "insert", "map!", "merge!", "replace", "update",
];
/// Tokens of one value that builds a list.
const LONGEST_BUILT: usize = 64;

/// The items of a list or, with `hash`, the values of a hash.
#[derive(Clone, PartialEq, Eq)]
struct Held {
    item: String,
    hash: bool,
}

#[derive(Default)]
struct Lists<'t> {
    held: FastMap<(Option<u32>, String), Option<Held>>,
    /// The names that `attr_reader` declares, by their class.
    readers: FastSet<(u32, &'t str)>,
}

impl Lists<'_> {
    /// Notes what a name holds; two different things are none.
    fn hold(&mut self, key: Option<(Option<u32>, String)>, held: Option<Held>) {
        let Some(key) = key else { return };
        match self.held.get_mut(&key) {
            Some(known) if *known != held => *known = None,
            Some(_) => {}
            None => {
                self.held.insert(key, held);
            }
        }
    }
}

impl<'t> Words<'t> {
    /// Binds the names that take items out of a list of the file.
    pub(super) fn list_items(&self, scopes: &Scopes<'_>, facts: &mut Facts, stated: &Stated) {
        let mut lists = self.filled(scopes, facts);
        // `# @param [Array<Row>] rows`
        for (scope, name, item) in &stated.lists {
            let item = item.clone();
            let held = Some(Held { item, hash: false });
            lists.held.insert((Some(*scope), name.clone()), held);
        }
        if lists.held.values().all(Option::is_none) {
            return;
        }
        let mut found: Vec<Binding> = Vec::new();
        let implied: Vec<usize> = (0..self.tokens.len())
            .filter(|&at| matches!(self.at(at), "it" | "_1"))
            .collect();
        for index in 0..self.blocks.len() {
            self.handed_items(index, &implied, &lists, scopes, facts, &mut found);
        }
        for at in 0..self.tokens.len() {
            // `row = rows.first`, `for row in rows`
            if self.is_word(at)
                && self.at(at + 1) == "="
                && !matches!(self.at(at + 2), "=" | "~" | ">")
                && self.starts_statement(at)
                && !self.at(at).starts_with('@')
                && let Some((item, end)) = self.item_at(at + 2, &lists, scopes, facts)
                && self.ends_statement(end)
            {
                found.push(self.binding(scopes, at, item + ".new()", false, None));
            } else if self.at(at) == "for"
                && self.is_word(at + 1)
                && self.at(at + 2) == "in"
                && let Some((held, _)) = self.held_at(at + 3, &lists, scopes, facts)
                && !held.hash
            {
                found.push(self.binding(scopes, at + 1, made(held), false, None));
            }
        }
        self.taken_items(&lists, scopes, facts, &mut found);
        facts.bindings.extend(found);
    }

    /// The key of a list by its first token: a variable of the class, a constant or a local name.
    fn list_key(
        &self,
        at: usize,
        scopes: &Scopes<'_>,
        facts: &Facts,
    ) -> Option<(Option<u32>, String)> {
        let name = self.at(at);
        let byte = self.tokens.get(at)?.start as usize;
        if let Some(own) = name.strip_prefix('@') {
            return Some((self.class_at(scopes, byte, facts), own.to_owned()));
        }
        if !self.is_word(at) {
            return None;
        }
        if name.starts_with(|ch: char| ch.is_ascii_uppercase()) {
            return Some((self.class_at(scopes, byte, facts), name.to_owned()));
        }
        Some((scopes.at(byte), name.to_owned()))
    }

    /// Every list that the code fills, by its name; `None` for one that holds something unknown.
    fn filled(&self, scopes: &Scopes<'_>, facts: &Facts) -> Lists<'t> {
        let mut lists = Lists {
            readers: self.readers(scopes, facts),
            ..Lists::default()
        };
        // Parameters and names that take one of several values.
        self.each_local(|at, _| {
            let looped = at > 1 && self.at(at - 1) == "in" && !self.starts_statement(at - 1);
            if self.starts_statement(at) && self.given_at(at).is_some() || looped {
                return;
            }
            let default = matches!(self.at(at + 1), "=" | ":") && self.at(at + 2) == "[";
            let held = default.then(|| self.written_list(at + 2)).flatten();
            lists.hold(self.list_key(at, scopes, facts), held.map(|(held, _)| held));
        });
        for at in 0..self.tokens.len() {
            if !self.is_word(at) {
                continue;
            }
            let key = || self.list_key(at, scopes, facts);
            let put = |value: usize, hash: bool| {
                let item = self.new_item(value);
                item.map(|(item, _)| Held { item, hash })
            };
            if self.at(at + 1) == "<" && self.at(at + 2) == "<" {
                lists.hold(key(), put(at + 3, false));
                continue;
            }
            if self.at(at + 1) == "." {
                let method = self.at(at + 2);
                if PUT.contains(&method) {
                    let value = at + 3 + usize::from(self.at(at + 3) == "(");
                    lists.hold(key(), put(value, false));
                } else if CHANGE.contains(&method) {
                    lists.hold(key(), None);
                }
                continue;
            }
            if !self.starts_statement(at) {
                continue;
            }
            if self.at(at + 1) == "["
                && let Some(behind) = self.behind(at + 1)
            {
                let or = usize::from(self.at(behind) == "|" && self.at(behind + 1) == "|") * 2;
                if self.at(behind + or) == "=" && !matches!(self.at(behind + or + 1), "=" | "~") {
                    lists.hold(key(), put(behind + or + 1, true));
                }
                continue;
            }
            let Some(value) = self.given_at(at) else {
                continue;
            };
            let empty = match (self.at(value), self.at(value + 1)) {
                ("[", "]") | ("{", "}") => self.ends_statement(value + 2),
                ("nil", _) => self.ends_statement(value + 1),
                _ => false,
            };
            // An empty list says nothing yet.
            if !empty {
                let held = self
                    .held_at(value, &lists, scopes, facts)
                    .filter(|&(_, end)| self.ends_statement(end))
                    .map(|(held, _)| held);
                lists.hold(key(), held);
            }
        }
        lists
    }

    /// Where the value of `rows = ..`, `rows ||= ..` and `rows += ..` starts.
    fn given_at(&self, at: usize) -> Option<usize> {
        match (self.at(at + 1), self.at(at + 2), self.at(at + 3)) {
            ("=", next, _) if !matches!(next, "=" | "~" | ">") => Some(at + 2),
            ("|", "|", "=") => Some(at + 4),
            ("+" | "|" | "-" | "&", "=", _) => Some(at + 3),
            _ => None,
        }
    }

    /// `Array.new(3) { Row.new }`, `Hash.new { |rows, key| rows[key] = Row.new }` and
    /// `lines.map { |line| Row.new(line) }`: the list and the index behind it.
    fn built(&self, start: usize) -> Option<(Held, usize)> {
        let mut at = start;
        let open = loop {
            if at > start + LONGEST_BUILT || self.ends_statement(at) && at > start {
                return None;
            }
            match self.at(at) {
                "(" | "[" => at = self.behind(at)?,
                "{" | "do" => {
                    let name = match self.at(at.checked_sub(1)?) {
                        ")" => self.before(at - 1)?.checked_sub(1)?,
                        _ => at - 1,
                    };
                    let dotted = name > start && self.at(name - 1) == ".";
                    match self.at(name) {
                        "map" | "collect" | "filter_map" if dotted => break at,
                        "new"
                            if name == start + 2 && matches!(self.at(start), "Array" | "Hash") =>
                        {
                            break at;
                        }
                        _ if self.at(at) == "{" => at = self.behind(at)?,
                        _ => return None,
                    }
                }
                "" => return None,
                _ => at += 1,
            }
        };
        let close = self.blocks[self.block_at(open)?].close;
        let mut last = close;
        while last > open && self.at(last - 1) == "\n" {
            last -= 1;
        }
        let mut first = last;
        while first > open + 1
            && !matches!(self.at(first - 1), "\n" | ";" | "|")
            && last - first < LONGEST_BUILT
        {
            first -= 1;
            if matches!(self.at(first), ")" | "]" | "}") {
                first = self.before(first)?;
            }
        }
        let hash = self.at(start) == "Hash" && self.at(start + 1) == ".";
        if hash {
            // `rows[key] = Row.new`
            let behind = self
                .behind(first + 1)
                .filter(|_| self.at(first + 1) == "[")?;
            first = behind + 1;
        }
        let (item, end) = self.new_item(first)?;
        (end == last).then_some((Held { item, hash }, close + 1))
    }

    /// `Row` of `Row.new(1)` as a whole item, and the index behind it.
    fn new_item(&self, at: usize) -> Option<(String, usize)> {
        let (path, end) = self.path(at)?;
        let item = type_of(&path);
        let whole =
            matches!(self.at(end), "," | "]" | "}" | ")" | "\n") || self.ends_statement(end);
        (whole && path.ends_with(".new()") && is_constant(&item)).then_some((item, end))
    }

    /// `[Row.new, Row.new]`, `{ a: Row.new, "b" => Row.new }` and the index behind it.
    fn written_list(&self, open: usize) -> Option<(Held, usize)> {
        let hash = self.at(open) == "{";
        let behind = self.behind(open)?;
        let mut item: Option<String> = None;
        let mut at = open + 1;
        while at + 1 < behind {
            while self.at(at) == "\n" {
                at += 1;
            }
            if at + 1 >= behind {
                break;
            }
            if hash {
                // Behind the key.
                let key = at;
                while at < behind
                    && !(self.at(at) == ":" && at > key && self.joined(at - 1))
                    && !(self.at(at) == "=" && self.at(at + 1) == ">")
                {
                    at += 1;
                }
                at += if self.at(at) == "=" { 2 } else { 1 };
            }
            let (found, end) = self.new_item(at)?;
            if item.as_ref().is_some_and(|item| *item != found) {
                return None;
            }
            item = Some(found);
            at = end;
            while self.at(at) == "\n" {
                at += 1;
            }
            at += usize::from(self.at(at) == ",");
        }
        Some((Held { item: item?, hash }, behind))
    }

    /// The list that the expression at `start` gives, and the index behind it.
    fn held_at(
        &self,
        start: usize,
        lists: &Lists<'_>,
        scopes: &Scopes<'_>,
        facts: &Facts,
    ) -> Option<(Held, usize)> {
        let (held, end, one) = self.followed(start, usize::MAX, lists, scopes, facts)?;
        (!one).then_some((held, end))
    }

    /// The item that the expression at `start` gives, and the index behind it.
    fn item_at(
        &self,
        start: usize,
        lists: &Lists<'_>,
        scopes: &Scopes<'_>,
        facts: &Facts,
    ) -> Option<(String, usize)> {
        let (held, end, one) = self.followed(start, usize::MAX, lists, scopes, facts)?;
        one.then_some((held.item, end))
    }

    /// What `rows`, `@rows`, `ROWS` or `self.rows` at `start` holds, and the index behind it.
    fn named_list(
        &self,
        start: usize,
        lists: &Lists<'_>,
        scopes: &Scopes<'_>,
        facts: &Facts,
    ) -> Option<(Held, usize)> {
        let own = self.at(start) == "self" && self.at(start + 1) == ".";
        let name = if own { start + 2 } else { start };
        let key = self.list_key(name, scopes, facts)?;
        let known = match lists.held.get(&key) {
            Some(known) if !own => known.as_ref(),
            _ if key.1.starts_with(|ch: char| ch.is_ascii_uppercase()) => {
                lists.held.get(&(None, key.1))?.as_ref()
            }
            // `rows` behind `attr_reader :rows`
            _ => {
                let class = self.class_at(scopes, self.tokens[name].start as usize, facts)?;
                if !lists.readers.contains(&(class, self.at(name))) {
                    return None;
                }
                lists.held.get(&(Some(class), key.1))?.as_ref()
            }
        };
        Some((known?.clone(), name + 1))
    }

    /// Follows the expression at `start` to `limit` or to its first item; whether it is one.
    fn followed(
        &self,
        start: usize,
        limit: usize,
        lists: &Lists<'_>,
        scopes: &Scopes<'_>,
        facts: &Facts,
    ) -> Option<(Held, usize, bool)> {
        let (mut held, mut at) = if matches!(self.at(start), "[" | "{") {
            self.written_list(start)?
        } else if let Some(known) = self.named_list(start, lists, scopes, facts) {
            known
        } else {
            self.built(start)?
        };
        loop {
            if at >= limit {
                return Some((held, at, false));
            }
            if self.at(at) == "[" && self.joined(at - 1) {
                return Some((held, self.behind(at)?, true));
            }
            let mut dot = at;
            if self.at(dot) == "&" && self.at(dot + 1) == "." {
                dot += 1;
            }
            if self.at(dot) != "." || !self.is_word(dot + 1) {
                return Some((held, at, false));
            }
            let method = self.at(dot + 1);
            let mut end = dot + 2;
            let mut counted = false;
            if self.at(end) == "(" && self.joined(end - 1) {
                // `rows.first(2)` is a list again.
                counted = matches!(
                    method,
                    "first" | "last" | "sample" | "pop" | "shift" | "min" | "max"
                );
                end = self.behind(end)?;
            }
            if self.at(end) == "{" {
                end = self.behind(end)?;
            }
            if end > limit {
                // The block or the call that asks starts here.
                return Some((held, at, false));
            }
            if SAME.contains(&method) || counted {
                held.hash &= !matches!(method, "values" | "to_a" | "sort_by" | "values_at");
                at = end;
            } else if ONE.contains(&method) {
                return Some((held, end, true));
            } else {
                return None;
            }
        }
    }

    /// The parameters of a block that a list hands its items to.
    fn handed_items(
        &self,
        index: usize,
        implied: &[usize],
        lists: &Lists<'_>,
        scopes: &Scopes<'_>,
        facts: &Facts,
        found: &mut Vec<Binding>,
    ) {
        let open = self.blocks[index].open;
        let Some((start, name)) = self.call_before(open) else {
            return;
        };
        let method = self.at(name);
        let folds = matches!(method, "inject" | "reduce");
        if !folds && !EACH.contains(&method) {
            return;
        }
        let dot = name
            - 1
            - usize::from(self.at(name - 1) == "." && self.at(name.saturating_sub(2)) == "&");
        let Some((held, end, false)) = self.followed(start, dot, lists, scopes, facts) else {
            return;
        };
        if end != dot {
            return;
        }
        let bar = open + 1;
        if self.at(bar) != "|" {
            // `rows.map { it.go }`, `rows.map { _1.go }`
            let close = self.blocks[index].close;
            let first = implied.get(implied.partition_point(|&at| at < bar));
            if let Some(&first) = first.filter(|&&at| at < close && !held.hash && !folds) {
                found.push(self.block_parameter(scopes, first, index, made(held)));
            }
            return;
        }
        let mut names = Vec::new();
        let mut at = bar + 1;
        while !matches!(self.at(at), "|" | "") && at < bar + 64 {
            if self.at(at) == "(" {
                names.push(None);
                at = self.behind(at).unwrap_or(at + 1);
                continue;
            }
            if self.is_word(at) && matches!(self.at(at - 1), "|" | ",") {
                names.push(Some(at));
            }
            at += 1;
        }
        let place = match method {
            // `rows.inject { |sum, row| .. }`
            _ if folds => 1,
            "each_value" => 0,
            _ if held.hash && matches!(method, "each_with_index" | "each_with_object") => return,
            _ if held.hash => 1,
            _ => 0,
        };
        if let Some(Some(name)) = names.get(place) {
            found.push(self.block_parameter(scopes, *name, index, made(held)));
        }
    }

    /// Where the receiver of the call in front of a block starts, and the name of the call.
    fn call_before(&self, open: usize) -> Option<(usize, usize)> {
        let mut last = open.checked_sub(1)?;
        if self.at(last) == ")" {
            last = self.before(last)?.checked_sub(1)?;
        }
        if !self.is_word(last) || self.at(last.checked_sub(1)?) != "." {
            return None;
        }
        Some((self.chain_start(last - 1)?, last))
    }

    /// The first token of the expression in front of the dot at `dot`.
    fn chain_start(&self, dot: usize) -> Option<usize> {
        const LONGEST: usize = 32;
        let mut end = dot - usize::from(self.at(dot.checked_sub(1)?) == "&");
        for _ in 0..LONGEST {
            let mut at = end.checked_sub(1)?;
            while matches!(self.at(at), ")" | "]" | "}") {
                let open = self.before(at)?;
                let before = open.checked_sub(1)?;
                if !self.is_word(before) && !matches!(self.at(before), ")" | "]")
                    || !self.joined(before) && self.at(open) == "["
                {
                    // `[Row.new].first`
                    return (self.at(open) == "[").then_some(open);
                }
                at = before;
            }
            if !self.is_word(at) {
                return None;
            }
            match at.checked_sub(1).map(|before| self.at(before)) {
                Some(".") => end = at - 1 - usize::from(at > 1 && self.at(at - 2) == "&"),
                _ => return Some(at),
            }
        }
        None
    }

    /// Calls on one item: `rows.first.go`, `rows[0].go`, `ROWS.fetch(:a).go`. The receiver gets a
    /// name of its own.
    fn taken_items(
        &self,
        lists: &Lists<'_>,
        scopes: &Scopes<'_>,
        facts: &mut Facts,
        found: &mut Vec<Binding>,
    ) {
        let mut renamed = Vec::new();
        for (index, reference) in facts.refs.iter().enumerate() {
            if reference.qualifier.is_none() || reference.byte == NO_BYTE {
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            // `rows.map(&:sell)` calls it on each item.
            let named = at > 3 && self.at(at - 1) == ":" && self.at(at - 2) == "&";
            let dot = match named {
                true if self.at(at - 3) == "(" && EACH.contains(&self.at(at - 4)) => at - 5,
                true => continue,
                false => at.wrapping_sub(1),
            };
            if self.at(dot) != "." {
                continue;
            }
            let end = dot - usize::from(dot > 0 && self.at(dot - 1) == "&");
            let Some(start) = self.chain_start(dot) else {
                continue;
            };
            let limit = if named { end } else { usize::MAX };
            let Some((held, behind, one)) = self.followed(start, limit, lists, scopes, facts)
            else {
                continue;
            };
            if behind != end || one == named {
                continue;
            }
            let name = format!(
                "{}_item{}",
                self.at(start).trim_start_matches(['@', '[', '{']),
                start
            );
            found.push(Binding {
                scope: scopes.at(reference.byte as usize),
                name: name.as_str().into(),
                type_name: made(held).into(),
                line: reference.line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: false,
            });
            renamed.push((index, name));
        }
        let mut seen: FastSet<usize> = FastSet::default();
        for (index, name) in renamed {
            if seen.insert(index) {
                facts.refs[index].qualifier = Some(name.into());
            }
        }
    }
}
