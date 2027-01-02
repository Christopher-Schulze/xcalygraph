//! A field is no symbol of the index, yet `show Type.field` names its declaration, who writes it and
//! who reads it, and leaves out locals, parameters and fields of the same name in other types.

use std::error::Error;
use std::fs;
use std::path::Path;

use super::support;

type TestResult = Result<(), Box<dyn Error>>;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

fn answer(root: &Path, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(arguments)
        .arg("-C")
        .arg(root)
        .output()?;
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn a_field_names_its_writers_and_readers() -> TestResult {
    let root = support::exclusive_dir("fields")?;
    for (file, source, field, expected) in [
        (
            "a.go",
            "package a\n\ntype Row struct {\n\tsize int\n}\n\ntype Other struct {\n\tsize int\n}\n\nfunc make() *Row {\n\treturn &Row{size: 1}\n}\n\nfunc (r *Row) grow() {\n\tr.size += 1\n}\n\nfunc read(rows []*Row, o Other) int {\n\tsize := o.size\n\tfor _, row := range rows {\n\t\tsize = row.size\n\t}\n\treturn size\n}\n",
            "Row.size",
            &[
                "a.go:4 field Row.size",
                "size int",
                "w make a.go:12",
                "rw Row.grow :16",
                "r read :22",
            ][..],
        ),
        (
            "A.java",
            "class Row {\n  int size;\n  Row(int size) { this.size = size; }\n  int length() { return size; }\n  void set(int size) { size = 2; }\n}\nclass Use {\n  int size;\n  int get(Row row) { return row.size + size; }\n}\n",
            "Row.size",
            &[
                "A.java:2 field Row.size",
                "int size;",
                "w Row.Row A.java:3",
                "r Row.length :4",
                "r Use.get :9",
            ],
        ),
        (
            "a.py",
            "class Row:\n    def __init__(self):\n        self.size = 1\n    def grow(self, size):\n        self.size += size\n\ndef read(row: Row):\n    size = 3\n    return row.size\n",
            "Row.size",
            &[
                "a.py:3 field Row.size",
                "self.size = 1",
                "w Row.__init__ a.py:3",
                "rw Row.grow :5",
                "r read :9",
            ],
        ),
        (
            "a.ts",
            "class Row {\n  constructor(private size: number) {}\n  grow() { this.size++; }\n  read() { return this.size; }\n}\nclass Other { size = 1; read() { return this.size; } }\n",
            "Row.size",
            &[
                "a.ts:2 field Row.size",
                "constructor(private size: number) {}",
                "rw Row.grow a.ts:3",
                "r Row.read :4",
            ],
        ),
        (
            "a.rs",
            "pub struct Row {\n    size: u32,\n}\nimpl Row {\n    fn new() -> Row {\n        Row { size: 1 }\n    }\n    fn grow(&mut self) {\n        self.size = 2;\n    }\n}\nfn read(row: &Row) -> u32 {\n    row.size\n}\n",
            "Row.size",
            &[
                "a.rs:2 field Row.size",
                "size: u32,",
                "w Row::new a.rs:6",
                "w Row::grow :9",
                "r read :13",
            ],
        ),
        (
            "a.m",
            "@interface Row : NSObject\n@property (nonatomic) int size;\n@end\n@implementation Row\n- (void)grow { _size = 2; }\n@end\n@implementation Use\n- (int)read:(Row *)row {\n  [row setSize:3];\n  return [row size];\n}\n@end\n",
            "Row.size",
            &[
                "a.m:2 field Row.size",
                "@property (nonatomic) int size;",
                "w Row.grow a.m:5",
                "w Use.read :9",
                "r Use.read :10",
            ],
        ),
    ] {
        let place = root.join(file.replace('.', "-"));
        fs::create_dir(&place)?;
        fs::write(place.join(file), source)?;
        let shown = answer(&place, &["show", field])?;
        assert_eq!(shown.lines().collect::<Vec<_>>(), expected, "{file}");
    }
    // The word alone: one type has it, or a choice; a search names it as well.
    let go = root.join("a-go");
    assert!(
        answer(&go, &["show", "size"])?.starts_with("field a.go:3 Row.size\nfield :7 Other.size")
    );
    assert!(answer(&go, &["find", "size"])?.starts_with("field a.go:3 Row.size\n"));
    assert!(answer(&go, &["show", "Row.width"])?.is_empty());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn field_values_keep_the_last_local_binding_and_stop_at_a_merge() -> TestResult {
    let root = support::exclusive_dir("field-values")?;
    let code = "class State:\n    def save(self, raw, other, replace):\n        data = normalize(raw)\n        data = other\n        self.value = encode(data)\n        if replace:\n            data = raw\n        self.value = data\n        return self.value\n";
    fs::write(root.join("state.py"), code)?;
    let shown = answer(&root, &["show", "State.value", "--all"])?;
    assert!(
        shown.contains("self.value = encode(data) <- :4 data = other <- :2 param other"),
        "{shown}"
    );
    assert!(shown.contains("self.value = data <- ?data"), "{shown}");
    assert!(!shown.contains("param raw"), "{shown}");
    let json = answer(&root, &["show", "State.value", "--all", "--json"])?;
    assert!(
        json.contains("\"line\":5,\"byte\":") && json.contains("data = other <- :2 param other"),
        "{json}"
    );
    assert!(!answer(&root, &["show", "State.value"])?.contains(" <- "));
    fs::write(
        root.join("state.py"),
        code.replace("data = other", "data = raw"),
    )?;
    let changed = answer(&root, &["show", "State.value", "--all"])?;
    assert!(
        changed.contains("data = raw <- ?raw") && !changed.contains("param other"),
        "{changed}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn field_boolean_matches_guard_polarity_across_methods() -> TestResult {
    let root = support::exclusive_dir("field-guard")?;
    let file = root.join("gate.py");
    let code = "class Gate:\n    def start(self):\n        self.open = True\n    def stop(self):\n        self.open = False\n    def use(self):\n        if not self.open:\n            raise Closed()\n    def enter(self):\n        if self.open:\n            return False\n    def skip(self, other):\n        if other.open:\n            raise Other()\n        if self.open and other.open:\n            raise Both()\nclass OtherGate:\n    def start(self):\n        self.open = True\n";
    fs::write(&file, code)?;
    let shown = answer(&root, &["show", "Gate.open", "--all", "--exact"])?;
    let active = code.find("open = True").ok_or("missing true")?;
    let inactive = code.find("open = False").ok_or("missing false")?;
    let read = code
        .find("open:\n            raise Closed")
        .ok_or("missing read")?;
    assert!(
        shown.contains(&format!(
            ":7+{read} False :5+{inactive} -> :8 raise Closed()"
        )),
        "{shown}"
    );
    assert!(
        shown.contains(&format!("True :3+{active} -> :11 return False")),
        "{shown}"
    );
    assert!(
        !shown.contains(":19") && !shown.contains("raise Both") && !shown.contains("raise Other"),
        "{shown}"
    );
    fs::write(&file, code.replace("if not self.open:", "if self.open:"))?;
    let changed = answer(&root, &["show", "Gate.open", "--all", "--json"])?;
    assert!(
        changed.contains(&format!("True :3+{active} -> :8 raise Closed()"))
            && !changed.contains("False :5+"),
        "{changed}"
    );
    let paired = code.replace("self.open = True", "self.open = False; self.open = True");
    fs::write(&file, &paired)?;
    let both = answer(&root, &["show", "Gate.open", "--all"])?;
    for (value, assignment) in [("True", "open = True"), ("False", "open = False")] {
        let at = paired.find(assignment).ok_or("missing assignment")?;
        assert!(both.contains(&format!("{value} :3+{at}")), "{both}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn field_state_cites_refusal_and_following_call() -> TestResult {
    let root = support::exclusive_dir("field-state")?;
    let code = "class Gate:\n    def start(self):\n        if self.ready:\n            reason = \"busy\"\n            raise RuntimeError(reason)\n        self.ready = True\n        with self.context():\n            self.run()\n    def reset(self):\n        if not self.ready:\n            return\n        self.ready = False\n        self.close()\n    def other(self, other):\n        if other.ready:\n            return\n        self.ready = True\n        other.close()\n";
    let file = root.join("gate.py");
    fs::write(&file, code)?;
    let shown = answer(&root, &["show", "Gate.ready", "--all"])?;
    assert!(
        shown.contains("if :3 self.ready -> :5 raise | next :7 with :8 self.run()"),
        "{shown}"
    );
    assert!(
        shown.contains("if :10 not self.ready -> :11 return | next :13 self.close()"),
        "{shown}"
    );
    assert!(
        !shown.contains("other.close()") && !shown.contains("if :15"),
        "{shown}"
    );
    fs::write(&file, code.replace("if self.ready:", "if not self.ready:"))?;
    let changed = answer(&root, &["show", "Gate.ready", "--all", "--json"])?;
    assert!(
        changed.contains("if :3 not self.ready -> :5 raise")
            && !changed.contains("if :3 self.ready"),
        "{changed}"
    );
    let branches = "class Gate:\n    async def open(self, other):\n        if other.ready:\n            return\n        elif not self.ready:\n            self.ready = (\n                create(\n                    other\n                )\n            )\n            await self.notify()\n    def idle(self):\n        if self.ready:\n            return\n        else:\n            self.wait()\n        self.ready = False\n";
    fs::write(&file, branches)?;
    let nested = answer(&root, &["show", "Gate.ready", "--all"])?;
    assert!(
        nested.contains(
            "self.ready = create(… | elif :5 not self.ready | next :11 await self.notify()"
        ),
        "{nested}"
    );
    assert!(
        !nested.contains("-> :14") && !nested.contains("-> :4"),
        "{nested}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn field_values_distinguish_same_line_writes_and_guards() -> TestResult {
    let root = support::exclusive_dir("field-guards")?;
    let code = "class RecordData {\n  label: string\n  set(input: Options, fallback: string = 'none') {\n    if (input) {\n      this.extra = input.extra\n      this.label = input.label; this.label = fallback\n    }\n  }\n}\nclass Other { label: string; set() { this.label = 'wrong' } }\n";
    fs::write(root.join("data.ts"), code)?;
    let shown = answer(&root, &["show", "RecordData.label", "--all"])?;
    for (pos, expected) in [
        (
            code.find("label = input"),
            "input.label if (input) <- :3 param input",
        ),
        (
            code.find("label = fallback"),
            "fallback if (input) <- :3 param fallback default 'none'",
        ),
    ] {
        let at = pos.ok_or("missing fixture write")?;
        assert!(
            shown.contains(&format!(":6+{at} this.label = {expected}")),
            "{shown}"
        );
    }
    assert!(!shown.contains("wrong"), "{shown}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn field_returns_use_the_requested_slot_of_the_actual_call() -> TestResult {
    let root = support::exclusive_dir("field-returns")?;
    let code = "def choose(left, right): return right\ndef swap(left, right): return right, left\ndef maybe(a, b):\n    if a: return a\n    return b\nclass State:\n    def save(self, raw, checked):\n        self.item = choose(checked, raw); self.item = choose(raw, checked)\n        self.item = swap(raw, checked)[1]\n        self.item = maybe(raw, checked)\n";
    fs::write(root.join("state.py"), code)?;
    for flags in [
        &["show", "State.item", "--all"][..],
        &["show", "State.item", "--all", "--json"],
    ] {
        let shown = answer(&root, flags)?;
        let values: Vec<_> = shown
            .lines()
            .filter(|l| l.starts_with("value ") || l.contains("\"t\":\"value\""))
            .collect();
        assert_eq!(values.len(), 4, "{shown}");
        assert!(
            values[0].contains("return right arg2=raw <- :7 param raw"),
            "{shown}"
        );
        assert!(
            values[1].contains("return right arg2=checked <- :7 param checked"),
            "{shown}"
        );
        assert!(
            values[2].contains("return[1] left arg1=raw <- :7 param raw"),
            "{shown}"
        );
        assert!(
            values[3].contains("maybe(raw, checked) <- ?") && !values[3].contains("return"),
            "{shown}"
        );
    }
    fs::write(root.join("state.py"), code.replace("[1]", "[0]"))?;
    let changed = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        changed.contains("return[0] right arg2=checked") && !changed.contains("return[1]"),
        "{changed}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn helper_alternatives_keep_the_guard_and_transformed_input() -> TestResult {
    let root = support::exclusive_dir("field-guarded-helper")?;
    let code = "def check(x):\n    x = convert(x)\n    if x < 0: raise Invalid()\n    elif x > 10: raise Limit()\n    return x\ndef copy(x):\n    if fixed(x): return x\n    return clone(x)\nclass State:\n    def save(self, data):\n        self.item = check(data)\n        self.item = copy(data)\n";
    fs::write(root.join("state.py"), code)?;
    for flags in [
        &["show", "State.item", "--all"][..],
        &["show", "State.item", "--all", "--json"],
    ] {
        let out = answer(&root, flags)?;
        for evidence in [
            "x = convert(x)",
            "if :3 x < 0 then :3 raise",
            "else if :4 x > 10 then :4 raise",
            "else :5+",
            "x inputs(x=data) <- :10 param data",
            "if :7 fixed(x) then :7+",
            "else :8+",
            "clone(x) inputs(x=data)",
        ] {
            assert!(out.contains(evidence), "{evidence}: {out}");
        }
        assert!(!out.contains("arg1=data"), "{out}");
    }
    fs::write(
        root.join("state.py"),
        code.replace("x = convert(x)", "mutate(x)"),
    )?;
    let out = answer(&root, &["show", "State.item", "--all"])?;
    assert!(!out.contains("x < 0") && out.contains("clone(x)"), "{out}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn discarded_or_shadowed_inputs_cannot_supply_a_computation() -> TestResult {
    let root = support::exclusive_dir("field-shadow")?;
    for (result, reads) in [
        ("other.raw", false),
        ("lambda raw: raw", false),
        ("[raw for raw in items]", false),
        ("pick(raw=other)", false),
        ("loop(raw)", false),
        ("normalize(raw)", true),
        ("[x for x in raw]", true),
    ] {
        let code = format!(
            "def loop(raw): return {result}\nclass State:\n    def save(self, data):\n        self.item = loop(data)\n"
        );
        fs::write(root.join("state.py"), code)?;
        let out = answer(&root, &["show", "State.item", "--all"])?;
        assert!(out.contains(result), "{out}");
        assert_eq!(out.contains("param data"), reads, "{out}");
        if result == "loop(raw)" {
            assert!(out.contains("inputs(raw=data) <- ?"), "{out}");
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn field_alternatives_keep_bypasses_and_early_exits() -> TestResult {
    let root = support::exclusive_dir("field-branches")?;
    let code = "class State:\n    def save(self, raw, allowed, bypass):\n        value = validate(raw)\n        if not allowed:\n            raise ValueError()\n        if bypass:\n            value = normalize(raw)\n            value = raw\n        self.item = value\n";
    fs::write(root.join("state.py"), code)?;
    let expected = "unless :4 not allowed, if :6 bypass then :8 raw else :3 validate(raw)";
    let shown = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        shown.contains(expected) && !shown.contains("normalize(raw)"),
        "{shown}"
    );
    let json = answer(&root, &["show", "State.item", "--all", "--json"])?;
    assert!(json.contains(expected), "{json}");
    fs::write(
        root.join("state.py"),
        code.replace("value = raw", "mutate(value)"),
    )?;
    let unknown = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        unknown.contains("<- ?value") && !unknown.contains("validate(raw)"),
        "{unknown}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn both_arms_of_a_field_write_share_one_condition() -> TestResult {
    let root = support::exclusive_dir("field-alternatives")?;
    let code = "class State {\n  item: string\n  save(input: string, safe: boolean) {\n    let value = input\n    if (safe) { value = clean(input) } else { value = input }\n    this.item = value\n  }\n}\n";
    fs::write(root.join("state.ts"), code)?;
    let shown = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        shown.contains("if :5 (safe) then :5 clean(input) else :5 input"),
        "{shown}"
    );
    fs::write(
        root.join("state.ts"),
        code.replace("(safe)", "(safe === true)"),
    )?;
    let compared = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        compared.contains("if :5 (safe === true) then :5 clean(input)"),
        "{compared}"
    );
    fs::write(
        root.join("state.ts"),
        code.replace("clean(input)", "clean(input); input = (value = input)"),
    )?;
    let changed = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        changed.contains("<- ?value") && !changed.contains("then :5 clean"),
        "{changed}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn nested_unpacking_preserves_the_local_slot_and_exclusions() -> TestResult {
    let root = support::exclusive_dir("field-unpack")?;
    let code = "class Choice:\n    def save(self, data, pair, flip):\n        if pair:\n            if flip:\n                result, other = data\n            else:\n                other, result = data\n        else:\n            result = data\n        if result is None:\n            raise ValueError()\n        self.item = result\n";
    fs::write(root.join("choice.py"), code)?;
    let shown = answer(&root, &["show", "Choice.item", "--all"])?;
    assert!(shown.contains("unless :10 result is None, if :3 pair then (if :4 flip then :5 unpack data[0] else :7 unpack data[1]) else :9 data"), "{shown}");
    fs::write(
        root.join("choice.py"),
        code.replace("other, result", "*other, result"),
    )?;
    let unknown = answer(&root, &["show", "Choice.item", "--all"])?;
    assert!(
        unknown.contains("<- ?result") && !unknown.contains("unpack"),
        "{unknown}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn aggregate_bypass_and_shared_local_keep_the_selected_version() -> TestResult {
    let root = support::exclusive_dir("field-slot-join")?;
    let code = "class State:\n    def save(self, data, bypass):\n        draft = {**data}\n        draft['key'] = clean(data)\n        if bypass:\n            draft['key'] = data\n        self.item = draft['key']\n";
    fs::write(root.join("state.py"), code)?;
    let choice = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        choice.contains(
            "?if :5 bypass then :6 draft['key'] = data else :4 draft['key'] = clean(data)"
        ),
        "{choice}"
    );
    let locals = "class State:\n    def save(self, data):\n        copy = {**data}\n        shared = clean(data)\n        copy['good'] = shared\n        shared = data\n        copy['bad'] = shared\n        self.item = {'renamed': copy['good']}\n        self.other = data\n    def read(self):\n        return self.other\n";
    fs::write(root.join("state.py"), locals)?;
    let before = answer(&root, &["show", "State.other", "--all"])?;
    let good = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        good.contains("copy['good'] = shared <- :4 shared = clean(data)")
            && !good.contains(":6 shared"),
        "{good}"
    );
    let swapped = locals
        .replace("copy['good'] =", "copy['temp'] =")
        .replace("copy['bad'] =", "copy['good'] =")
        .replace("copy['temp'] =", "copy['bad'] =");
    fs::write(root.join("state.py"), swapped)?;
    let changed = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        changed.contains("copy['good'] = shared <- :6 shared = data")
            && !changed.contains("clean(data)"),
        "{changed}"
    );
    assert!(before.contains("r State.read :11"), "{before}");
    assert_eq!(before, answer(&root, &["show", "State.other", "--all"])?);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn helper_cycle_discard_and_projection_have_distinct_boundaries() -> TestResult {
    let root = support::exclusive_dir("field-cycle")?;
    let code = "def first(raw): return second(raw)\ndef second(raw): return first(raw)\nclass State:\n    def save(self, data):\n        self.item = first(data)\n";
    fs::write(root.join("state.py"), code)?;
    let cycle = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        cycle.contains("inputs(raw=data) <- ?") && !cycle.contains("param data"),
        "{cycle}"
    );
    fs::write(
        root.join("state.py"),
        code.replace("return first(raw)", "return raw"),
    )?;
    let simple = answer(&root, &["show", "State.item", "--all"])?;
    assert!(simple.contains("param data"), "{simple}");
    let code = "class State:\n    def save(self, data):\n        validate(data)\n        self.item = data\n        values = parse(data)\n        self.first = values['First']\n        self.last = values['Last key']\n";
    fs::write(root.join("state.py"), code)?;
    let ignored = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        ignored.contains("?data :3 discarded validate(data)")
            && !ignored.contains("= validate(data)"),
        "{ignored}"
    );
    let last = answer(&root, &["show", "State.last", "--all", "--json"])?;
    assert!(
        last.contains("values['Last key'] <- :5 values = parse(data)")
            && !last.contains("['First']"),
        "{last}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn selected_entry_follows_one_alias_until_rebound() -> TestResult {
    let root = support::exclusive_dir("field-entries")?;
    let code = "class State:\n    def save(self, data, raw):\n        draft = {**data}\n        draft['safe'] = raw\n        draft['peer'] = raw\n        alias = draft\n        alias[\"safe\"] = clean(raw)\n        alias = {}\n        alias['safe'] = raw\n        self.item = {'renamed': draft['safe']}\n";
    fs::write(root.join("state.py"), code)?;
    let text = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        text.contains(
            "writes :3 draft = {**data} :6 alias = draft :7 alias[\"safe\"] = clean(raw)"
        ),
        "{text}"
    );
    for wrong in [":4 draft", ":5 draft", ":9 alias"] {
        assert!(!text.contains(wrong), "{text}");
    }
    let other = code.replace("renamed': draft['safe']", "renamed': draft['peer']");
    fs::write(root.join("state.py"), other)?;
    let selected = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        selected.contains(":5 draft['peer'] = raw") && !selected.contains("clean(raw)"),
        "{selected}"
    );
    fs::write(
        root.join("state.py"),
        code.replace("'renamed'", "mutate(draft)"),
    )?;
    let dynamic = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        dynamic.contains("<- ?") && !dynamic.contains("clean(raw)"),
        "{dynamic}"
    );
    for opaque in ["mutate(draft)", "draft[key] = raw", "draft.update(data)"] {
        fs::write(root.join("state.py"), code.replace("alias = {}", opaque))?;
        let unknown = answer(&root, &["show", "State.item", "--all"])?;
        assert!(
            unknown.contains("<- ?") && !unknown.contains("clean(raw)"),
            "{unknown}"
        );
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn aggregate_entries_are_specific_to_the_receiver_and_write_order() -> TestResult {
    let root = support::exclusive_dir("field-entry-order")?;
    let code = "class State {\n  item: object\n  save(input: Info, raw: string) {\n    const draft = {...input}\n    const other = {...input}\n    draft.name = clean(raw)\n    other.name = raw\n    draft.count = 1\n    draft['name'] = raw\n    this.item = draft\n  }\n}\n";
    fs::write(root.join("state.ts"), code)?;
    let text = answer(&root, &["show", "State.item", "--all"])?;
    assert!(
        text.contains(":8 draft.count = 1 :9 draft['name'] = raw")
            && !text.contains("clean(raw)")
            && !text.contains("other.name"),
        "{text}"
    );
    fs::write(
        root.join("state.ts"),
        code.replace("draft['name'] = raw", "other['name'] = raw"),
    )?;
    let json = answer(&root, &["show", "State.item", "--all", "--json"])?;
    assert!(
        json.contains(":6 draft.name = clean(raw)")
            && json.contains(":8 draft.count = 1")
            && !json.contains("other["),
        "{json}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Values of C# whose type stands in another file, and two types of one name.
#[test]
fn fields_of_csharp_are_followed_through_records_and_collections() -> TestResult {
    let root = support::exclusive_dir("fields-csharp")?;
    for (file, source) in [
        (
            "Rows.cs",
            "public record Row(int Size, string? Name);\npublic class Table\n{\n    public IReadOnlyList<Row> Rows { get; set; }\n    public int? Depth { get; set; }\n}\n",
        ),
        (
            "Use.cs",
            "class Use\n{\n    void Read(Table table)\n    {\n        foreach (var row in table.Rows.OrderBy(r => r.Size))\n        {\n            Show(row.Size);\n        }\n        var first = table.Rows[0];\n        Show(first.Name);\n        var made = new Table { Depth = 1 };\n        Show(((Table)Load()).Depth);\n    }\n}\n",
        ),
        (
            "Login.cs",
            "class Login\n{\n    public Input Form { get; set; }\n    public class Input { public string Email { get; set; } }\n    void Go() { Show(Form.Email); }\n}\n",
        ),
        (
            "Register.cs",
            "class Register\n{\n    public Input Form { get; set; }\n    public class Input { public string Email { get; set; } }\n    void Go() { Show(Form.Email); }\n}\n",
        ),
    ] {
        fs::write(root.join(file), source)?;
    }
    // A local, a lambda, a pattern and an object without a type are no field of the class.
    fs::write(
        root.join("Plain.cs"),
        "namespace Plain.Weight;\nclass Plain\n{\n    int Weight;\n    int Own { get { var Weight = 3; return Weight; } }\n    void Hide() { Do(Weight => Weight + 1); var (Weight, b) = Pair(); Use(Weight); }\n    void Loop() { foreach (var Weight in All()) { Use(Weight); }\n        Use(Weight); }\n    void Made() { Box box = new() { Weight = 1 }; Use(new { Weight = 2 });\n        Use(box with { Weight = 3 }); }\n    bool Test(object o) => o is Box { Weight: 3 };\n}\npublic record Box(int Weight);\n",
    )?;
    let plain = answer(&root, &["show", "Plain.Weight", "--all"])?;
    assert_eq!(
        plain,
        "Plain.cs:4 field Plain.Weight\nint Weight;\nr Plain.Loop Plain.cs:8\n"
    );
    let made = answer(&root, &["show", "Box.Weight", "--all"])?;
    assert!(made.contains("w Plain.Made Plain.cs:9,10\n"), "{made}");
    assert!(made.contains("r Plain.Test :11\n"), "{made}");
    for (field, expected, absent) in [
        ("Row.Size", "r Use.Read Use.cs:7?", ""),
        ("Row.Name", "r Use.Read Use.cs:10?", ""),
        (
            "Table.Depth",
            "w Use.Read Use.cs:11\nr Use.Read :12",
            "Rows.cs:5\n",
        ),
        ("Login.cs::Input.Email", "r Login.Go Login.cs:5", "Register"),
        (
            "Register.cs::Input.Email",
            "r Register.Go Register.cs:5",
            "Login",
        ),
    ] {
        let text = answer(&root, &["show", field, "--all"])?;
        assert!(text.contains(expected), "{field}:\n{text}");
        assert!(
            absent.is_empty() || !text.contains(absent),
            "{field}:\n{text}"
        );
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Untyped fields are read from the sources: only from files that can hold their type, and only
/// from the file that the name gives.
#[test]
fn an_untyped_field_is_found_where_its_type_stands() -> TestResult {
    let root = support::exclusive_dir("untyped-fields")?;
    let class = |name: &str, field: &str| {
        format!("class {name}:\n    def fill(self):\n        self.{field} = 1\n")
    };
    fs::write(root.join("disk.py"), class("Disk", "volume"))?;
    fs::write(root.join("tape.py"), class("Tape", "volume"))?;
    fs::write(root.join("plain.py"), "def f(row):\n    row.volume = 2\n")?;

    let disk = answer(&root, &["show", "Disk.volume"])?;
    assert!(disk.starts_with("disk.py:3 field Disk.volume"), "{disk}");
    let both = answer(&root, &["show", "volume"])?;
    assert!(
        both.contains("disk.py") && both.contains("tape.py"),
        "{both}"
    );
    // The other file has a field of this name, the named one decides.
    let tape = answer(&root, &["show", "tape.py::volume"])?;
    assert!(tape.starts_with("tape.py:3 field Tape.volume"), "{tape}");
    assert_eq!(answer(&root, &["show", "plain.py::volume"])?, "");
    assert_eq!(answer(&root, &["show", "Disc.volume"])?, "");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A field is read inside a text, behind `=>` and behind a comparison; an escaped value and a text
/// without values name nothing.
#[test]
fn fields_are_read_inside_texts_and_expression_bodies() -> TestResult {
    let root = support::exclusive_dir("fields-in-texts")?;
    for (file, source, field, readers, absent) in [
        (
            "a.cs",
            "class Row {\n  private int size = 1;\n  int One() => size;\n  bool Two(int limit) { return limit > size; }\n  string Three() => $\"{size}\";\n  string Four(Row row) { return $@\"a {row.size:x}\"; }\n  string Five() { return $\"{{size}}\" + \"{size}\"; }\n  int Six(int size) => size;\n}\n",
            "Row.size",
            &["Row.One ", "Row.Two ", "Row.Three ", "Row.Four "][..],
            &["Row.Five", "Row.Six"][..],
        ),
        (
            "a.dart",
            "class Row {\n  int size = 1;\n  int one() => size;\n  String two() => '$size';\n  String three(Row row) => \"${row.size}\";\n  String four() { return r'$size' + '\\$size'; }\n}\n",
            "Row.size",
            &["Row.one ", "Row.two ", "Row.three "],
            &["Row.four"],
        ),
        (
            "a.kt",
            "class Row(val size: Int) {\n  fun one() = \"$size\"\n  fun two(row: Row) = \"${row.size}\"\n  fun three() = \"\\$size\"\n}\n",
            "Row.size",
            &["Row.one ", "Row.two "],
            &["Row.three"],
        ),
        (
            "a.scala",
            "class Row(val size: Int) {\n  def one = s\"$size\"\n  def two(row: Row) = s\"${row.size}\"\n  def three = \"$size\"\n  def four = s\"$$size\"\n}\n",
            "Row.size",
            &["Row.one ", "Row.two "],
            &["Row.three", "Row.four"],
        ),
        (
            "a.groovy",
            "class Row {\n  int size = 1\n  String one(Row row) { return \"$row.size\" }\n  String two(Row row) { return \"${row.size}\" }\n  String three(Row row) { return '$row.size' }\n}\n",
            "Row.size",
            &["Row.one ", "Row.two "],
            &["Row.three"],
        ),
        (
            "a.php",
            "<?php\nclass Row {\n  public int $size = 1;\n  function one() { return \"$this->size\"; }\n  function two() { return \"{$this->size} x\"; }\n  function three() { return '$this->size'; }\n  function four() { return \"\\$this->size\"; }\n}\n",
            "Row.size",
            &["Row.one ", "Row.two "],
            &["Row.three", "Row.four"],
        ),
        (
            "a.vb",
            "Public Class Row\n  Public Size As Integer\n  Public Function One(item As Row) As String\n    Return $\"{item.Size}\"\n  End Function\n  Public Function Two(item As Row) As String\n    Return \"{item.Size}\"\n  End Function\nEnd Class\n",
            "Row.Size",
            &["Row.One "],
            &["Row.Two"],
        ),
    ] {
        let place = root.join(file.replace('.', "-"));
        fs::create_dir(&place)?;
        fs::write(place.join(file), source)?;
        let shown = answer(&place, &["show", field, "--all"])?;
        for reader in readers {
            assert!(
                shown.contains(&format!("r {reader}")),
                "{file} {reader}: {shown}"
            );
        }
        for name in absent {
            assert!(!shown.contains(name), "{file} {name}: {shown}");
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The markup of a component reads the fields that its code-behind declares; a component of the
/// same name in another namespace has its own.
#[test]
fn a_component_reads_the_fields_of_its_code_behind() -> TestResult {
    let root = support::exclusive_dir("fields-code-behind")?;
    let behind = |space: &str| {
        format!(
            "namespace Shop.{space};\n\npublic partial class Rows\n{{\n    private string title = \"\";\n}}\n"
        )
    };
    for (file, source) in [
        (
            "Shop.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk.Razor\"></Project>\n".to_owned(),
        ),
        (
            "Pages/Rows.razor",
            "@namespace Shop.Pages\n<p>none</p>\n<p>@title</p>\n".to_owned(),
        ),
        ("Pages/Rows.razor.cs", behind("Pages")),
        (
            "Admin/Rows.razor",
            "@namespace Shop.Admin\n<p>none</p>\n".to_owned(),
        ),
        ("Admin/Rows.razor.cs", behind("Admin")),
    ] {
        let path = root.join(file);
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::write(path, source)?;
    }
    let shown = answer(&root, &["show", "Pages/Rows.razor.cs::Rows.title", "--all"])?;
    assert!(shown.contains("r Rows Pages/Rows.razor:3"), "{shown}");
    let other = answer(&root, &["show", "Admin/Rows.razor.cs::Rows.title", "--all"])?;
    assert!(other.contains("field Rows.title"), "{other}");
    assert!(!other.contains("Rows.razor:3"), "{other}");
    fs::remove_dir_all(root)?;
    Ok(())
}
