//! Which exits leave a locally acquired resource unreleased.
//! A language adapter lowers one function to `Op`; the walk below keeps, per acquisition,
//! every status that some modelled path can give it. Branches join by union, so an exit
//! where all paths agree stays distinct from one where only some do.
//! The function itself supplies the contract: it releases the same variable somewhere.

use super::show::snippet;
use super::{Value, Writer};
use crate::domain::filetype::FileType;
use tree_sitter::Node;

mod c;
mod go;
mod kotlin;
mod managed;
mod python;
mod ruby;
mod swift;
mod typescript;

/// Limits of the bit sets. A larger function gets no verdict instead of a partial one.
const MAX_SITES: usize = 64;
const MAX_PASSES: usize = 64;
const MAX_SOURCE: usize = 64 * 1024;
/// Scripts are parsed as a whole file.
const MAX_FILE: usize = 1024 * 1024;
/// Executed operations per function. Nested loops repeat until their states stop growing.
const MAX_STEPS: usize = 100_000;

/// A function value under one of these names, returned by a call, is its cleanup.
const CLEANUPS: [&str; 7] = [
    "cancel",
    "cleanup",
    "release",
    "unlock",
    "closer",
    "dispose",
    "unsubscribe",
];

const ABSENT: u8 = 1;
/// The variable still refers to the unreleased resource.
const HELD: u8 = 2;
const DEFERRED: u8 = 8;
const RELEASED: u8 = 16;
const RETURNED: u8 = 32;
/// The variable was rebound. A loss is recorded where that happens.
const DONE: u8 = 64;
/// Returned, but already released or released on the way out.
const CLOSED: u8 = 128;

/// An ordinary error, and a cancellation or exit that `except Exception` misses.
const ERROR: u8 = 1;
const CANCEL: u8 = 2;

const NIL: u8 = 1;
const SET: u8 = 2;

pub(super) type Var = usize;
pub(super) type Flag = usize;

/// One acquisition of one variable. `flag` is the error result bound with it.
pub(super) struct Site<'t> {
    var: Var,
    node: Node<'t>,
    flag: Option<Flag>,
    lock: bool,
    /// Variables handed to the acquiring call. Releasing one can release this resource.
    from: Vec<Var>,
    /// Another object gave it and can close it or give it again: `connection.createStatement()`.
    part: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Fact {
    /// The error result is nil (`NIL`) or not (`SET`).
    Flag(Flag, u8),
    Var(Var, u8),
}

/// Alternatives of facts that hold together. One empty alternative says nothing.
pub(super) type Facts = Vec<Vec<Fact>>;

#[derive(Clone, Copy)]
pub(super) enum Status {
    Known(u8),
    Copy(Flag),
}

