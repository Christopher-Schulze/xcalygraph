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
    all = [s.links() for part in collected() for s in part if s]
class Api:
    def __init__(self):
        from pack import inner
        self.p = inner.Loader()
    def run(self):
        self.p.add(1)
def pairs(a: List[Src]):
    for n, (x, y) in enumerate(zip_longest(a, a[1:])):
        y.links()
class Lay:
    def __init__(self):
        self.split: Src = make()
    def tree(self):
        stack = [self]
        regions: List[Tuple[Lay, int]] = []
        add = regions.append
        while stack:
            lay, region = regions[-1]
            for c in lay.split.links():
                pass
