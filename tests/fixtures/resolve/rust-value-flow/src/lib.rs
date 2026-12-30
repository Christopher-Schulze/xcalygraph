mod io;
mod types;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use types::{Event, Fault, Guard, Page, Row, Stack, Store, build, load, run};

fn made() {
    let row = Rc::new(RefCell::new(Row::new()));
    row.borrow().open();
}
fn listed() {
    let rows = vec![Row::new(), Row::new()];
    rows[0].open();
}
fn filled() {
    let mut rows = Vec::new();
    rows.push(Row::new());
    rows[0].open();
}
fn own_filled() {
    let mut stack = Stack::new();
    stack.push(Page);
    stack.pop().unwrap().open();
}
fn own_argument(mut stack: Stack<Row>) {
    if let Some(row) = stack.pop() {
        row.open();
    }
}
fn own_changed(stack: Stack<Row>) {
    stack.change(|row| row.page()).pop().unwrap().open();
}
fn named_fields(event: Event) {
    match event {
        Event::Row { row: first, .. } => first.open(),
        Event::Pages(pages) => pages[0].page_only(),
        Event::Both(.., last) => last.row_only(),
    }
}
fn shorthand(event: Event) {
    if let Event::Row { page, .. } = event {
        page.open();
    }
}
fn failed(row: &Row) {
    if let Err(fault) = row.read() {
        fault.report();
    }
}
fn closures(rows: &[Row]) {
    rows.iter().map(|row| (1, row.page())).for_each(|(_, page)| page.open());
}
fn zipped(rows: &[Row], pages: &[Page]) {
    for (row, page) in rows.iter().zip(pages) {
        row.row_only();
        page.page_only();
    }
}
fn collected(rows: Vec<Row>) -> Result<(), Fault> {
    let pages = rows.iter().map(|row| row.read()).collect::<Result<Vec<_>, _>>()?;
    pages[0].open();
    Ok(())
}
fn entry(rows: &mut HashMap<u32, Row>) {
    rows.entry(1).or_insert_with(Row::new).open();
}
fn part(store: &Store) {
    store.pair.1.open();
}
fn function(store: &Store) {
    (store.make)(1).open();
}
fn handed() {
    run(Row::new(), |row| row.open());
}
fn stated() {
    build::<Page>().open();
}
fn operator() {
    (Row::new() + Row::new()).open();
}
fn guarded(guard: &Guard) {
    guard.open();
}
fn block(row: &Row) {
    let page = {
        let page = row.page();
        page
    };
    page.open();
}
fn again(row: Row) {
    let row = row.page();
    row.open();
}
fn loaded() {
    if let Ok(row) = load("a") {
        row.open();
    }
}
fn unknown() {
    let row = library::load();
    row.open();
}
fn unknown_closure() {
    library::each(|row| row.open());
}
fn unknown_list() {
    let mut rows = Vec::new();
    rows.push(library::load());
    rows[0].open();
}
fn converted() -> Row {
    Row::from(1)
}