pub(super) enum Op<'t> {
    Acquire(usize),
    Release(Var, Node<'t>),
    /// Handed to a call, a value or a closure. A later release here proves a loan,
    /// unless the hand-off produced a value that can own the resource now.
    Pass(Var, usize),
    Clobber(Var, Node<'t>),
    SetFlag(Flag, u8),
    /// An error derived from another one: nil exactly when that one is.
    CopyFlag(Flag, Flag),
    Defer(Var),
    DeferBlock(usize, Vec<Op<'t>>),
    If {
        yes: Facts,
        no: Facts,
        then: Vec<Op<'t>>,
        other: Vec<Op<'t>>,
    },
    Switch(Vec<Vec<Op<'t>>>),
    Loop {
        label: Option<&'t str>,
        endless: bool,
        body: Vec<Op<'t>>,
        step: Vec<Op<'t>>,
    },
    /// Target of a break without repetition.
    Block(Option<&'t str>, bool, Vec<Op<'t>>),
    Return {
        node: Node<'t>,
        vars: Vec<Var>,
        flag: Option<(Flag, Status)>,
    },
    /// This call or await can raise.
    Throw(Node<'t>, u8),
    /// An explicit raise, an exit of its own.
    Raise(Node<'t>, u8),
    Try {
        body: Vec<Op<'t>>,
        handlers: Vec<Handler<'t>>,
        other: Vec<Op<'t>>,
        finally: Vec<Op<'t>>,
    },
    Break(Option<&'t str>),
    Continue(Option<&'t str>),
    Stop,
}

pub(super) struct Handler<'t> {
    /// `ERROR` and `CANCEL` as far as the clause can match them.
    kinds: u8,
    /// The clause matches everything of these kinds.
    certain: bool,
    body: Vec<Op<'t>>,
}

#[derive(Default)]
pub(super) struct Function<'t> {
    pub sites: Vec<Site<'t>>,
    /// Receiving syntax and whether it can only borrow.
    pub passes: Vec<(Node<'t>, bool)>,
    /// Locks whose release or later acquisition belongs to the caller.
    pub lent: Vec<Var>,
    /// Released operand per variable, as written.
    pub keys: Vec<&'t str>,
    /// C: a variable takes borrowed values as well, and locks can nest.
    pub careful: bool,
    pub flags: usize,
    pub defers: usize,
    pub body: Vec<Op<'t>>,
}

/// More alternatives than this say nothing instead of costing a walk each.
const MAX_ALTERNATIVES: usize = 8;

fn both(left: &Facts, right: &Facts) -> Facts {
    if left.len() * right.len() > MAX_ALTERNATIVES {
        return vec![Vec::new()];
    }
    left.iter()
        .flat_map(|a| right.iter().map(move |b| [a.as_slice(), b].concat()))
        .collect()
}

fn either(mut left: Facts, right: Facts) -> Facts {
    left.extend(right);
    if left.len() > MAX_ALTERNATIVES {
        return vec![Vec::new()];
    }
    left
}

#[derive(Clone, PartialEq)]
struct State {
    masks: Vec<u8>,
    passes: Vec<u64>,
    flags: Vec<u8>,
    /// Sites acquired together with the current value of each flag.
    tied: Vec<u64>,
    /// Per deferred block: 1 may be missing, 2 may be registered.
    defers: Vec<u8>,
}

impl State {
    fn join(&mut self, other: &State) {
        let without = |masks: &[u8]| {
            let held = |i: usize, mask: &u8| u64::from(mask & HELD == 0) << i;
            masks
                .iter()
                .enumerate()
                .fold(0, |set, (i, mask)| set | held(i, mask))
        };
        let (mine, theirs) = (without(&self.masks), without(&other.masks));
        let bytes = |a: &mut [u8], b: &[u8]| a.iter_mut().zip(b).for_each(|(a, b)| *a |= b);
        bytes(&mut self.masks, &other.masks);
        bytes(&mut self.flags, &other.flags);
        bytes(&mut self.defers, &other.defers);
        self.passes
            .iter_mut()
            .zip(&other.passes)
            .for_each(|(a, b)| *a |= b);
        // A side without the resource agrees with whatever the other side knows.
        for (a, b) in self.tied.iter_mut().zip(&other.tied) {
            *a = (*a | mine) & (b | theirs);
        }
    }
}

fn merge(into: &mut Option<State>, from: Option<State>) {
    match (into.as_mut(), from) {
        (Some(a), Some(b)) => a.join(&b),
        (None, b) => *into = b,
        (Some(_), None) => {}
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Loop,
    /// `break` leaves a switch but not a labelled plain block.
    Block {
        breaks: bool,
    },
    /// End of a deferred block, where its own returns stop.
    Deferred,
    Try,
}

struct Thrown<'t> {
    node: Node<'t>,
    /// `throw`, `raise`: an exit that the function spells out.
    written: bool,
    kinds: u8,
    /// A handler on the way can match it, but its type does not say so.
    doubt: bool,
    state: State,
}

struct Frame<'a, 't> {
    label: Option<&'t str>,
    kind: Kind,
    left: Option<State>,
    next: Option<State>,
    finally: &'a [Op<'t>],
    thrown: Vec<Thrown<'t>>,
}

impl<'a, 't> Frame<'a, 't> {
    fn new(label: Option<&'t str>, kind: Kind) -> Self {
        Frame {
            label,
            kind,
            left: None,
            next: None,
            finally: &[],
            thrown: Vec::new(),
        }
    }
}

struct Exit<'t> {
    node: Node<'t>,
    /// A `throw` or `raise` of the function itself.
    written: bool,
    /// Kinds of an exception that leaves without a `raise` here; 0 for a written exit.
    thrown: u8,
    doubt: bool,
    state: State,
}

/// An unreleased instance whose variable receives another value.
struct Loss<'t> {
    site: usize,
    node: Node<'t>,
    /// Unreleased on every path here, and replaced by another acquisition.
    certain: bool,
    passes: u64,
}

struct Walk<'a, 't> {
    function: &'a Function<'t>,
    frames: Vec<Frame<'a, 't>>,
    blocks: Vec<Option<&'a [Op<'t>]>>,
    exits: Vec<Exit<'t>>,
    /// Hand-offs followed by a release of the same instance.
    loans: Vec<u64>,
    /// Variables released while no acquisition of this function could be held.
    entered: Vec<bool>,
    /// Variables with a release of their own; equal names can be different variables.
    settled: Vec<bool>,
    /// Acquisitions that some path releases.
    given: Vec<bool>,
    /// ... and not only because an exception came.
    ended: Vec<bool>,
    /// Sites held when an exception came, per handler or finalizer that runs for it.
    rescuing: Vec<u64>,
    /// Sites that such a handler or finalizer released.
    rescued: u64,
    /// Releases per instance, true while every visit found it already released.
    again: Vec<(usize, Node<'t>, bool)>,
    lost: Vec<Loss<'t>>,
    steps: usize,
}

impl<'a, 't> Walk<'a, 't> {
    fn each(&self, var: Var) -> impl Iterator<Item = usize> + use<'a, 't> {
        let function = self.function;
        (0..function.sites.len()).filter(move |&i| function.sites[i].var == var)
    }

    fn assume(&self, state: &mut State, facts: &[Fact]) -> bool {
        for fact in facts {
            match *fact {
                Fact::Flag(flag, value) => {
                    state.flags[flag] &= value;
                    if state.flags[flag] == 0 {
                        return false;
                    }
                    if value == SET {
                        let mut tied = state.tied[flag];
                        while tied != 0 {
                            let site = tied.trailing_zeros() as usize;
                            tied &= tied - 1;
                            state.masks[site] = ABSENT;
                        }
                    }
                }
                Fact::Var(var, value) => {
                    for site in self.each(var) {
                        let mask = &mut state.masks[site];
                        if value == NIL {
                            *mask &= !(HELD | RELEASED | DEFERRED);
                            if *mask == 0 {
                                *mask = ABSENT;
                            }
                        }
                    }
                }
            }
        }
        true
    }

    fn repeated(&mut self, state: &State, var: Var, node: Node<'t>) {
        for site in self.each(var) {
            let mask = state.masks[site];
            if mask == ABSENT {
                continue;
            }
            // Another acquisition can be the one that this release belongs to.
            let twice = mask & !DONE == RELEASED
                && self
                    .each(var)
                    .all(|other| state.masks[other] & (HELD | DEFERRED) == 0);
            match self.again.iter_mut().find(|a| a.0 == site && a.1 == node) {
                Some(entry) => entry.2 &= twice,
                None => self.again.push((site, node, twice)),
            }
        }
    }

    fn release(&mut self, state: &mut State, var: Var, to: u8) {
        self.settled[var] = true;
        if self.each(var).all(|site| state.masks[site] == ABSENT) {
            self.entered[var] = true;
        }
        for site in self.each(var) {
            let mask = &mut state.masks[site];
            if *mask & (HELD | DEFERRED | RETURNED) != 0 {
                self.given[site] = true;
                if self.rescuing.iter().any(|held| held & 1 << site != 0) {
                    self.rescued |= 1 << site;
                } else {
                    self.ended[site] = true;
                }
                self.loans[site] |= state.passes[site];
                let to = if *mask & RETURNED != 0 {
                    to | CLOSED
                } else {
                    to
                };
                *mask = *mask & !(HELD | DEFERRED | RETURNED) | to;
            }
        }
        // Closing the owner or the wrapped value can close this one as well.
        let function = self.function;
        for (site, wrapper) in function.sites.iter().enumerate() {
            let inner = function.keys[wrapper.var]
                .strip_prefix(function.keys[var])
                .is_some_and(|rest| rest.starts_with('.'));
            if state.masks[site] & HELD != 0 && (inner || wrapper.from.contains(&var)) {
                state.masks[site] |= to;
            }
        }
    }

    // Any value but a new acquisition can also be a deliberate hand-over.
    fn rebind(&mut self, state: &mut State, var: Var, node: Node<'t>, acquires: bool) {
        for site in self.each(var) {
            let mask = state.masks[site];
            if mask & HELD != 0 {
                let certain = acquires && mask & !(ABSENT | DONE) == HELD;
                let passes = state.passes[site];
                match self
                    .lost
                    .iter_mut()
                    .find(|l| l.site == site && l.node == node)
                {
                    Some(loss) => {
                        loss.certain &= certain;
                        loss.passes |= passes;
                    }
                    None => self.lost.push(Loss {
                        site,
                        node,
                        certain,
                        passes,
                    }),
                }
            }
            state.masks[site] = mask & ABSENT | if mask & !ABSENT != 0 { DONE } else { 0 };
        }
    }

    fn leave(&mut self, node: Node<'t>, state: State) -> Option<()> {
        let mut state = Some(state);
        for block in (0..self.function.defers).rev() {
            let Some(before) = state.take() else { break };
            let registered = before.defers[block];
            if registered & 2 == 0 {
                state = Some(before);
                continue;
            }
            let ops = self.blocks[block]?;
            // Its own returns end the deferred function only.
            let skipped = (registered & 1 != 0).then(|| before.clone());
            let frames = std::mem::take(&mut self.frames);
            self.frames.push(Frame::new(None, Kind::Deferred));
            let mut after = self.run(ops, before)?;
            let inner = self.frames.pop()?;
            merge(&mut after, inner.left);
            merge(&mut after, skipped);
            self.frames = frames;
            state = after;
        }
        if let Some(state) = state {
            self.record(node, false, 0, false, state);
        }
        Some(())
    }

    fn record(&mut self, node: Node<'t>, written: bool, thrown: u8, doubt: bool, state: State) {
        let same = |e: &&mut Exit<'t>| e.node == node && (e.thrown == 0) == (thrown == 0);
        if let Some(exit) = self.exits.iter_mut().find(same) {
            exit.state.join(&state);
            exit.thrown |= thrown;
            exit.doubt |= doubt;
        } else {
            self.exits.push(Exit {
                node,
                written,
                thrown,
                doubt,
                state,
            });
        }
    }

    // An exception stops at the nearest try. One site stands for all with the same state.
    fn throw(&mut self, thrown: Thrown<'t>) {
        let near = self.frames.iter_mut().rev().find(|f| f.kind == Kind::Try);
        let Some(frame) = near else {
            let kinds = if thrown.written { 0 } else { thrown.kinds };
            self.record(
                thrown.node,
                thrown.written,
                kinds,
                thrown.doubt,
                thrown.state,
            );
            return;
        };
        let known = frame.thrown.iter().any(|other| {
            other.kinds == thrown.kinds
                && other.doubt == thrown.doubt
                && other.written == thrown.written
                && other.state == thrown.state
        });
        if !known {
            frame.thrown.push(thrown);
        }
    }

    // Leave all frames above `keep`, running each finalizer on the way.
    fn unwind(&mut self, keep: usize, state: State) -> Option<Option<State>> {
        let mut above = self.frames.split_off(keep);
        let mut state = Some(state);
        for at in (0..above.len()).rev() {
            let Some(before) = state.take() else { break };
            if above[at].finally.is_empty() {
                state = Some(before);
                continue;
            }
            // The finalizer itself still runs inside the frames around its try.
            let outer = above[..at].iter().map(|f| {
                let mut frame = Frame::new(f.label, f.kind);
                frame.finally = f.finally;
                frame
            });
            self.frames.extend(outer);
            state = self.run(above[at].finally, before)?;
            let inner = self.frames.split_off(keep);
            // What leaves the finalizer reaches the real frames.
            for (frame, inner) in above.iter_mut().zip(inner) {
                merge(&mut frame.left, inner.left);
                merge(&mut frame.next, inner.next);
                frame.thrown.extend(inner.thrown);
            }
        }
        self.frames.extend(above);
        Some(state)
    }

    /// Runs what an exception enters.
    fn rescue(&mut self, ops: &'a [Op<'t>], state: State) -> Option<Option<State>> {
        let masks = state.masks.iter().enumerate();
        let held = masks.fold(0, |set, (site, mask)| {
            set | u64::from(mask & HELD != 0) << site
        });
        self.rescuing.push(held);
        let after = self.run(ops, state)?;
        self.rescuing.pop();
        Some(after)
    }

    fn protect(
        &mut self,
        body: &'a [Op<'t>],
        handlers: &'a [Handler<'t>],
        other: &'a [Op<'t>],
        finally: &'a [Op<'t>],
        state: State,
    ) -> Option<Option<State>> {
        let guarded = |finally| {
            let mut frame = Frame::new(None, Kind::Try);
            frame.finally = finally;
            frame
        };
        self.frames.push(guarded(finally));
        let mut after = self.run(body, state)?;
        let mut pending = self.frames.pop()?.thrown;
        self.frames.push(guarded(finally));
        if let Some(state) = after.take() {
            after = self.run(other, state)?;
        }
        for handler in handlers {
            let mut entry = None;
            for thrown in &mut pending {
                if thrown.kinds & handler.kinds != 0 {
                    merge(&mut entry, Some(thrown.state.clone()));
                    if handler.certain {
                        thrown.kinds &= !handler.kinds;
                    } else {
                        thrown.doubt = true;
                    }
                }
            }
            pending.retain(|thrown| thrown.kinds != 0);
            if let Some(entry) = entry {
                merge(&mut after, self.rescue(&handler.body, entry)?);
            }
        }
        pending.extend(self.frames.pop()?.thrown);
        if let Some(state) = after.take() {
            after = self.run(finally, state)?;
        }
        for thrown in pending {
            if let Some(state) = self.rescue(finally, thrown.state)? {
                self.throw(Thrown { state, ..thrown });
            }
        }
        Some(after)
    }

    /// The state behind the operations, `None` inside when none of them completes.
    fn run(&mut self, ops: &'a [Op<'t>], state: State) -> Option<Option<State>> {
        let mut state = state;
        for op in ops {
            self.steps += 1;
            if self.steps > MAX_STEPS {
                return None;
            }
            match op {
                Op::Acquire(site) => {
                    let acquired = &self.function.sites[*site];
                    self.rebind(&mut state, acquired.var, acquired.node, true);
                    state.masks[*site] = HELD;
                    self.rescuing
                        .iter_mut()
                        .for_each(|held| *held &= !(1 << site));
                    state.passes[*site] = 0;
                    if let Some(flag) = self.function.sites[*site].flag {
                        state.tied[flag] |= 1 << site;
                    }
                }
                Op::Release(var, node) => {
                    self.repeated(&state, *var, *node);
                    // Without a test around it this unlock can give up the lock of the caller.
                    if self.function.careful
                        && self.each(*var).all(|site| {
                            self.function.sites[site].lock && state.masks[site] & ABSENT != 0
                        })
                        && tests_around(*node).is_empty()
                    {
                        self.entered[*var] = true;
                    }
                    self.release(&mut state, *var, RELEASED);
                }
                Op::Defer(var) => self.release(&mut state, *var, DEFERRED),
                Op::Pass(var, pass) => {
                    for site in self.each(*var) {
                        let mask = state.masks[site];
                        if mask & HELD != 0 {
                            state.passes[site] |= 1 << pass;
                        } else if mask & DEFERRED != 0 {
                            // The release is settled already, so the call only borrows.
                            self.loans[site] |= 1 << pass;
                        }
                    }
                }
                Op::Clobber(var, node) => self.rebind(&mut state, *var, *node, false),
                Op::SetFlag(flag, value) => {
                    state.flags[*flag] = *value;
                    state.tied[*flag] = 0;
                }
                Op::CopyFlag(flag, from) => {
                    state.flags[*flag] = state.flags[*from];
                    state.tied[*flag] = state.tied[*from];
                }
                Op::DeferBlock(block, ops) => {
                    self.blocks[*block] = Some(ops);
                    state.defers[*block] = 2;
                }
                Op::If {
                    yes,
                    no,
                    then,
                    other,
                } => {
                    let mut after = None;
                    for (facts, ops) in [(yes, then), (no, other)] {
                        let mut entry = None;
                        for alternative in facts {
                            let mut side = state.clone();
                            if self.assume(&mut side, alternative) {
                                merge(&mut entry, Some(side));
                            }
                        }
                        if let Some(entry) = entry {
                            merge(&mut after, self.run(ops, entry)?);
                        }
                    }
                    let Some(next) = after else { return Some(None) };
                    state = next;
                }
                Op::Switch(arms) => {
                    let mut after = None;
                    for arm in arms {
                        merge(&mut after, self.run(arm, state.clone())?);
                    }
                    let Some(next) = after else { return Some(None) };
                    state = next;
                }
                Op::Block(label, breaks, ops) => {
                    self.frames
                        .push(Frame::new(*label, Kind::Block { breaks: *breaks }));
                    let mut after = self.run(ops, state)?;
                    merge(&mut after, self.frames.pop()?.left);
                    let Some(next) = after else { return Some(None) };
                    state = next;
                }
                Op::Loop {
                    label,
                    endless,
                    body,
                    step,
                } => {
                    let mut left = None;
                    loop {
                        self.frames.push(Frame::new(*label, Kind::Loop));
                        let mut again = self.run(body, state.clone())?;
                        let frame = self.frames.pop()?;
                        merge(&mut again, frame.next);
                        merge(&mut left, frame.left);
                        if let Some(end) = again {
                            again = self.run(step, end)?;
                        }
                        let mut grown = state.clone();
                        if let Some(again) = again {
                            grown.join(&again);
                        }
                        if grown == state {
                            break;
                        }
                        state = grown;
                    }
                    if !endless {
                        merge(&mut left, Some(state));
                    }
                    let Some(next) = left else { return Some(None) };
                    state = next;
                }
                Op::Return { node, vars, flag } => {
                    for var in vars {
                        for site in self.each(*var) {
                            // Returning the owner of a lock leaves the lock where it is.
                            if self.function.sites[site].lock {
                                continue;
                            }
                            let mask = &mut state.masks[site];
                            if *mask & HELD != 0 {
                                *mask = *mask & !HELD | RETURNED;
                            } else if *mask & (DEFERRED | RELEASED) != 0 && *mask & RETURNED == 0 {
                                *mask |= CLOSED;
                            }
                        }
                    }
                    if let Some((flag, value)) = flag {
                        state.flags[*flag] = match value {
                            Status::Known(value) => *value,
                            Status::Copy(from) => state.flags[*from],
                        };
                    }
                    if let Some(state) = self.unwind(0, state)? {
                        // Inside a deferred block the outermost frame is its end.
                        match self.frames.first_mut() {
                            Some(frame) if frame.kind == Kind::Deferred => {
                                merge(&mut frame.left, Some(state));
                            }
                            _ => self.leave(*node, state)?,
                        }
                    }
                    return Some(None);
                }
                Op::Throw(node, kinds) => self.throw(Thrown {
                    node: *node,
                    written: false,
                    kinds: *kinds,
                    doubt: false,
                    state: state.clone(),
                }),
                Op::Raise(node, kinds) => {
                    self.throw(Thrown {
                        node: *node,
                        written: true,
                        kinds: *kinds,
                        doubt: false,
                        state,
                    });
                    return Some(None);
                }
                Op::Try {
                    body,
                    handlers,
                    other,
                    finally,
                } => match self.protect(body, handlers, other, finally, state)? {
                    Some(next) => state = next,
                    None => return Some(None),
                },
                Op::Break(label) => {
                    let at = self.frames.iter().rposition(|f| match label {
                        Some(_) => f.label == *label,
                        None => matches!(f.kind, Kind::Loop | Kind::Block { breaks: true }),
                    })?;
                    let end = self.unwind(at + 1, state)?;
                    merge(&mut self.frames[at].left, end);
                    return Some(None);
                }
                Op::Continue(label) => {
                    let at = self.frames.iter().rposition(|f| {
                        f.kind == Kind::Loop && (label.is_none() || f.label == *label)
                    })?;
                    let end = self.unwind(at + 1, state)?;
                    merge(&mut self.frames[at].next, end);
                    return Some(None);
                }
                Op::Stop => return Some(None),
            }
        }
        Some(Some(state))
    }
}

