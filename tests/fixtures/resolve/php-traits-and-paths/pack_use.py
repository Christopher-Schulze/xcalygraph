from typing import NamedTuple, Sequence, List, Tuple, Optional
from itertools import zip_longest
from pack.inner import Loader
class Src:
    def links(self): pass
class Coll(NamedTuple):
    one: Sequence[Optional[Src]]
    two: Sequence[Optional[Src]]
def collected() -> Coll: ...
def over():
    all = [s.links() for part in collected() for s in part if s]  #= pack_use.py:5 pack_use.py:9
class Api:
    def __init__(self):
        from pack import inner
        self.p = inner.Loader()
    def run(self):
        self.p.add(1)  #= pack/inner.py:3
def pairs(a: List[Src]):
    for n, (x, y) in enumerate(zip_longest(a, a[1:])):
        y.links()  #= pack_use.py:5
class Lay:
    def __init__(self):
        self.split: Src = make()
    def tree(self):
        stack = [self]
        regions: List[Tuple[Lay, int]] = []
        add = regions.append
        while stack:
            lay, region = regions[-1]
            for c in lay.split.links():  #= pack_use.py:5
                pass
