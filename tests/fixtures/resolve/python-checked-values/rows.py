import asyncio
from typing import Callable, Generic, NamedTuple, TypedDict, TypeVar


class Page:
    def open(self): ...
    def page_only(self): ...


class Row:
    page: Page

    def open(self): ...
    def row_only(self): ...
    def __add__(self, other) -> Page: ...


class Leaf(Row):
    def open(self): ...


T = TypeVar("T")
R = TypeVar("R", bound=Row)


class Box(Generic[T]):
    def __init__(self, item: T): ...
    def get(self) -> T: ...


class Pair(NamedTuple):
    row: Row
    page: Page


class Entry(TypedDict):
    row: Row
    page: Page


def each(rows: list[Row], work: Callable[[Row], None]): ...


async def load() -> Row: ...


def widest(rows: list[R]) -> R: ...


def first[U](rows: list[U]) -> U: ...


type Rows = list[Row]