/// Exits per group unless `--all`.
const GROUP: usize = 3;

struct Row<'a> {
    name: &'a str,
    line: u32,
    byte: usize,
    detail: String,
    /// A finding that needs no question: open on every path to an exit, or returned closed.
    defect: bool,
    lock: bool,
    loans: Vec<&'a str>,
    /// Lines that select this row.
    lines: Vec<u32>,
}

/// The nearest enclosing test with the arm that holds the exit.
fn guard(exit: Node<'_>, source: &str, first: u32) -> String {
    let mut node = exit;
    while let Some(parent) = node.parent() {
        if parent.child_by_field_name("parameters").is_some() || parent.kind() == "function_body" {
            break;
        }
        // `case 3:` is no test of its own.
        if CASES.contains(&parent.kind()) {
            let line = first + parent.start_position().row as u32;
            let head = source[parent.byte_range()].lines().next().unwrap_or("");
            // `when 1 then return` of Ruby, where a colon starts a symbol.
            let head = match head.split_once(" then ") {
                Some((head, _)) => head,
                None if parent.kind() == "when" => head,
                None => head.split_once(':').map_or(head, |(head, _)| head),
            };
            let head = head.split_once("->").map_or(head, |(head, _)| head);
            return format!(" if :{line} {}", head.trim());
        }
        if let Some((failed, text)) = swift::test(parent, node, source) {
            let word = if failed { "unless" } else { "if" };
            let line = first + parent.start_position().row as u32;
            return format!(" {word} :{line} {}", super::show::abbreviated(text));
        }
        if let Some(test) = parent.child_by_field_name("condition")
            && test != node
        {
            // The second arm of Kotlin has no name.
            let arms = parent.named_children(&mut parent.walk()).count();
            let second = parent.kind() == "if_expression"
                && arms == 3
                && parent.named_child(2) == Some(node);
            let turned = parent.kind().starts_with("unless");
            let other = second || parent.child_by_field_name("alternative") == Some(node);
            let word = if other != turned { "unless" } else { "if" };
            let line = first + test.start_position().row as u32;
            return format!(" {word} :{line} {}", snippet(test, source));
        }
        node = parent;
    }
    String::new()
}

