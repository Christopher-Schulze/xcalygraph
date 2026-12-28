//! The tree of a reader: all nodes in one list, in the order in which they are closed, so facts
//! come from one pass over the list. Names and depths are those of the grammar, because the engine
//! counts children and steps between them. The comments of a file are read here, too.

use crate::domain::facts;
use crate::extract::engine;
use std::ops::Range;

/// No node.
pub const NONE: u32 = u32::MAX;

#[derive(Clone, Copy)]
pub struct Node<S> {
    pub shape: S,
    pub start: u32,
    pub end: u32,
    /// The token of the operator, or the first one.
    pub token: u32,
    pub parent: u32,
    pub first: u32,
    pub next: u32,
    /// The last child that a comment has passed.
    #[cfg(feature = "lang-elixir")]
    passed: u32,
}

pub struct Tree<S> {
    pub nodes: Vec<Node<S>>,
    /// Children whose parent is not closed yet.
    pub waiting: Vec<u32>,
}

impl<S: Copy + PartialEq> Tree<S> {
    pub fn new(tokens: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(tokens),
            waiting: Vec::new(),
        }
    }

    /// A node over the children that wait since `from`.
    pub fn close(
        &mut self,
        shape: S,
        token: usize,
        (start, end): (usize, usize),
        from: usize,
    ) -> u32 {
        let id = self.nodes.len() as u32;
        let mut first = NONE;
        for index in (from..self.waiting.len()).rev() {
            let child = self.waiting[index] as usize;
            self.nodes[child].parent = id;
            self.nodes[child].next = first;
            first = child as u32;
        }
        self.waiting.truncate(from);
        self.nodes.push(Node {
            shape,
            start: start as u32,
            end: end as u32,
            token: token as u32,
            parent: NONE,
            first,
            next: NONE,
            #[cfg(feature = "lang-elixir")]
            passed: NONE,
        });
        id
    }

    /// `node` waits for a parent to come; returns where.
    pub fn wait(&mut self, node: u32) -> usize {
        self.waiting.push(node);
        self.waiting.len() - 1
    }

    pub fn node(&self, id: u32) -> Option<&Node<S>> {
        self.nodes.get(id as usize)
    }

    pub fn shape(&self, id: u32) -> Option<S> {
        self.node(id).map(|node| node.shape)
    }

    pub fn is(&self, id: u32, shape: S) -> bool {
        self.shape(id) == Some(shape)
    }

    pub fn parent(&self, id: u32) -> u32 {
        self.node(id).map_or(NONE, |node| node.parent)
    }

    pub fn first(&self, id: u32) -> u32 {
        self.node(id).map_or(NONE, |node| node.first)
    }

    pub fn next(&self, id: u32) -> u32 {
        self.node(id).map_or(NONE, |node| node.next)
    }

    /// The child behind `id` that is not `comment`.
    #[cfg(feature = "lang-elixir")]
    pub fn next_beyond(&self, id: u32, comment: S) -> u32 {
        let mut next = self.next(id);
        while self.is(next, comment) {
            next = self.next(next);
        }
        next
    }

    /// The first child of `id` that is `shape`.
    pub fn child(&self, id: u32, shape: S) -> u32 {
        let mut child = self.first(id);
        while child != NONE && !self.is(child, shape) {
            child = self.next(child);
        }
        child
    }

    pub fn range(&self, id: u32) -> (usize, usize) {
        self.node(id)
            .map_or((0, 0), |node| (node.start as usize, node.end as usize))
    }

    /// Puts every comment into the innermost node around it. The root is the last node.
    #[cfg(feature = "lang-elixir")]
    pub fn place_comments(&mut self, comments: &[Range<usize>], shape: S) {
        let root = self.nodes.len() - 1;
        for comment in comments {
            let start = comment.start as u32;
            let mut parent = root;
            loop {
                // The last child in front of the comment.
                let mut last = self.nodes[parent].passed;
                let mut next = if last == NONE {
                    self.nodes[parent].first
                } else {
                    self.nodes[last as usize].next
                };
                while next != NONE && self.nodes[next as usize].start < start {
                    last = next;
                    next = self.nodes[next as usize].next;
                }
                self.nodes[parent].passed = last;
                if last != NONE && self.nodes[last as usize].end > start {
                    parent = last as usize;
                    continue;
                }
                let node = self.nodes.len() as u32;
                self.nodes.push(Node {
                    shape,
                    start,
                    end: comment.end as u32,
                    token: NONE,
                    parent: parent as u32,
                    first: NONE,
                    next,
                    passed: NONE,
                });
                if last == NONE {
                    self.nodes[parent].first = node;
                } else {
                    self.nodes[last as usize].next = node;
                }
                self.nodes[parent].passed = node;
                break;
            }
        }
    }
}

/// Separators and operators in front of a statement do not take its comment away.
fn is_silent(between: &str) -> bool {
    between
        .chars()
        .all(|ch| ch.is_whitespace() || ";=@!&<>|+-^*/~".contains(ch))
}

/// The comment block directly above `start`.
pub fn documentation(
    text: &str,
    comments: &[Range<usize>],
    start: usize,
    line_at: &impl Fn(usize) -> u32,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut below = start;
    let above = comments.partition_point(|comment| comment.start < start);
    for comment in comments[..above].iter().rev() {
        let last = line_at(comment.end.saturating_sub(1).max(comment.start));
        let next = line_at(below);
        if last + 1 < next || !is_silent(&text[comment.end..below]) {
            break;
        }
        let written = &text[comment.clone()];
        let trails = engine::trails_code(text.as_bytes(), comment.start, last, next);
        if !trails && !(comment.start == 0 && written.starts_with("#!")) {
            lines.push(super::strip_comment(written));
        }
        below = comment.start;
    }
    lines.reverse();
    facts::first_sentence(&lines.join(" "))
}

/// The comments in front of the first line of code.
pub fn file_documentation(text: &str, comments: &[Range<usize>]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut behind = 0;
    for comment in comments {
        if !text[behind..comment.start]
            .trim_matches(|ch: char| ch == ';' || ch.is_whitespace())
            .is_empty()
        {
            break;
        }
        let written = &text[comment.clone()];
        if !written.starts_with("#!") {
            lines.push(super::strip_comment(written));
        }
        behind = comment.end;
    }
    facts::clip_space(&lines.join(" "), 400)
}
