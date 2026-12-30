import asyncio
import functools

from library import fetch, visit
from rows import Box, Entry, Leaf, Page, Pair, Row, Rows, each, first, load, widest

KNOWN = {}


class Store:
    def __init__(self):
        self.rows = []
        self.by_name = {}

    def put(self, name: str, row: Row):
        self.rows.append(row)
        self.by_name[name] = row

    def show(self):
        self.rows[0].open()

    def named(self, name: str):
        self.by_name[name].row_only()


def left_over(value: Row | Page):
    if isinstance(value, Row):
        return
    value.open()


def otherwise(value: Row | Page):
    if isinstance(value, Row):
        value.row_only()
    else:
        value.open()


def narrower(value: Leaf):
    if isinstance(value, Row):
        value.open()


def exactly(value):
    if type(value) is Page:
        value.open()


def matched(value: Row | Page):
    match value:
        case Row():
            value.row_only()
        case _:
            value.open()


def captured(value):
    match value:
        case Pair(row=found):
            found.open()


def short(value: Row | Page):
    return not isinstance(value, Page) or value.open()


def filled(row: Row):
    rows = []
    rows.append(row)
    rows[0].open()


def grouped(rows: list[Row]):
    by_name = {}
    for row in rows:
        by_name.setdefault(row, []).append(row)
    for found in by_name.values():
        found[0].open()


def register(row: Row):
    KNOWN["row"] = row


def registered():
    KNOWN["row"].open()


def sorted_by(rows: list[Row]):
    rows.sort(key=lambda row: row.open())


def handed(rows: list[Row]):
    each(rows, lambda row: row.open())


async def gathered():
    row, other = await asyncio.gather(load(), load())
    other.open()


async def tasked():
    task = asyncio.create_task(load())
    (await task).open()


def boxed():
    Box(Page()).get().open()


def named_part(pair: Pair):
    pair[1].open()


def keyed(entry: Entry):
    entry["page"].open()


def bounded(rows):
    widest(rows).row_only()


def generic(rows: list[Page]):
    first(rows).open()


def aliased(rows: Rows):
    rows[0].open()


def added(row: Row):
    (row + row).open()


def reduced(rows: list[Row]):
    functools.reduce(lambda one, other: one, rows).open()


def unknown_fill():
    rows = []
    rows.append(fetch())
    rows[0].open()


def unknown_lambda():
    visit(lambda row: row.open())


def unknown_left(value):
    if isinstance(value, Row):
        return
    value.open()


def other_rows():
    rows = fetch()
    rows[0].open()