fn evaluate<'a>(
    function: &'a Function<'_>,
    end: Node<'_>,
    source: &'a str,
    first: u32,
    known: &Known,
    all: bool,
) -> Option<Vec<Row<'a>>> {
    let sites = function.sites.len();
    if sites == 0 || sites > MAX_SITES || function.passes.len() > MAX_PASSES {
        return None;
    }
    let mut walk = Walk {
        function,
        frames: Vec::new(),
        blocks: vec![None; function.defers],
        exits: Vec::new(),
        loans: function
            .sites
            .iter()
            .map(|site| {
                let passes = function.passes.iter().enumerate();
                passes
                    .filter(|(_, pass)| {
                        known.lends(function.keys[site.var], callee(pass.0, source))
                    })
                    .fold(0, |set, (at, _)| set | 1 << at)
            })
            .collect(),
        entered: vec![false; function.keys.len()],
        settled: function
            .keys
            .iter()
            .map(|key| known.releases(key))
            .collect(),
        given: vec![false; sites],
        ended: vec![false; sites],
        rescuing: Vec::new(),
        rescued: 0,
        again: Vec::new(),
        lost: Vec::new(),
        steps: 0,
    };
    let start = State {
        masks: vec![ABSENT; sites],
        passes: vec![0; sites],
        flags: vec![NIL | SET; function.flags],
        tied: vec![0; function.flags],
        defers: vec![1; function.defers],
    };
    if let Some(state) = walk.run(&function.body, start)? {
        walk.leave(end, state)?;
    }
    walk.exits.sort_by_key(|exit| {
        if exit.node == end {
            end.end_byte()
        } else {
            exit.node.start_byte()
        }
    });
    let line = |node: Node<'_>| first + node.start_position().row as u32;
    let borrows = function
        .passes
        .iter()
        .enumerate()
        .fold(0, |set, (i, pass)| set | u64::from(pass.1) << i);
    let receiver = |handed: u64| {
        let pass = function.passes[handed.trailing_zeros() as usize].0;
        format!(" to :{} {}", line(pass), snippet(pass, source))
    };
    let mut rows = Vec::new();
    for (i, site) in function.sites.iter().enumerate() {
        if !walk.settled[site.var]
            || site.lock && (walk.entered[site.var] || function.lent.contains(&site.var))
        {
            continue;
        }
        // Cleaned up after a failure alone, so success hands the resource on.
        let mut handed_on = false;
        if function.careful {
            // A value of the same variable that only `find` gave is not what `free` takes.
            let maker = |site: &Site<'_>| maker(site.node, source);
            let alike = |other: &usize| {
                function.sites[*other].var == site.var
                    && maker(&function.sites[*other]) == maker(site)
            };
            let nested = site.lock
                && walk
                    .lost
                    .iter()
                    .any(|loss| function.sites[loss.site].var == site.var);
            if nested || !(0..sites).filter(alike).any(|other| walk.given[other]) {
                continue;
            }
            handed_on = !(0..sites).filter(alike).any(|other| {
                walk.ended[other]
                    && walk.exits.iter().any(|exit| {
                        exit.thrown == 0
                            && !exit.written
                            && exit.state.masks[other] & (RELEASED | DEFERRED | DONE) != 0
                    })
            });
        }
        let mut lines = vec![line(site.node)];
        let mut groups: [(&str, Vec<String>); 6] = [
            ("open", Vec::new()),
            ("returned closed", Vec::new()),
            ("open?", Vec::new()),
            ("returned", Vec::new()),
            ("deferred", Vec::new()),
            ("released", Vec::new()),
        ];
        let mut raised = None;
        // A clean-up that fails itself is no path that someone forgot.
        // Neither is the next round of a loop after a success that needs none.
        let unsure = |exit: &Exit<'_>| {
            exit.doubt
                || function.careful && cleans_up(exit.node, site.node)
                || handed_on && exit.node.start_byte() <= site.node.end_byte()
        };
        // Released by a handler or finalizer, or by a call registered for the end.
        let mut guarded = walk.rescued & 1 << i != 0;
        for exit in &walk.exits {
            let mask = exit.state.masks[i] & !ABSENT;
            // Settled and rebound before: nothing of it reaches this exit by name.
            if mask & !DONE == 0 {
                continue;
            }
            let unreleased = mask & HELD != 0;
            let settled = mask & !HELD != 0;
            let handed = exit.state.passes[i] & !(walk.loans[i] & borrows);
            if exit.thrown != 0 {
                // One raising call per instance is enough to show the gap.
                guarded |= mask & DEFERRED != 0;
                // An exit that no handler can catch is the better witness.
                if !settled
                    && handed == 0
                    && raised.is_none_or(|known: &Exit<'_>| unsure(known) && !unsure(exit))
                {
                    raised = Some(exit);
                }
                continue;
            }
            let doubt = exit.doubt
                || handed_on
                || function.careful && correlated(site.node, exit.node, source);
            let group = match (unreleased, settled) {
                (true, false) if handed == 0 && !doubt => 0,
                (true, _) => 2,
                // `close_file(temporary)` of C can leave the object itself.
                _ if mask & CLOSED != 0 && function.careful => 3,
                _ if mask & CLOSED != 0 && mask & RETURNED == 0 => 1,
                _ if mask & RETURNED != 0 => 3,
                _ if mask & DEFERRED != 0 => 4,
                _ => 5,
            };
            let place = if exit.node == end {
                first + end.end_position().row as u32
            } else {
                line(exit.node)
            };
            lines.push(place);
            let mut text = format!(":{place}");
            if group < 3 && exit.node != end {
                text.push_str(&guard(exit.node, source, first));
            }
            if unreleased && handed != 0 {
                text.push_str(&receiver(handed));
            }
            groups[group].1.push(text);
        }
        let mut detail = snippet(site.node, source);
        for (word, exits) in &groups {
            if exits.is_empty() {
                continue;
            }
            let shown = if all { exits.len() } else { GROUP };
            detail.push_str(&format!(" | {word} "));
            detail.push_str(&exits[..exits.len().min(shown)].join(", "));
            if exits.len() > shown {
                detail.push_str(&format!(" +{}", exits.len() - shown));
            }
        }
        let mut defect = !groups[0].1.is_empty() || !groups[1].1.is_empty();
        if let Some(exit) = raised {
            let word = if exit.thrown == CANCEL {
                "cancel"
            } else {
                "raise"
            };
            detail.push_str(&format!(
                " | open{} on {word} :{} {}",
                if unsure(exit) { "?" } else { "" },
                line(exit.node),
                snippet(exit.node, source)
            ));
            lines.push(line(exit.node));
            // The function protects this instance against other exceptions.
            defect |= guarded && !unsure(exit);
        }
        for loss in walk.lost.iter().filter(|loss| loss.site == i) {
            let handed = loss.passes & !(walk.loans[i] & borrows);
            let certain = loss.certain
                && handed == 0
                && !handed_on
                && !(function.careful && (unrelated(site.node, loss.node) || site.part));
            let mark = if certain { "" } else { "?" };
            detail.push_str(&format!(" | lost{mark} :{}", line(loss.node)));
            if handed != 0 {
                detail.push_str(&receiver(handed));
            }
            lines.push(line(loss.node));
            defect |= certain;
        }
        for (_, node, _) in walk.again.iter().filter(|a| a.0 == i && a.2) {
            detail.push_str(&format!(" | again :{}", line(*node)));
            defect |= site.lock;
        }
        if lines.len() > 1 {
            rows.push(Row {
                name: function.keys[site.var],
                line: lines[0],
                byte: site.node.start_byte(),
                detail,
                defect,
                lock: site.lock,
                loans: function
                    .passes
                    .iter()
                    .enumerate()
                    .filter(|(at, _)| walk.loans[i] & 1 << at != 0)
                    .map(|(_, pass)| callee(pass.0, source))
                    .filter(|name| !name.is_empty())
                    .collect(),
                lines,
            });
        }
    }
    Some(rows)
}

