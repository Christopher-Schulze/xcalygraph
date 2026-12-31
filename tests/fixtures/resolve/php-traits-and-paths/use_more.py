from __future__ import annotations
from typing import TypeAlias, Union, List, Tuple, Sequence, Iterator, TYPE_CHECKING, IO, Any
import io, re, tempfile
from kit import tools
from kit.decoy import Decoy
class Row:
    def go(self): pass
    def copy(self): pass
class Page:
    def go(self): pass
    def read(self): pass
class Rest:
    def go(self): pass
Op: TypeAlias = "Union[Row, Page]"
class Builder(Sequence[Op]):
    def __iter__(self) -> Iterator[Op]:
        return self.x.__iter__()
    def run(self):
        for op in self:
            op.go()  #= use_more.py:7 use_more.py:10
Var = Union[Row, Page]
Item = Tuple[Var, Rest, Var]
Atom = Union[Item, Sequence["Atom"]]
MarkerList = List[Union["MarkerList", Atom, str]]
def fmt(marker: list[str] | Atom | str, first: bool | None = True) -> str:
    assert isinstance(marker, (list, tuple, str))
    if (
        isinstance(marker, list)
        and len(marker) == 1
        and isinstance(marker[0], (list, tuple))
    ):
        return fmt(marker[0])
    if isinstance(marker, list):
        return ""
    elif isinstance(marker, tuple):
        return " ".join([m.go() for m in marker])  #= use_more.py:7 use_more.py:10 use_more.py:13
def factory(kind, data):
    K = Decoy
    cls = {
        # text
        K.A: Row,
        K.B: Row,
        K.C: Page,
    }.get(kind, Rest)
    return cls(data)
def made(kind, data):
    r = factory(kind, data)
    r.go()  #= use_more.py:7 use_more.py:10 use_more.py:13
def ico(im: Row, fp):
    ims = [im] + im.info.get("a", [])
    for size in range(3):
        for one in ims:
            if one.size:
                continue
            for other in ims:
                pass
            break
        else:
            new = one.copy()  #= use_more.py:8
def chain(f: Union[None, Page, str, IO[Any]]):
    if isinstance(f, str):
        pass
    elif isinstance(f, Page):
        f.go()  #= use_more.py:10
    elif hasattr(f, "seek") and hasattr(f, "read"):
        f.seek(0)  #!
        f.read()  #!
def nested(a, b):
    g = a.n
    if a:
        def filt(n):
            return n
        g = filt(g)  #= use_more.py:71
    if b:
        def filt(n):
            return n
        g = filt(g)  #= use_more.py:75
def library():
    out = (io.BytesIO(), io.StringIO())
    out[0].seek(1)  #!
    r = re.compile("a")
    r.search("b")  #!
    t = tempfile.TemporaryFile()
    t.seek(3)  #!
    with open("a") as f:
        f.seek(3)  #!
def param(fp: IO[bytes]):
    fp.seek(1)  #!
class F:
    def __init__(self, fp: IO[bytes]):
        self.fp: IO[bytes] | None = fp
        self.err: Exception = ValueError()
    def a(self):
        self.fp.seek(1)  #!
        self.err.close()  #!
class Only:
    def seek(self, n): pass
def only(o, d: dict):
    o.seek(1)
    d.close()  #!
def branches(a):
    if a:
        def pick(): pass
    else:
        def pick(): pass
    pick()  #= use_more.py:103 use_more.py:105
