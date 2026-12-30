use std::io::{self};
use std::ops::{Add, Deref};

#[derive(Clone, Default)]
pub struct Page;
impl Page {
    pub fn open(&self) {}
    pub fn page_only(&self) {}
}

#[derive(Clone, Default)]
pub struct Row;
impl Row {
    pub fn new() -> Self {
        Row
    }
    pub fn open(&self) {}
    pub fn row_only(&self) {}
    pub fn page(&self) -> Page {
        Page
    }
    pub fn read(&self) -> Result<Page, Fault> {
        Ok(Page)
    }
}
impl Add for Row {
    type Output = Page;
    fn add(self, _other: Row) -> Page {
        Page
    }
}
impl From<u32> for Row {
    fn from(_id: u32) -> Self {
        Row
    }
}
impl From<String> for Row {
    fn from(_text: String) -> Self {
        Row
    }
}

pub struct Fault;
impl Fault {
    pub fn report(&self) {}
}

pub struct Guard(Row);
impl Deref for Guard {
    type Target = Row;
    fn deref(&self) -> &Row {
        &self.0
    }
}

pub struct Stack<T> {
    items: Vec<T>,
}
impl<T> Stack<T> {
    pub fn new() -> Self {
        Stack { items: Vec::new() }
    }
    pub fn push(&mut self, item: T) {
        self.items.push(item);
    }
    pub fn pop(&mut self) -> Option<T> {
        self.items.pop()
    }
    pub fn change<U>(self, _change: impl Fn(T) -> U) -> Stack<U> {
        Stack::new()
    }
}

pub enum Event {
    Row { row: Row, page: Page },
    Pages(Vec<Page>),
    Both(Page, Row),
}

pub struct Store {
    pub pair: (Row, Page),
    pub make: Box<dyn Fn(u32) -> Page>,
}

pub fn run<T, R>(value: T, work: impl FnOnce(T) -> R) -> R {
    work(value)
}

pub fn build<T: Default>() -> T {
    T::default()
}

// `io` is the module of the standard library here, not `crate::io`.
pub fn load(_path: &str) -> io::Result<Row> {
    Ok(Row)
}