/// A resource that the earlier version of a function released.
pub(super) struct Operand {
    name: String,
    lock: bool,
    /// Calls that received it there before its release and so only borrowed it.
    loans: Vec<String>,
}

#[derive(Default)]
pub(super) struct Known {
    operands: Vec<Operand>,
}

impl Known {
    fn releases(&self, key: &str) -> bool {
        self.operands.iter().any(|operand| operand.name == key)
    }

    fn lends(&self, key: &str, call: &str) -> bool {
        self.operands
            .iter()
            .any(|operand| operand.name == key && operand.loans.iter().any(|loan| loan == call))
    }
}

/// The node stands in a handler or finalizer that does not hold the acquisition.
fn cleans_up(node: Node<'_>, site: Node<'_>) -> bool {
    std::iter::successors(node.parent(), Node::parent)
        .take_while(|parent| !parent.byte_range().contains(&site.start_byte()))
        .any(|parent| {
            matches!(
                parent.kind(),
                "catch_clause"
                    | "finally_clause"
                    | "catch_block"
                    | "finally_block"
                    | "rescue"
                    | "ensure"
            )
        })
}

/// The function whose result an acquisition binds.
fn maker<'s>(acquisition: Node<'_>, source: &'s str) -> &'s str {
    let mut stack = vec![acquisition];
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind(),
            "call_expression"
                | "method_invocation"
                | "invocation_expression"
                | "object_creation_expression"
                | "new_expression"
        ) {
            return callee(node, source);
        }
        stack.extend(node.named_children(&mut node.walk()));
    }
    ""
}

