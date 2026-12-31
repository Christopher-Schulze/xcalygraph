from functools import lru_cache, cache
from typing import IO, Any, Sequence, Iterator, Generic, TypeVar, Callable, cast, Union
from kit.decoy import Decoy
class Row:
    def go(self): pass
    def search(self): pass
    low = 1
class Cell(Row):
    def close(self): pass
class Page:
    def go(self): pass
def check_paren(val, n):
    if isinstance(val, list):
        pass
    elif not isinstance(val, str):
        pass
    elif (
        isinstance(val, Row)
        and n is not None
    ):
        val.go()  #= use_checks.py:5
class Holder:
    def __init__(self, kind):
        self.kind = kind
    def show(self):
        if (
            isinstance(self.kind, Row)
            # a comment
            and not (self.kind.low and self.kind.low == 0)
        ):
            self.kind.go()  #= use_checks.py:5
    def negative(self):
        if not isinstance(self.kind, Page):
            return
        kind = self.kind
        kind.go()  #= use_checks.py:11
def classes(v, d):
    kinds = (Row, Page)
    for key, value in d.items():
        if isinstance(value, kinds):
            value.go()  #= use_checks.py:5 use_checks.py:11
KINDS = (Row, Page)
def classes_outside(v):
    if isinstance(v, KINDS):
        v.go()  #= use_checks.py:5 use_checks.py:11
Marker = Union["Row", "Page"]
def listed(marker: tuple[Marker, ...] | str | list[Any]):
    if isinstance(marker, tuple):
        return " ".join([m.go() for m in marker])  #= use_checks.py:5 use_checks.py:11
class Cached:
    def __init__(self):
        self.get_row = lru_cache()(self._get_row)
        self.get_two = lru_cache(maxsize=2)(self._get_row)
        self.get_three = cache(self._get_row)
    def _get_row(self, a) -> Row:
        return Row()
    def use(self):
        row = self.get_row(1)
        row.search()  #= use_checks.py:6
        self.get_two(1).search()  #= use_checks.py:6
        self.get_three(1).search()  #= use_checks.py:6
class Op:
    def draw(self): pass
class Builder(Sequence[Op]):
    def __getitem__(self, i): return self.ops[i]
    def __len__(self): return 1
    def run(self):
        for op in self:
            op.draw()  #= use_checks.py:63
class Builder2:
    def __iter__(self) -> Iterator[Op]:
        return iter(self.ops)
    def run(self):
        for op in self:
            op.draw()  #= use_checks.py:63
def after_loop(row: Row, more):
    rows = [row, *more.get("a", [])]
    for one in rows:
        if one.low: break
    else:
        one.search()  #= use_checks.py:6
    one.go()  #= use_checks.py:5
def item_set(kw, d):
    if d:
        kw["row"] = Row(kw["row"])
    new = kw["row"].go()  #= use_checks.py:5
def item_set_kwargs(**kw):
    kw["page"] = None
    kw["row"] = Row()
    a = kw["row"]
    a.search()  #= use_checks.py:6
class Image:
    def seek2(self, n): pass
    def tell(self): pass
class ImageFile(Image):
    def __init__(self, fp: str | IO[bytes], name=None):
        self.fp: IO[bytes] | None
        if name:
            self.fp = open(fp, "rb")
        else:
            self.fp = cast(IO[bytes], fp)
        self._open()
class Qoi(ImageFile):
    def _open(self):
        assert self.fp is not None
        self.fp.seek(1)  #!
        self.fp.read(4)
        self.seek2(1)  #= use_checks.py:93
def reader(fp: IO[bytes]):
    fp.seek(4)  #!
def outs(a):
    import io
    streams = (io.BytesIO(), io.StringIO())
    return streams[0].seek(1)  #!
def temp():
    import tempfile
    t = tempfile.TemporaryFile()
    t.seek(3)  #!
    with open("a") as f:
        f.seek(3)  #!