/// One arm of a `switch`, in the grammars of C, Java and C#.
const CASES: [&str; 7] = [
    "case_statement",
    "switch_block_statement_group",
    "switch_rule",
    "switch_section",
    "when_entry",
    "switch_entry",
    "when",
];
const LOOPS: [&str; 12] = [
    "while_statement",
    "for_statement",
    "do_statement",
    "enhanced_for_statement",
    "foreach_statement",
    "for_range_loop",
    "do_while_statement",
    "repeat_while_statement",
    "while",
    "until",
    "do_block",
    "block_body",
];

/// The tests around a node, innermost first, up to its loop.
fn tests_around(node: Node<'_>) -> Vec<Node<'_>> {
    let mut tests = Vec::new();
    let mut node = node;
    while let Some(parent) = node.parent() {
        match parent.kind() {
            // What stands in the test itself always runs.
            kind if (matches!(
                kind,
                "if_statement"
                    | "if_expression"
                    | "guard_statement"
                    | "if"
                    | "unless"
                    | "elsif"
                    | "if_modifier"
                    | "unless_modifier"
            ) || CASES.contains(&kind))
                && parent.child_by_field_name("condition") != Some(node) =>
            {
                tests.push(parent);
            }
            kind if LOOPS.contains(&kind) => break,
            _ => {}
        }
        node = parent;
    }
    tests
}

/// The second acquisition stands behind a test of its own, so both need not happen in turn.
fn unrelated(site: Node<'_>, loss: Node<'_>) -> bool {
    tests_around(loss)
        .first()
        .is_some_and(|test| site == loss || !test.byte_range().contains(&site.start_byte()))
}

/// An acquisition behind a test and an exit that need not follow it: another arm of the same test,
/// the next round of the loop, or a test in between that asks for the same thing.
fn correlated(site: Node<'_>, exit: Node<'_>, source: &str) -> bool {
    let around = tests_around(site);
    let Some(outermost) = around.last() else {
        return false;
    };
    let inside = |node: Node<'_>, place: Node<'_>| node.byte_range().contains(&place.start_byte());
    let other_arm = around.iter().any(|test| {
        let case = CASES.contains(&test.kind());
        let whole = if case {
            test.parent().unwrap_or(*test)
        } else {
            *test
        };
        let arm = if case {
            Some(*test)
        } else {
            test.named_children(&mut test.walk())
                .find(|arm| inside(*arm, site))
        };
        inside(whole, exit) && arm.is_some_and(|arm| !inside(arm, exit))
    });
    if exit.start_byte() < site.start_byte() || other_arm {
        return true;
    }
    let names = |test: Node<'_>| {
        let mut names = Vec::new();
        let mut stack: Vec<_> = test.child_by_field_name("condition").into_iter().collect();
        while let Some(node) = stack.pop() {
            if matches!(
                node.kind(),
                "identifier" | "simple_identifier" | "field_expression"
            ) {
                names.push(&source[node.byte_range()]);
            } else {
                stack.extend(node.named_children(&mut node.walk()));
            }
        }
        names
    };
    let asked: Vec<&str> = around.iter().flat_map(|test| names(*test)).collect();
    // Every test between the end of the outermost one and the exit.
    let mut root = *outermost;
    while let Some(parent) = root.parent() {
        root = parent;
    }
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.end_byte() <= site.end_byte() || node.start_byte() > exit.start_byte() {
            continue;
        }
        if node.kind() == "if_statement"
            && node.start_byte() > site.end_byte()
            && names(node).iter().any(|name| asked.contains(name))
        {
            return true;
        }
        stack.extend(node.named_children(&mut node.walk()));
    }
    false
}

/// `hook` of `hook(response)`.
fn callee<'s>(call: Node<'_>, source: &'s str) -> &'s str {
    // `in.read()` of Java has a name, `new Reader()` a type.
    ["function", "name", "type"]
        .iter()
        .find_map(|field| call.child_by_field_name(field))
        .or_else(|| call.named_child(0))
        .map_or("", |function| &source[function.byte_range()])
}

/// A row without its borrows.
pub(super) struct Found {
    name: String,
    line: u32,
    byte: usize,
    detail: String,
    defect: bool,
}

impl Found {
    fn of(row: Row<'_>) -> Self {
        Found {
            name: row.name.to_owned(),
            line: row.line,
            byte: row.byte,
            detail: row.detail,
            defect: row.defect,
        }
    }

    pub(super) fn write(&self, writer: &mut Writer, path: &str) {
        writer.location_line(
            &format!("release {}", self.name),
            path,
            self.line,
            &format!("+{} {}", self.byte, self.detail),
            &[
                ("t", Value::Str("release")),
                ("name", Value::Str(&self.name)),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(self.line))),
                ("byte", Value::Int(self.byte as u64)),
                ("text", Value::Str(&self.detail)),
                ("conf", Value::Str("inferred")),
            ],
        );
    }
}

/// Lowers and walks one function of a file; `known` operands count as released by it.
fn examine<T>(
    path: &str,
    source: &str,
    language: FileType,
    (first, span): (u32, std::ops::Range<usize>),
    known: &Known,
    read: impl FnOnce(&mut dyn Iterator<Item = Row<'_>>) -> T,
    all: bool,
) -> Option<T> {
    let body = source.get(span.clone())?;
    if body.len() > MAX_SOURCE || source.len() > MAX_FILE {
        return None;
    }
    // A method or arrow function has no syntax of its own outside its file.
    let script = matches!(
        language,
        FileType::TypeScript
            | FileType::JavaScript
            | FileType::Java
            | FileType::CSharp
            | FileType::Kotlin
    );
    let (code, start, origin) = if script {
        (source, 0, 1)
    } else {
        let code = body.trim_start_matches([' ', '\t']);
        (code, span.end - code.len(), first)
    };
    let tree = super::local::parse(path, code, language)?;
    let root = tree.root_node();
    let function = if script {
        outermost(root, span)
    } else {
        named_function(root)
    }?;
    let end = function.child_by_field_name("body").or_else(|| {
        // Kotlin gives its parts no names.
        let mut parts = function.walk();
        function
            .named_children(&mut parts)
            .find(|part| part.kind() == "function_body")
    })?;
    let lowered = match language {
        FileType::C | FileType::Cpp => {
            let file = c::File {
                path,
                source,
                language,
            };
            c::lower(function, code, known, file)
        }
        FileType::CSharp | FileType::Java | FileType::Kotlin | FileType::Ruby | FileType::Swift => {
            managed::lower(function, code, known, language)
        }
        FileType::Go => go::lower(function, code, known),
        FileType::Python => python::lower(function, code, known),
        FileType::TypeScript | FileType::JavaScript => typescript::lower(function, code, known),
        _ => None,
    }?;
    let rows = evaluate(&lowered, end, code, origin, known, all)?;
    let mut rows = rows.into_iter().map(|mut row| {
        row.byte += start;
        row
    });
    Some(read(&mut rows))
}

/// Resources that the earlier version of a function settled on every exit and the current one
/// leaves open. The earlier version supplies the contract, so removing the only release shows.
pub(super) fn regressions(
    path: &str,
    language: FileType,
    before: (&str, u32, u32),
    after: (&str, u32, u32),
) -> Vec<Found> {
    let look = |(source, first, last): (&str, u32, u32), known: &Known| {
        let (offset, body) = super::show::function_lines(source, first, last)?;
        let span = offset..offset + body.len();
        examine(
            path,
            source,
            language,
            (first, span),
            known,
            |rows| {
                rows.map(|row| {
                    let loans: Vec<String> = row.loans.iter().map(|&l| l.to_owned()).collect();
                    (row.lock, loans, Found::of(row))
                })
                .collect::<Vec<_>>()
            },
            false,
        )
    };
    let Some(earlier) = look(before, &Known::default()) else {
        return Vec::new();
    };
    let mut known = Known::default();
    let mut open = Vec::new();
    for (lock, loans, row) in earlier {
        if row.defect {
            open.push(row.name.clone());
        }
        known.operands.push(Operand {
            name: row.name,
            lock,
            loans,
        });
    }
    look(after, &known)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, _, row)| row)
        .filter(|row| row.defect && !open.contains(&row.name) && known.releases(&row.name))
        .collect()
}

/// Rows of the function around `line`. Without a question only defects appear.
pub(super) fn write(
    writer: &mut Writer,
    path: &str,
    language: FileType,
    (first, last): (u32, u32),
    selected: Option<u32>,
    all: bool,
) {
    let verbs = match language {
        FileType::C | FileType::Cpp => &[],
        FileType::CSharp | FileType::Java | FileType::Kotlin | FileType::Ruby | FileType::Swift => {
            managed::RELEASES.as_slice()
        }
        FileType::Go => go::RELEASES.as_slice(),
        FileType::Python => python::RELEASES.as_slice(),
        FileType::TypeScript | FileType::JavaScript => typescript::RELEASES.as_slice(),
        _ => return,
    };
    if writer.is_full() {
        return;
    }
    let Some(source) = writer.source(path) else {
        return;
    };
    let Some((offset, body)) = super::show::function_lines(source, first, last) else {
        return;
    };
    // Most functions name no release; they cost one scan and no parse.
    let released = verbs.iter().any(|verb| body.contains(&verb[1..]))
        || matches!(language, FileType::C | FileType::Cpp) && c::may_release(body)
        || language == FileType::Cpp && body.contains("delete")
        || language == FileType::Swift && body.contains("free")
        || language == FileType::Go && body.contains("defer")
        || language == FileType::Python && body.contains("closing(");
    if !released {
        return;
    }
    let span = offset..offset + body.len();
    let rows = examine(
        path,
        source,
        language,
        (first, span),
        &Known::default(),
        |rows| {
            rows.filter(|row| match selected {
                Some(line) => row.lines.contains(&line),
                None => all || row.defect,
            })
            .map(Found::of)
            .collect::<Vec<_>>()
        },
        all,
    );
    for found in rows.unwrap_or_default() {
        found.write(writer, path);
    }
}

/// The function of a symbol that spans these bytes.
fn outermost(root: Node<'_>, span: std::ops::Range<usize>) -> Option<Node<'_>> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let kotlin = node.kind() == "function_declaration"
            && node
                .named_children(&mut node.walk())
                .any(|part| part.kind() == "function_body");
        if kotlin && span.contains(&node.start_byte()) && node.end_byte() <= span.end {
            return (!node.has_error()).then_some(node);
        }
        if span.contains(&node.start_byte())
            && node.end_byte() <= span.end
            && node.child_by_field_name("body").is_some_and(|b| {
                matches!(b.kind(), "statement_block" | "block" | "constructor_body")
            })
            && node
                .child_by_field_name("parameters")
                .or(node.child_by_field_name("parameter"))
                .is_some()
        {
            return (!node.has_error()).then_some(node);
        }
        let children: Vec<_> = node
            .named_children(&mut node.walk())
            .filter(|n| n.start_byte() < span.end && n.end_byte() > span.start)
            .collect();
        stack.extend(children.into_iter().rev());
    }
    None
}

/// The one definition of a parsed excerpt, below decorators.
fn named_function(root: Node<'_>) -> Option<Node<'_>> {
    let mut node = root
        .named_children(&mut root.walk())
        .find(|n| n.kind() != "comment")?;
    if node.kind() == "decorated_definition" {
        node = node.child_by_field_name("definition")?;
    }
    (matches!(
        node.kind(),
        "function_declaration"
            | "method_declaration"
            | "function_definition"
            | "method"
            | "singleton_method"
    ) && !node.has_error())
    .then_some(node)
}
